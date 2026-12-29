use std::net::TcpListener;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;

use mxl_alsa_gateway::capture::{run_card, Card, CardConfig, OpenError};
use mxl_alsa_gateway::config::{Config, MXL_REVISION};
use mxl_alsa_gateway::engine::{fifo, run_writer, BlockMaker, Port, WriterConfig};
use mxl_alsa_gateway::groups::{ports, Direction};
use mxl_alsa_gateway::metrics::Metrics;
use mxl_alsa_gateway::mxlio::{self, audio_flow_def, domain, writer::WriterInstance};
use mxl_alsa_gateway::nmos;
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
    if config.direction != Direction::Capture {
        return Err((
            EXIT_CONFIG,
            "ALSA_DIRECTION=playback is not implemented in this version".into(),
        ));
    }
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
    let web = {
        let (m, s) = (metrics.clone(), stop.clone());
        std::thread::spawn(move || mxl_alsa_gateway::http::serve(listener, m, s))
    };

    if let Some(priority) = config.rt_priority {
        match rt::raise_sys_nice() {
            Ok(rt::Raise::Already | rt::Raise::Raised) => {}
            Ok(rt::Raise::NotPermitted) => {
                tracing::warn!("GATEWAY_RT_PRIORITY={priority} but CAP_SYS_NICE is not available; running without real-time priority");
            }
            Err(e) => tracing::warn!("capability check failed: {e}"),
        }
    }

    // Probe the card once: a rate, format or channel count it cannot do is a
    // configuration error (exit 78); a missing or busy card is retried by the card thread.
    let card_config = CardConfig {
        device: config.alsa_device.clone(),
        channels: config.alsa_channels,
        format: config.format,
        period_frames: config.period_frames,
        periods: config.periods,
    };
    let mut period = config.period_frames as usize;
    match Card::open(&card_config) {
        Ok(card) => {
            period = card.period;
            tracing::info!(
                "card probe: {} ch, {}, period {} frames",
                card.channels,
                card.format.name(),
                card.period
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
    let out = domain::ensure_output_domain(
        &config.output_domain_dir,
        config.output_domain_id,
        &config.nmos_label,
        config.history_ns,
    )
    .map_err(|e| (EXIT_UNAVAILABLE, format!("output domain: {e}")))?;
    tracing::info!(
        "output domain {} at {}",
        out.id,
        config.output_domain_dir.display()
    );
    let instance = Arc::new(
        WriterInstance::new(api, &config.output_domain_dir).map_err(|e| (EXIT_UNAVAILABLE, e))?,
    );
    // the NMOS node needs a runtime; the audio threads do not use it
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| (EXIT_UNAVAILABLE, format!("runtime: {e}")))?;
    let _enter = runtime.enter();
    let node = nmos::create_node(&config).map_err(|e| (EXIT_CONFIG, e))?;
    let port_defs = ports(config.direction, &config.groups);
    let mut port_list = Vec::new();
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
        port_list.push(Port {
            channels: port.first_channel as usize..(port.first_channel + port.channels) as usize,
            sink: Box::new(writer),
        });
    }
    for port in &port_defs {
        let ids = nmos::output_ids(&node, &config.nmos_seed, port);
        nmos::insert_output(&node, &config, port, &ids).map_err(|e| (EXIT_CONFIG, e))?;
    }
    runtime.block_on(node.restore(state::load_connections(&config.state_dir)));
    let nmos_addr = std::net::SocketAddr::from(([0, 0, 0, 0], config.nmos_port));
    let nmos_server = runtime
        .block_on(node.bind(nmos_addr))
        .map_err(|e| (EXIT_UNAVAILABLE, format!("NMOS_PORT: {e}")))?;
    node.start_registration();
    runtime.spawn(nmos_server.run());
    {
        // /readyz: registered with the registry, when one is required
        let (node, metrics) = (node.clone(), metrics.clone());
        runtime.spawn(async move {
            loop {
                let ok = !node.registration_required() || node.is_registered();
                metrics.nmos_ok.store(ok, Relaxed);
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
    }
    metrics.flows_ready.store(true, Relaxed);

    // card thread and writer thread
    let target = config
        .fifo_target
        .map_or(config.commit_samples as usize + period, |t| t as usize);
    let commit = config.commit_samples as usize;
    let channels = config.alsa_channels as usize;
    let (producer, consumer) = fifo((target * 8).max(4800), channels);
    let card_ok = Arc::new(AtomicBool::new(false));
    let card = {
        let (m, ok, s) = (metrics.clone(), card_ok.clone(), stop.clone());
        let priority = config.rt_priority;
        std::thread::spawn(move || run_card(&card_config, producer, &m, &ok, &s, priority))
    };
    let writer = {
        let (m, ok, s) = (metrics.clone(), card_ok.clone(), stop.clone());
        let priority = config.rt_priority;
        std::thread::spawn(move || {
            if let Some(p) = priority {
                // SAFETY: pthread_self is always valid.
                if let Err(e) = rt::set_thread_fifo(unsafe { libc::pthread_self() }, p) {
                    tracing::warn!("writer thread: SCHED_FIFO {p} failed: {e}");
                }
            }
            let maker = BlockMaker::new(consumer, channels, commit, target, period);
            run_writer(&WriterConfig { commit }, maker, port_list, &m, &ok, &s);
        })
    };
    tracing::info!("running: {} -> MXL", config.alsa_device);

    let mut failure = None;
    while !TERM.load(Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if writer.is_finished() || card.is_finished() || web.is_finished() {
            failure = Some("an audio or web thread ended unexpectedly".to_string());
            break;
        }
    }
    tracing::info!("stopping");
    stop.store(true, Relaxed);
    // leave the registry first, then wait for the threads (at most SHUTDOWN_TIMEOUT_S)
    runtime.block_on(node.shutdown(config.shutdown_timeout));
    let deadline = std::time::Instant::now() + config.shutdown_timeout;
    while !(writer.is_finished() && card.is_finished() && web.is_finished())
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if writer.is_finished() {
        let _ = writer.join();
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
    if config.cleanup_on_exit && !out.foreign {
        if let Err(e) = domain::remove_output_domain(&config.output_domain_dir, &config.scan_path) {
            tracing::warn!("{e}");
        }
    }
    Ok(if TERM_SIGNAL.load(Relaxed) == libc::SIGTERM {
        143
    } else {
        0
    })
}
