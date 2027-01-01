use std::net::TcpListener;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;

use mxl_alsa_gateway::capture::{run_card, run_playback_card, Card, CardConfig, OpenError};
use mxl_alsa_gateway::config::{Config, MXL_REVISION};
use mxl_alsa_gateway::engine::{fifo, run_writer, BlockMaker, Port, WriterConfig};
use mxl_alsa_gateway::groups::{ports, Direction};
use mxl_alsa_gateway::metrics::Metrics;
use mxl_alsa_gateway::mxlio::{
    self, audio_flow_def, domain,
    writer::{SwitchedWriter, WriterInstance},
};
use mxl_alsa_gateway::nmos;
use mxl_alsa_gateway::player::{run_player, BlockPlayer, PlayPort, PlayerConfig};
use mxl_alsa_gateway::state;
use mxl_alsa_gateway::{rt, timing};

const EXIT_CONFIG: u8 = 78;
const EXIT_UNAVAILABLE: u8 = 75;

static TERM: AtomicBool = AtomicBool::new(false);
static TERM_SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn on_signal(sig: libc::c_int) {
    TERM_SIGNAL.store(sig, Relaxed);
    TERM.store(true, Relaxed);
}

fn install_signals() {
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only stores to atomics.
        unsafe { libc::signal(sig, on_signal as *const () as libc::sighandler_t) };
    }
}

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!(
            "mxl-alsa-gateway {} (MXL {MXL_REVISION})",
            env!("CARGO_PKG_VERSION")
        );
        return ExitCode::SUCCESS;
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("LOG_LEVEL")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();
    match run() {
        Ok(code) => ExitCode::from(code),
        Err((code, message)) => {
            tracing::error!("{message}");
            ExitCode::from(code)
        }
    }
}

fn run() -> Result<u8, (u8, String)> {
    let config = Config::load().map_err(|e| (EXIT_CONFIG, e))?;
    let capture = config.direction == Direction::Capture;
    install_signals();
    let metrics = Arc::new(Metrics::default());
    let stop = Arc::new(AtomicBool::new(false));

    // the platform check: CLOCK_TAI must be CLOCK_REALTIME plus 37 s
    let offset = timing::tai_offset_s();
    metrics.tai_offset_s.store(offset, Relaxed);
    metrics.clock_ok.store(offset == 37, Relaxed);
    if offset != 37 {
        tracing::error!("CLOCK_TAI - CLOCK_REALTIME is {offset} s, expected 37 s; MXL time is wrong on this host");
    }

    // the web port first, so probes answer from the start
    let listener = TcpListener::bind(("0.0.0.0", config.web_port)).map_err(|e| {
        (
            EXIT_UNAVAILABLE,
            format!("cannot listen on port {}: {e}", config.web_port),
        )
    })?;
    // The audio threads get their own CPUs of the mask the container has; everything
    // else (this thread, the web and NMOS threads) keeps the rest.
    let plan = if config.cpu_pinning {
        let (plan, error) = rt::CpuPlan::detect();
        if let Some(e) = error {
            tracing::warn!("CPU pinning off: {e}");
        }
        plan
    } else {
        rt::CpuPlan::default()
    };
    if plan.audio.is_empty() {
        tracing::info!("CPU pinning: none");
    } else {
        tracing::info!(
            "CPU pinning: audio threads on {:?}, others on {:?}",
            plan.audio,
            plan.others
        );
        if let Err(e) = rt::set_current_thread_cpus(&plan.others) {
            tracing::warn!("CPU pinning of the main thread failed: {e}");
        }
    }
    let controls = (config.controls_mode != mxl_alsa_gateway::controls::Mode::Off).then(|| {
        Arc::new(mxl_alsa_gateway::controls::Controls::alsa(
            config
                .controls_device
                .as_deref()
                .unwrap_or(&config.alsa_device),
            config.controls_mode,
            config.controls_phantom,
        ))
    });
    let web = {
        let (m, s) = (metrics.clone(), stop.clone());
        std::thread::spawn(move || mxl_alsa_gateway::http::serve(listener, m, s, controls))
    };

    if let Some(priority) = config.rt_priority {
        match rt::raise_sys_nice() {
            Ok(rt::Raise::Already | rt::Raise::Raised) => {}
            // Without the capability the limit `rtprio` of the container may still allow
            // it: each thread warns when it really gets no priority.
            Ok(rt::Raise::NotPermitted) => {
                tracing::info!(
                    "GATEWAY_RT_PRIORITY={priority}: no CAP_SYS_NICE, relying on the rtprio limit"
                );
            }
            Err(e) => tracing::warn!("capability check failed: {e}"),
        }
    }

    // Probe the card once: a rate, format or channel count it cannot do is a
    // configuration error (exit 78); a missing or busy card is retried by the card thread.
    let card_config = CardConfig {
        device: config.alsa_device.clone(),
        direction: config.direction,
        channels: config.alsa_channels,
        format: config.format,
        period_frames: config.period_frames,
        periods: config.periods,
    };
    let mut period = config.period_frames as usize;
    let mut alsa_buffer = period * config.periods as usize;
    match Card::open(&card_config) {
        Ok(card) => {
            period = card.period;
            alsa_buffer = card.buffer;
            tracing::info!(
                "card probe: {} ch, {}, period {} frames, buffer {} frames",
                card.channels,
                card.format.name(),
                card.period,
                card.buffer
            );
        }
        Err(OpenError::Config(e)) => {
            return Err((EXIT_CONFIG, format!("{}: {e}", config.alsa_device)))
        }
        Err(OpenError::Missing(e)) => tracing::warn!("card not available yet: {e}"),
    }

    // MXL: library, own output domain, one flow per port
    let api = mxlio::load().map_err(|e| (EXIT_UNAVAILABLE, e))?;
    domain::check_scan_path(&config.scan_path).map_err(|e| (EXIT_UNAVAILABLE, e))?;
    // capture publishes flows in its own output domain; playback only reads
    let out = if capture {
        let out = domain::ensure_output_domain(
            &config.output_domain_dir,
            config.output_domain_id,
            &config.nmos_label,
            config.history_ns,
        )
        .map_err(|e| (EXIT_UNAVAILABLE, format!("output domain: {e}")))?;
        if out.foreign {
            return Err((
                EXIT_CONFIG,
                format!(
                    "{} already is the domain {}, not MXL_OUTPUT_DOMAIN_ID {}; nothing was written",
                    config.output_domain_dir.display(),
                    out.id,
                    config.output_domain_id
                ),
            ));
        }
        tracing::info!(
            "output domain {} at {}",
            out.id,
            config.output_domain_dir.display()
        );
        Some(out)
    } else {
        None
    };
    let instance = if capture {
        Some(Arc::new(
            WriterInstance::new(api.clone(), &config.output_domain_dir)
                .map_err(|e| (EXIT_UNAVAILABLE, e))?,
        ))
    } else {
        None
    };
    // the NMOS node needs a runtime; the audio threads do not use it
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| (EXIT_UNAVAILABLE, format!("runtime: {e}")))?;
    let _enter = runtime.enter();
    let port_defs = ports(config.direction, &config.groups);
    let commit = config.commit_samples as usize;
    let channels = config.alsa_channels as usize;

    // playback: one control channel per receiver, from the activations to the audio thread
    let mut play_ports = Vec::new();
    // old sources are dropped (munmap, close) off the audio thread
    let (graveyard, dead) =
        std::sync::mpsc::channel::<Box<dyn mxl_alsa_gateway::player::Source + Send>>();
    std::thread::spawn(move || while dead.recv().is_ok() {});
    // capture: the switch of each sender's flow (its master_enable)
    let mut gates = std::collections::HashMap::new();
    if capture {
        for port in &port_defs {
            gates.insert(
                nmos::port_key(&port.label),
                nmos::Gate {
                    enabled: Arc::new(AtomicBool::new(true)),
                },
            );
        }
    }
    let hub = {
        let mut hub_ports = std::collections::HashMap::new();
        for port in &port_defs {
            let (tx, rx) = std::sync::mpsc::channel();
            let hub_port = Arc::new(nmos::HubPort::new(tx, port.channels as usize));
            let reconnect = hub_port.reconnect.clone();
            hub_ports.insert(nmos::port_key(&port.label), hub_port);
            play_ports.push(PlayPort::new(
                port.first_channel as usize..(port.first_channel + port.channels) as usize,
                rx,
                commit,
                graveyard.clone(),
                reconnect,
            ));
        }
        // a read waits for the data for at most a quarter of a block
        let timeout = std::time::Duration::from_nanos(
            (commit as u64 * 1_000_000_000 / 48_000 / 4).max(100_000),
        );
        Some(Arc::new(nmos::Hub {
            api: Some(api.clone()),
            stop: stop.clone(),
            read_timeout: timeout,
            ports: hub_ports,
            gates: gates.clone(),
            scan_path: config.scan_path.clone(),
            own: config.output_domain_dir.clone(),
        }))
    };
    let node = nmos::create_node(&config, hub).map_err(|e| (EXIT_CONFIG, e))?;

    let mut port_list = Vec::new();
    if let Some(instance) = &instance {
        // flows that a crashed instance left behind (no writer holds them) go away
        if let Err(e) = instance.garbage_collect() {
            tracing::warn!("{e}");
        }
        for port in &port_defs {
            let ids = nmos::output_ids(&node, &config.nmos_seed, port);
            let flow = ids.mxl_flow;
            let def = audio_flow_def(
                flow,
                ids.source,
                ids.device,
                &format!("{} {}", config.nmos_label, port.label),
                port.channels as usize,
            );
            let writer = instance
                .create_samples_writer(&def, config.commit_samples)
                .map_err(|e| (EXIT_UNAVAILABLE, format!("flow {}: {e}", port.label)))?;
            if !writer.created
                && (writer.commit_hint != config.commit_samples
                    || writer.channels != port.channels as usize)
            {
                return Err((
                    EXIT_UNAVAILABLE,
                    format!(
                        "flow {flow} of {} exists with {} channels and commit hint {}; remove {} and restart",
                        port.label,
                        writer.channels,
                        writer.commit_hint,
                        config.output_domain_dir.display()
                    ),
                ));
            }
            tracing::info!(
                "flow {flow} for {} ({} ch, ring {} samples, commit hint {})",
                port.label,
                port.channels,
                writer.buffer_length,
                writer.commit_hint
            );
            let make = {
                let (instance, def, commit) =
                    (instance.clone(), def.clone(), config.commit_samples);
                Box::new(move || instance.create_samples_writer(&def, commit))
            };
            let gate = gates
                .get(&nmos::port_key(&port.label))
                .map(|g| g.enabled.clone())
                .unwrap_or_default();
            port_list.push(Port {
                channels: port.first_channel as usize
                    ..(port.first_channel + port.channels) as usize,
                sink: Box::new(SwitchedWriter::new(writer, gate, make)),
            });
        }
    }
    for port in &port_defs {
        if capture {
            let ids = nmos::output_ids(&node, &config.nmos_seed, port);
            nmos::insert_output(&node, &config, port, &ids).map_err(|e| (EXIT_CONFIG, e))?;
        } else {
            nmos::insert_input(&node, &config, port).map_err(|e| (EXIT_CONFIG, e))?;
        }
    }
    for e in runtime.block_on(node.restore(state::load_connections(&config.state_dir))) {
        tracing::warn!("restoring a saved connection failed: {e:?}");
    }
    let nmos_addr = std::net::SocketAddr::from(([0, 0, 0, 0], config.nmos_port));
    let nmos_server = runtime
        .block_on(node.bind(nmos_addr))
        .map_err(|e| (EXIT_UNAVAILABLE, format!("NMOS_PORT: {e}")))?;
    node.start_registration();
    runtime.spawn(nmos_server.run());
    {
        // /readyz: the registry was reached once, when one is required
        let (node, metrics) = (node.clone(), metrics.clone());
        runtime.spawn(async move {
            loop {
                let ok = !node.registration_required() || node.is_registered();
                metrics.nmos_ok.store(ok, Relaxed);
                if ok {
                    // once reached, a registry outage does not make the pod unready
                    metrics.registry_seen.store(true, Relaxed);
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
    }
    metrics.flows_ready.store(true, Relaxed);

    // card thread and the thread on the commit grid
    let target = config.fifo_target.map_or(commit + period, |t| t as usize);
    if target < commit + period && capture {
        tracing::warn!(
            "FIFO_TARGET_SAMPLES {target} is below COMMIT_SAMPLES + the card's period ({}): expect underruns and gaps in the recording",
            commit + period
        );
    } else if target < period {
        tracing::warn!(
            "FIFO_TARGET_SAMPLES {target} is below the card's period ({period}): expect underruns"
        );
    }
    metrics.latency_fixed_frames.store(
        if capture {
            period as u64
        } else {
            alsa_buffer as u64
        },
        Relaxed,
    );
    if !capture {
        metrics
            .read_delay_frames
            .store(u64::from(config.playback_delay), Relaxed);
    }
    let (producer, consumer) = fifo((target * 8).max(4800), channels);
    let capacity = (target * 8).max(4800);
    let card_ok = Arc::new(AtomicBool::new(false));
    let priority = config.rt_priority;
    let _ = metrics
        .grid_thread
        .set(if capture { "writer" } else { "player" });
    let (card, grid) = if capture {
        let card = {
            let (m, ok, s) = (metrics.clone(), card_ok.clone(), stop.clone());
            {
                let cpus = plan.audio.clone();
                std::thread::spawn(move || {
                    pin("card", &cpus);
                    run_card(&card_config, producer, &m, &ok, &s, priority)
                })
            }
        };
        let grid = {
            let (m, ok, s) = (metrics.clone(), card_ok.clone(), stop.clone());
            let cpus = plan.audio.clone();
            std::thread::spawn(move || {
                pin("writer", &cpus);
                raise_priority("writer", priority, &m);
                let maker = BlockMaker::new(consumer, channels, commit, target, period);
                run_writer(&WriterConfig { commit }, maker, port_list, &m, &ok, &s);
            })
        };
        (card, grid)
    } else {
        let card = {
            let (m, ok, s) = (metrics.clone(), card_ok.clone(), stop.clone());
            let cpus = plan.audio.clone();
            std::thread::spawn(move || {
                pin("card", &cpus);
                run_playback_card(&card_config, consumer, target, &m, &ok, &s, priority)
            })
        };
        let grid = {
            let (m, ok, s) = (metrics.clone(), card_ok.clone(), stop.clone());
            let delay = config.playback_delay as usize;
            let cpus = plan.audio.clone();
            std::thread::spawn(move || {
                pin("player", &cpus);
                raise_priority("player", priority, &m);
                let player = BlockPlayer::new(producer, capacity, channels, commit, target, period);
                run_player(
                    &PlayerConfig { commit, delay },
                    player,
                    play_ports,
                    &m,
                    &ok,
                    &s,
                );
            })
        };
        (card, grid)
    };
    if capture {
        tracing::info!("running: {} -> MXL", config.alsa_device);
    } else {
        tracing::info!("running: MXL -> {}", config.alsa_device);
    }

    let mut failure = None;
    while !TERM.load(Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if grid.is_finished() || card.is_finished() || web.is_finished() {
            failure = Some("an audio or web thread ended unexpectedly".to_string());
            break;
        }
    }
    tracing::info!("stopping");
    stop.store(true, Relaxed);
    // leave the registry first, then wait for the threads (at most SHUTDOWN_TIMEOUT_S)
    runtime.block_on(node.shutdown(config.shutdown_timeout));
    let deadline = std::time::Instant::now() + config.shutdown_timeout;
    while !(grid.is_finished() && card.is_finished() && web.is_finished())
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if grid.is_finished() {
        let _ = grid.join();
    }
    if card.is_finished() {
        let _ = card.join();
    }
    if web.is_finished() {
        let _ = web.join();
    }
    if let Some(message) = failure {
        return Err((1, message));
    }
    if let Some(out) = out {
        if config.cleanup_on_exit && !out.foreign {
            if let Err(e) =
                domain::remove_output_domain(&config.output_domain_dir, &config.scan_path)
            {
                tracing::warn!("{e}");
            }
        }
    }
    Ok(if TERM_SIGNAL.load(Relaxed) == libc::SIGTERM {
        143
    } else {
        0
    })
}

/// Pin the calling thread to `cpus` (nothing to do for an empty list).
fn pin(name: &str, cpus: &[usize]) {
    if !cpus.is_empty() {
        if let Err(e) = rt::set_current_thread_cpus(cpus) {
            tracing::warn!("{name} thread: pinning to {cpus:?} failed: {e}");
        }
    }
}

/// Give the calling thread SCHED_FIFO when asked for (logs and goes on if it fails).
fn raise_priority(name: &str, priority: Option<u8>, metrics: &Metrics) {
    if let Some(p) = priority {
        // SAFETY: pthread_self is always valid.
        match rt::set_thread_fifo(unsafe { libc::pthread_self() }, p) {
            Ok(()) => metrics.rt_active.store(true, Relaxed),
            Err(e) => tracing::warn!("{name} thread: SCHED_FIFO {p} failed: {e}"),
        }
    }
}
