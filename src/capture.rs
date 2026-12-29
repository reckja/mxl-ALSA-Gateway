//! The card threads: capture reads periods from an ALSA device into the FIFO,
//! playback (`run_playback_card`) writes periods from the FIFO to it.
//!
//! The thread never blocks on anything but the card, never allocates after start,
//! and drops a period (counted) when the FIFO is full. A lost card is reopened
//! every second; while it is gone `card_ok` is false and the writer commits silence.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction as AlsaDirection, ValueOr};

use crate::groups::Direction;

use crate::convert::{decode_interleaved, SampleFormat};
use crate::engine::nap;
use crate::metrics::Metrics;

pub struct CardConfig {
    pub device: String,
    pub direction: Direction,
    pub channels: u32,
    pub format: Option<SampleFormat>,
    pub period_frames: u32,
    pub periods: u32,
}

/// An opened and started capture device.
pub struct Card {
    pcm: PCM,
    pub format: SampleFormat,
    pub period: usize,
    pub channels: usize,
}

const AUTO_ORDER: [SampleFormat; 3] = [
    SampleFormat::S32Le,
    SampleFormat::S24_3Le,
    SampleFormat::S16Le,
];

fn alsa_format(f: SampleFormat) -> Format {
    match f {
        SampleFormat::S16Le => Format::S16LE,
        SampleFormat::S24_3Le => Format::S243LE,
        SampleFormat::S32Le => Format::S32LE,
    }
}

/// Why a card could not be opened: `Missing` (absent or busy) is retried, `Config`
/// (rate, format or channel count not supported) is a configuration error.
#[derive(Debug)]
pub enum OpenError {
    Missing(String),
    Config(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Missing(m) | OpenError::Config(m) => f.write_str(m),
        }
    }
}

const EBUSY: i32 = 16;

fn classify(message: String, e: &alsa::Error) -> OpenError {
    if e.errno() == EBUSY {
        OpenError::Missing(message)
    } else {
        OpenError::Config(message)
    }
}

impl Card {
    pub fn open(config: &CardConfig) -> Result<Self, OpenError> {
        let pcm = PCM::new(
            &config.device,
            match config.direction {
                Direction::Capture => AlsaDirection::Capture,
                Direction::Playback => AlsaDirection::Playback,
            },
            false,
        )
        .map_err(|e| OpenError::Missing(format!("open {}: {e}", config.device)))?;
        let formats: Vec<SampleFormat> = match config.format {
            Some(f) => vec![f],
            None => AUTO_ORDER.to_vec(),
        };
        let mut chosen = None;
        let period;
        {
            let hwp = HwParams::any(&pcm).map_err(|e| classify(format!("hw params: {e}"), &e))?;
            hwp.set_access(Access::RWInterleaved)
                .map_err(|e| classify(format!("interleaved access: {e}"), &e))?;
            hwp.set_channels(config.channels)
                .map_err(|e| classify(format!("{} channels: {e}", config.channels), &e))?;
            hwp.set_rate(48_000, ValueOr::Nearest)
                .map_err(|e| classify(format!("48 kHz: {e}"), &e))?;
            for f in formats {
                if hwp.set_format(alsa_format(f)).is_ok() {
                    chosen = Some(f);
                    break;
                }
            }
            let format = chosen.ok_or_else(|| {
                OpenError::Config(match config.format {
                    Some(f) => format!("the card does not support {}", f.name()),
                    None => "the card supports none of S32_LE, S24_3LE, S16_LE".into(),
                })
            })?;
            hwp.set_period_size_near(i64::from(config.period_frames), ValueOr::Nearest)
                .map_err(|e| classify(format!("period size: {e}"), &e))?;
            hwp.set_periods(config.periods, ValueOr::Nearest)
                .map_err(|e| classify(format!("periods: {e}"), &e))?;
            pcm.hw_params(&hwp)
                .map_err(|e| classify(format!("apply hw params: {e}"), &e))?;
            period = hwp
                .get_period_size()
                .map_err(|e| classify(format!("read period size: {e}"), &e))?
                as usize;
            let rate = hwp
                .get_rate()
                .map_err(|e| classify(format!("read rate: {e}"), &e))?;
            if rate != 48_000 {
                return Err(OpenError::Config(format!(
                    "the card runs at {rate} Hz, not 48000"
                )));
            }
            chosen = Some(format);
        }
        {
            let swp = pcm
                .sw_params_current()
                .map_err(|e| classify(format!("sw params: {e}"), &e))?;
            swp.set_avail_min(period as i64)
                .map_err(|e| classify(format!("avail min: {e}"), &e))?;
            // capture starts at once; playback starts when the first period is written
            let threshold = match config.direction {
                Direction::Capture => 1,
                Direction::Playback => period as i64,
            };
            swp.set_start_threshold(threshold)
                .map_err(|e| classify(format!("start threshold: {e}"), &e))?;
            pcm.sw_params(&swp)
                .map_err(|e| classify(format!("apply sw params: {e}"), &e))?;
        }
        pcm.prepare()
            .map_err(|e| classify(format!("prepare: {e}"), &e))?;
        if config.direction == Direction::Capture {
            pcm.start()
                .map_err(|e| classify(format!("start: {e}"), &e))?;
        }
        Ok(Self {
            pcm,
            format: chosen.unwrap_or(SampleFormat::S32Le),
            period,
            channels: config.channels as usize,
        })
    }
}

/// Run until `stop`. `priority` is applied to this thread when given.
pub fn run_card(
    config: &CardConfig,
    mut fifo: rtrb::Producer<f32>,
    metrics: &Metrics,
    card_ok: &AtomicBool,
    stop: &AtomicBool,
    priority: Option<u8>,
) {
    if let Some(p) = priority {
        // SAFETY: pthread_self is always valid.
        match crate::rt::set_thread_fifo(unsafe { libc::pthread_self() }, p) {
            Ok(()) => tracing::info!("card thread: SCHED_FIFO {p}"),
            Err(e) => tracing::warn!("card thread: SCHED_FIFO {p} failed: {e}"),
        }
    }
    let mut logged_open_error = false;
    while !stop.load(Relaxed) {
        let card = match Card::open(config) {
            Ok(card) => card,
            Err(e) => {
                if !logged_open_error {
                    tracing::error!("{e}");
                    logged_open_error = true;
                }
                metrics.card_open.store(false, Relaxed);
                card_ok.store(false, Relaxed);
                for _ in 0..20 {
                    if stop.load(Relaxed) {
                        return;
                    }
                    nap(50);
                }
                continue;
            }
        };
        logged_open_error = false;
        tracing::info!(
            "card open: {} {} ch, {}, period {} frames",
            config.device,
            card.channels,
            card.format.name(),
            card.period
        );
        metrics.card_open.store(true, Relaxed);
        card_ok.store(true, Relaxed);
        read_loop(&card, &mut fifo, metrics, stop);
        metrics.card_open.store(false, Relaxed);
        card_ok.store(false, Relaxed);
        if !stop.load(Relaxed) {
            metrics.device_losses.fetch_add(1, Relaxed);
            tracing::error!("card lost; reopening");
            nap(500);
        }
    }
}

fn read_loop(card: &Card, fifo: &mut rtrb::Producer<f32>, metrics: &Metrics, stop: &AtomicBool) {
    let io = card.pcm.io_bytes();
    let bytes = card.format.bytes();
    let mut raw = vec![0u8; card.period * card.channels * bytes];
    let mut samples = vec![0.0f32; card.period * card.channels];
    let mut xruns_in_a_row = 0u32;
    while !stop.load(Relaxed) {
        // wake up at least every 100 ms, so a stop request is seen
        if !matches!(card.pcm.wait(Some(100)), Ok(true))
            && card.pcm.state() == alsa::pcm::State::Running
        {
            continue;
        }
        match io.readi(&mut raw) {
            Ok(frames) => {
                xruns_in_a_row = 0;
                let n = frames * card.channels;
                let Ok(count) = decode_interleaved(card.format, &raw[..n * bytes], &mut samples)
                else {
                    continue;
                };
                match fifo.write_chunk_uninit(count) {
                    Ok(chunk) => {
                        chunk.fill_from_iter(samples[..count].iter().copied());
                    }
                    Err(_) => {
                        metrics.overruns.fetch_add(1, Relaxed);
                    }
                }
            }
            Err(e) => {
                // an xrun is recoverable; anything else means the card is gone
                const EINTR: i32 = 4;
                const EPIPE: i32 = 32;
                const ESTRPIPE: i32 = 86;
                let errno = e.errno();
                if card.pcm.try_recover(e, true).is_ok() {
                    if errno == EPIPE || errno == ESTRPIPE {
                        metrics.xruns.fetch_add(1, Relaxed);
                    }
                    let _ = card.pcm.start();
                    if errno != EINTR {
                        // back off when the driver keeps failing
                        xruns_in_a_row += 1;
                        if xruns_in_a_row > 3 {
                            nap(5);
                        }
                    }
                } else {
                    return;
                }
            }
        }
    }
}

/// Run the playback card until `stop`: wait for the FIFO to reach `target` frames,
/// then hand the card one period at a time. A period the FIFO cannot fill is played
/// as silence (counted) and the FIFO primes again.
pub fn run_playback_card(
    config: &CardConfig,
    mut fifo: rtrb::Consumer<f32>,
    target: usize,
    metrics: &Metrics,
    card_ok: &AtomicBool,
    stop: &AtomicBool,
    priority: Option<u8>,
) {
    if let Some(p) = priority {
        // SAFETY: pthread_self is always valid.
        match crate::rt::set_thread_fifo(unsafe { libc::pthread_self() }, p) {
            Ok(()) => tracing::info!("card thread: SCHED_FIFO {p}"),
            Err(e) => tracing::warn!("card thread: SCHED_FIFO {p} failed: {e}"),
        }
    }
    let mut logged_open_error = false;
    while !stop.load(Relaxed) {
        let card = match Card::open(config) {
            Ok(card) => card,
            Err(e) => {
                if !logged_open_error {
                    tracing::error!("{e}");
                    logged_open_error = true;
                }
                metrics.card_open.store(false, Relaxed);
                card_ok.store(false, Relaxed);
                for _ in 0..20 {
                    if stop.load(Relaxed) {
                        return;
                    }
                    nap(50);
                }
                continue;
            }
        };
        logged_open_error = false;
        tracing::info!(
            "card open: {} {} ch, {}, period {} frames",
            config.device,
            card.channels,
            card.format.name(),
            card.period
        );
        // whatever is in the FIFO is old
        let n = fifo.slots();
        if let Ok(chunk) = fifo.read_chunk(n) {
            chunk.commit_all();
        }
        metrics.card_open.store(true, Relaxed);
        card_ok.store(true, Relaxed);
        write_loop(&card, &mut fifo, target, metrics, stop);
        metrics.card_open.store(false, Relaxed);
        card_ok.store(false, Relaxed);
        if !stop.load(Relaxed) {
            metrics.device_losses.fetch_add(1, Relaxed);
            tracing::error!("card lost; reopening");
            nap(500);
        }
    }
}

fn write_loop(
    card: &Card,
    fifo: &mut rtrb::Consumer<f32>,
    target: usize,
    metrics: &Metrics,
    stop: &AtomicBool,
) {
    let io = card.pcm.io_bytes();
    let bytes = card.format.bytes();
    let samples_per_period = card.period * card.channels;
    let mut raw = vec![0u8; samples_per_period * bytes];
    let mut period = vec![0.0f32; samples_per_period];
    let mut primed = false;
    let mut xruns_in_a_row = 0u32;
    while !stop.load(Relaxed) {
        // wake up at least every 100 ms, so a stop request is seen
        if !matches!(card.pcm.wait(Some(100)), Ok(true))
            && card.pcm.state() == alsa::pcm::State::Running
        {
            continue;
        }
        let have = fifo.slots() / card.channels;
        // Before the first period (and after an underrun) the card plays silence
        // until the FIFO has reached its target.
        if !primed && have >= target {
            primed = true;
        }
        if primed && have >= card.period {
            if let Ok(chunk) = fifo.read_chunk(samples_per_period) {
                let (a, b) = chunk.as_slices();
                period[..a.len()].copy_from_slice(a);
                period[a.len()..].copy_from_slice(b);
                chunk.commit_all();
            }
        } else {
            if primed {
                metrics.underruns.fetch_add(1, Relaxed);
                primed = false;
            }
            period.fill(0.0);
        }
        metrics.fill_frames.store(have as u64, Relaxed);
        if crate::convert::encode_interleaved(card.format, &period, &mut raw).is_err() {
            continue;
        }
        match io.writei(&raw) {
            Ok(_) => xruns_in_a_row = 0,
            Err(e) => {
                const EINTR: i32 = 4;
                const EPIPE: i32 = 32;
                const ESTRPIPE: i32 = 86;
                let errno = e.errno();
                if card.pcm.try_recover(e, true).is_ok() {
                    if errno == EPIPE || errno == ESTRPIPE {
                        metrics.xruns.fetch_add(1, Relaxed);
                        // the card ran dry: start over from a primed FIFO
                        primed = false;
                    }
                    if errno != EINTR {
                        xruns_in_a_row += 1;
                        if xruns_in_a_row > 3 {
                            nap(5);
                        }
                    }
                } else {
                    return;
                }
            }
        }
    }
}
