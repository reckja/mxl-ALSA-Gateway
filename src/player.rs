//! The playback path between the MXL flows and the card FIFO.
//!
//! One thread runs on the same TAI commit grid as the capture writer. In every
//! block it reads the connected flows (a fixed `delay` behind the clock, so the
//! senders have committed what is read), stretches the block by at most one sample
//! to follow the card's clock (see `servo`) and pushes it into a lock-free FIFO of
//! frame-interleaved `f32`. The card thread (`capture::run_playback_card`) takes
//! periods out of it. A receiver without a flow, or a block that is not there in
//! time, is played as silence.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use crate::metrics::Metrics;
use crate::resample::stretch;
use crate::servo::DriftServo;
use crate::timing::{index_at, sleep_until_tai, tai_ns, time_of, NANOS};

/// Why a block could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceError {
    /// Not there in time (too early or too late); the next block may work.
    Missed,
    /// The flow is gone or unusable; the source is dropped.
    Gone,
}

/// Where the samples of one receiver come from.
pub trait Source {
    /// Fill each plane with `count` samples: the range `[end - count, end)`.
    fn read(&mut self, end: u64, count: usize, planes: &mut [Vec<f32>]) -> Result<(), SourceError>;

    /// The least delay behind the clock (in samples) at which this source has its data
    /// ready, from its commit batch size. 0: no requirement.
    fn required_delay(&self) -> usize {
        0
    }

    /// The most that can be read behind the head (in samples): what the flow keeps for
    /// readers. `usize::MAX`: no limit.
    fn readable_span(&self) -> usize {
        usize::MAX
    }
}

/// A change of the connection of a receiver: a new source, or none.
pub type Connection = Option<Box<dyn Source + Send>>;

/// One receiver with the device channels it plays on.
pub struct PlayPort {
    pub channels: Range<usize>,
    /// Connection changes from the NMOS side, applied at the next block.
    pub control: Receiver<Connection>,
    source: Option<Box<dyn Source + Send>>,
    /// Where a replaced source goes to be dropped off the audio thread.
    graveyard: Sender<Box<dyn Source + Send>>,
    /// Set when the source was dropped because it is gone or silent for too long: the
    /// NMOS side opens the flow again.
    reconnect: Arc<AtomicBool>,
    /// Delay behind the clock for the current source.
    delay: usize,
    misses_in_a_row: u32,
    planes: Vec<Vec<f32>>,
}

impl PlayPort {
    pub fn new(
        channels: Range<usize>,
        control: Receiver<Connection>,
        commit: usize,
        graveyard: Sender<Box<dyn Source + Send>>,
        reconnect: Arc<AtomicBool>,
    ) -> Self {
        let planes = vec![vec![0.0; commit + 3]; channels.len()];
        Self {
            channels,
            control,
            source: None,
            graveyard,
            reconnect,
            delay: 0,
            misses_in_a_row: 0,
            planes,
        }
    }

    /// Whether a flow is connected.
    pub fn connected(&self) -> bool {
        self.source.is_some()
    }
}

/// Pushes blocks into the FIFO. Free of threads and clocks, so it is tested with a
/// simulated card.
pub struct BlockPlayer {
    fifo: rtrb::Producer<f32>,
    capacity_frames: usize,
    channels: usize,
    commit: usize,
    target: usize,
    servo: DriftServo,
    /// The input block: one plane per device channel, `commit + 3` samples: the sample
    /// before the block, the block, and two after it (for the interpolation).
    pub input: Vec<Vec<f32>>,
    out: Vec<f32>,
    interleaved: Vec<f32>,
}

/// What `push` did with the block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    Frames(usize),
    /// The card is not playing: the block was dropped.
    NoCard,
    /// The FIFO was far too full or full: the block was dropped.
    Dropped,
}

impl BlockPlayer {
    pub fn new(
        fifo: rtrb::Producer<f32>,
        capacity_frames: usize,
        channels: usize,
        commit: usize,
        target: usize,
        period: usize,
    ) -> Self {
        let mut servo = DriftServo::new(target, commit);
        servo.set_slack(period);
        Self {
            fifo,
            capacity_frames,
            channels,
            commit,
            target,
            servo,
            input: vec![vec![0.0; commit + 3]; channels],
            out: vec![0.0; commit + 1],
            interleaved: vec![0.0; (commit + 1) * channels],
        }
    }

    pub fn fill_frames(&self) -> usize {
        self.capacity_frames
            .saturating_sub(self.fifo.slots() / self.channels)
    }

    /// Learned drift in parts per billion (sign: positive when the card is slower).
    pub fn drift_ppb(&self) -> i64 {
        (self.servo.drift_ppm() * 1000.0) as i64
    }

    /// Push the block in `input`.
    pub fn push(&mut self, card_ok: bool, metrics: &Metrics) -> Pushed {
        let fill = self.fill_frames();
        metrics.fill_frames.store(fill as u64, Relaxed);
        if !card_ok {
            self.servo.reset();
            return Pushed::NoCard;
        }
        if self.servo.needs_resync(fill) {
            metrics.resyncs.fetch_add(1, Relaxed);
            self.servo.reset();
            if fill > self.target {
                // the card is not taking: let it catch up
                return Pushed::Dropped;
            }
        }
        // positive: the buffer is too full, so produce one frame less
        let adj = self.servo.update(fill);
        let out_len = (self.commit as i64 - i64::from(adj)).max(1) as usize;
        for c in 0..self.channels {
            // cannot fail: input has commit + 3 samples and out has at least out_len
            let _ = stretch(
                &self.input[c][..self.commit + 3],
                self.commit,
                &mut self.out[..out_len],
            );
            for (i, v) in self.out[..out_len].iter().enumerate() {
                self.interleaved[i * self.channels + c] = *v;
            }
        }
        let n = out_len * self.channels;
        match self.fifo.write_chunk_uninit(n) {
            Ok(chunk) => {
                chunk.fill_from_iter(self.interleaved[..n].iter().copied());
            }
            Err(_) => {
                metrics.overruns.fetch_add(1, Relaxed);
                return Pushed::Dropped;
            }
        }
        metrics.drift_ppb.store(self.drift_ppb(), Relaxed);
        Pushed::Frames(out_len)
    }
}

pub struct PlayerConfig {
    pub commit: usize,
    /// How far behind the clock the flows are read, in samples.
    pub delay: usize,
}

const ONE_SECOND: u64 = NANOS;

/// Samples kept between the oldest sample read and the end of what the flow keeps (1 ms).
const READ_MARGIN: usize = 48;

/// Blocks without data before a source is opened again (1 ms blocks: about a second).
const RECONNECT_AFTER_BLOCKS: u32 = 1000;

/// Read all ports for the block that ends (exclusive) at `head` into `player.input`.
pub fn read_ports(
    ports: &mut [PlayPort],
    player: &mut BlockPlayer,
    head: u64,
    config: &PlayerConfig,
    metrics: &Metrics,
) {
    let count = config.commit + 3;
    for port in ports.iter_mut() {
        while let Ok(connection) = port.control.try_recv() {
            if let Some(source) = &connection {
                // a source with big blocks needs a bigger delay (and a remote one more still)
                let wanted = config.delay.max(source.required_delay());
                // the block and the interpolation margin must lie inside what the flow keeps
                let most = source
                    .readable_span()
                    .saturating_sub(config.commit + 3 + READ_MARGIN);
                port.delay = wanted.min(most);
                tracing::info!(
                    "receiver on channels {:?}: read delay {} samples ({:.1} ms), the source needs at least {}",
                    port.channels,
                    port.delay,
                    port.delay as f64 / 48.0,
                    source.required_delay()
                );
                if port.delay < wanted {
                    tracing::warn!(
                        "receiver on channels {:?}: the flow keeps only {} samples for readers; the delay is {} instead of {wanted}",
                        port.channels, source.readable_span(), port.delay
                    );
                }
            }
            port.misses_in_a_row = 0;
            if let Some(old) = std::mem::replace(&mut port.source, connection) {
                let _ = port.graveyard.send(old);
            }
        }
        // the block [head - delay - commit, head - delay), plus one sample before it and
        // two after it for the interpolation
        let end = head - port.delay as u64 + 2;
        let mut ok = false;
        let mut drop_source = false;
        if let Some(source) = port.source.as_mut() {
            match source.read(end, count, &mut port.planes) {
                Ok(()) => {
                    ok = true;
                    port.misses_in_a_row = 0;
                }
                Err(SourceError::Missed) => {
                    metrics.source_misses.fetch_add(1, Relaxed);
                    port.misses_in_a_row += 1;
                    // a source that never delivers may be a flow that was created again:
                    // after about a second the NMOS side opens it anew
                    drop_source = port.misses_in_a_row >= RECONNECT_AFTER_BLOCKS;
                }
                Err(SourceError::Gone) => {
                    // no logging here; `source_misses` counts it
                    metrics.source_misses.fetch_add(1, Relaxed);
                    drop_source = true;
                }
            }
        }
        if drop_source {
            if let Some(old) = port.source.take() {
                let _ = port.graveyard.send(old);
            }
            port.misses_in_a_row = 0;
            port.reconnect.store(true, Relaxed);
        }
        for (i, channel) in port.channels.clone().enumerate() {
            if ok {
                player.input[channel].copy_from_slice(&port.planes[i]);
            } else {
                player.input[channel].fill(0.0);
            }
        }
    }
    let connected = ports.iter().filter(|p| p.connected()).count();
    metrics.sources_connected.store(connected as u64, Relaxed);
    let delay = ports
        .iter()
        .filter(|p| p.connected())
        .map(|p| p.delay)
        .max()
        .unwrap_or(config.delay);
    metrics.read_delay_frames.store(delay as u64, Relaxed);
}

/// The playback loop. Returns when `stop` is set.
pub fn run_player(
    config: &PlayerConfig,
    mut player: BlockPlayer,
    mut ports: Vec<PlayPort>,
    metrics: &Metrics,
    card_ok: &AtomicBool,
    stop: &AtomicBool,
) {
    let commit = config.commit as u64;
    let block_ns = commit * NANOS / 48_000;
    let mut head = (index_at(tai_ns()) / commit + 1) * commit;
    while !stop.load(Relaxed) {
        let wake = time_of(head);
        let mut stepped_back = false;
        loop {
            let now = tai_ns();
            if now >= wake || stop.load(Relaxed) {
                break;
            }
            if !stepped_back && wake > now + ONE_SECOND + block_ns {
                stepped_back = true;
                metrics.clock_jumps.fetch_add(1, Relaxed);
                tracing::warn!("clock stepped back; waiting for it to pass the last block");
            }
            sleep_until_tai(wake.min(now + 50_000_000));
        }
        if stop.load(Relaxed) {
            break;
        }
        let now = tai_ns();
        if now > wake + ONE_SECOND {
            metrics.clock_jumps.fetch_add(1, Relaxed);
            head = (index_at(now) / commit + 1) * commit;
            continue;
        }
        if now > wake + block_ns {
            metrics.late_blocks.fetch_add(1, Relaxed);
        }
        read_ports(&mut ports, &mut player, head, config, metrics);
        player.push(card_ok.load(Relaxed), metrics);
        metrics.last_block_ns.store(now, Relaxed);
        metrics.blocks_written.fetch_add(1, Relaxed);
        head += commit;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fifo;
    use std::sync::mpsc::channel;

    /// A source that plays a ramp: sample `i` has the value `i as f32`.
    struct Ramp;
    impl Source for Ramp {
        fn read(
            &mut self,
            end: u64,
            count: usize,
            planes: &mut [Vec<f32>],
        ) -> Result<(), SourceError> {
            for (c, plane) in planes.iter_mut().enumerate() {
                for (i, v) in plane.iter_mut().take(count).enumerate() {
                    *v = (end - count as u64 + i as u64) as f32 + c as f32 * 1e6;
                }
            }
            Ok(())
        }
    }

    struct Fails(SourceError);
    impl Source for Fails {
        fn read(&mut self, _: u64, _: usize, _: &mut [Vec<f32>]) -> Result<(), SourceError> {
            Err(self.0)
        }
    }

    fn setup(
        channels: usize,
        commit: usize,
    ) -> (Vec<PlayPort>, std::sync::mpsc::Sender<Connection>) {
        let (tx, rx) = channel();
        (
            vec![PlayPort::new(
                0..channels,
                rx,
                commit,
                channel().0,
                Arc::default(),
            )],
            tx,
        )
    }

    fn pop_frames(cons: &mut rtrb::Consumer<f32>, frames: usize, channels: usize) -> Vec<f32> {
        let chunk = cons.read_chunk(frames * channels).unwrap();
        let (a, b) = chunk.as_slices();
        let v: Vec<f32> = a.iter().chain(b).copied().collect();
        chunk.commit_all();
        v
    }

    #[test]
    fn the_delay_stays_inside_what_the_flow_keeps() {
        struct Short;
        impl Source for Short {
            fn read(&mut self, _: u64, _: usize, p: &mut [Vec<f32>]) -> Result<(), SourceError> {
                p.iter_mut().for_each(|v| v.fill(0.0));
                Ok(())
            }
            fn required_delay(&self) -> usize {
                2880
            }
            fn readable_span(&self) -> usize {
                1000
            }
        }
        let (mut ports, tx) = setup(1, 48);
        let (prod, _cons) = fifo(4096, 1);
        let mut player = BlockPlayer::new(prod, 4096, 1, 48, 96, 48);
        let config = PlayerConfig {
            commit: 48,
            delay: 480,
        };
        let m = Metrics::default();
        tx.send(Some(Box::new(Short))).unwrap();
        read_ports(&mut ports, &mut player, 100_000, &config, &m);
        assert_eq!(ports[0].delay, 1000 - 48 - 3 - READ_MARGIN);
        assert_eq!(m.read_delay_frames.load(Relaxed), 901);
    }

    #[test]
    fn a_connected_source_is_read_a_delay_behind_the_head() {
        let (mut ports, tx) = setup(2, 48);
        let (prod, mut cons) = fifo(4096, 2);
        let mut player = BlockPlayer::new(prod, 4096, 2, 48, 96, 48);
        let config = PlayerConfig {
            commit: 48,
            delay: 144,
        };
        let m = Metrics::default();
        tx.send(Some(Box::new(Ramp))).unwrap();
        read_ports(&mut ports, &mut player, 10_000, &config, &m);
        assert_eq!(player.push(true, &m), Pushed::Frames(48));
        let v = pop_frames(&mut cons, 48, 2);
        // first frame is sample 10_000 - 144 - 48
        assert_eq!(v[0], 9808.0);
        assert_eq!(v[1], 9808.0 + 1e6);
        assert_eq!(v[2 * 47], 9855.0);
        assert_eq!(m.sources_connected.load(Relaxed), 1);
    }

    #[test]
    fn no_flow_or_a_missed_block_is_silence() {
        let (mut ports, tx) = setup(2, 48);
        let (prod, mut cons) = fifo(4096, 2);
        let mut player = BlockPlayer::new(prod, 4096, 2, 48, 96, 48);
        let config = PlayerConfig {
            commit: 48,
            delay: 144,
        };
        let m = Metrics::default();
        read_ports(&mut ports, &mut player, 10_000, &config, &m);
        player.push(true, &m);
        assert!(pop_frames(&mut cons, 48, 2).iter().all(|&v| v == 0.0));
        tx.send(Some(Box::new(Fails(SourceError::Missed)))).unwrap();
        read_ports(&mut ports, &mut player, 10_048, &config, &m);
        player.push(true, &m);
        assert!(pop_frames(&mut cons, 48, 2).iter().all(|&v| v == 0.0));
        assert_eq!(m.source_misses.load(Relaxed), 1);
        assert!(ports[0].connected(), "a miss keeps the source");
        tx.send(Some(Box::new(Fails(SourceError::Gone)))).unwrap();
        read_ports(&mut ports, &mut player, 10_096, &config, &m);
        assert!(!ports[0].connected(), "a vanished flow drops the source");
        tx.send(None).unwrap();
        read_ports(&mut ports, &mut player, 10_144, &config, &m);
        assert_eq!(m.sources_connected.load(Relaxed), 0);
    }

    #[test]
    fn a_gone_or_silent_source_asks_for_a_new_connection() {
        let reconnect: Arc<AtomicBool> = Arc::default();
        let (tx, rx) = channel();
        let mut ports = vec![PlayPort::new(0..2, rx, 48, channel().0, reconnect.clone())];
        let (prod, _cons) = fifo(4096, 2);
        let mut player = BlockPlayer::new(prod, 4096, 2, 48, 96, 48);
        let config = PlayerConfig {
            commit: 48,
            delay: 144,
        };
        let m = Metrics::default();
        tx.send(Some(Box::new(Fails(SourceError::Gone)))).unwrap();
        read_ports(&mut ports, &mut player, 10_000, &config, &m);
        assert!(reconnect.swap(false, Relaxed), "Gone asks at once");
        assert!(!ports[0].connected());
        tx.send(Some(Box::new(Fails(SourceError::Missed)))).unwrap();
        for i in 0..RECONNECT_AFTER_BLOCKS - 1 {
            read_ports(
                &mut ports,
                &mut player,
                10_000 + 48 * u64::from(i),
                &config,
                &m,
            );
        }
        assert!(!reconnect.load(Relaxed) && ports[0].connected());
        read_ports(&mut ports, &mut player, 90_000, &config, &m);
        assert!(reconnect.load(Relaxed), "a second of silence asks too");
        assert!(!ports[0].connected());
    }

    #[test]
    fn a_source_with_big_blocks_is_read_further_behind() {
        struct Big;
        impl Source for Big {
            fn read(
                &mut self,
                end: u64,
                count: usize,
                planes: &mut [Vec<f32>],
            ) -> Result<(), SourceError> {
                for plane in planes.iter_mut() {
                    plane[0] = (end - count as u64) as f32;
                }
                Ok(())
            }
            fn required_delay(&self) -> usize {
                2000
            }
        }
        let (mut ports, tx) = setup(1, 48);
        let (prod, _cons) = fifo(4096, 1);
        let mut player = BlockPlayer::new(prod, 4096, 1, 48, 96, 48);
        let config = PlayerConfig {
            commit: 48,
            delay: 480,
        };
        let m = Metrics::default();
        tx.send(Some(Box::new(Big))).unwrap();
        read_ports(&mut ports, &mut player, 10_000, &config, &m);
        // plane[0] is the sample before the block
        assert_eq!(player.input[0][0], (10_000 - 2000 - 48 - 1) as f32);
    }

    #[test]
    fn two_ports_play_on_their_own_channels() {
        let (tx1, rx1) = channel();
        let (tx2, rx2) = channel();
        let mut ports = vec![
            PlayPort::new(0..1, rx1, 48, channel().0, Arc::default()),
            PlayPort::new(1..3, rx2, 48, channel().0, Arc::default()),
        ];
        let (prod, mut cons) = fifo(4096, 3);
        let mut player = BlockPlayer::new(prod, 4096, 3, 48, 96, 48);
        let config = PlayerConfig {
            commit: 48,
            delay: 48,
        };
        let m = Metrics::default();
        tx1.send(None).unwrap();
        tx2.send(Some(Box::new(Ramp))).unwrap();
        read_ports(&mut ports, &mut player, 5000, &config, &m);
        player.push(true, &m);
        let v = pop_frames(&mut cons, 48, 3);
        assert_eq!(v[0], 0.0, "port 1 has no flow");
        assert_eq!(v[1], 4904.0);
        assert_eq!(v[2], 4904.0 + 1e6);
    }

    /// The card takes one period per `period` frames of its own time; the platform
    /// pushes one block per millisecond. At `ppm` the card runs fast (> 0) or slow.
    fn run_sim(ppm: f64, period: usize, blocks: usize) -> (Metrics, usize, f64, f32) {
        let channels = 2;
        let commit = 48;
        let target = commit + period;
        let capacity = 16384;
        let (prod, mut cons) = fifo(capacity, channels);
        let mut player = BlockPlayer::new(prod, capacity, channels, commit, target, period);
        let (mut ports, tx) = setup(channels, commit);
        // a source of a 1 kHz sine, continuous in the index
        struct Sine;
        impl Source for Sine {
            fn read(
                &mut self,
                end: u64,
                count: usize,
                planes: &mut [Vec<f32>],
            ) -> Result<(), SourceError> {
                for plane in planes.iter_mut() {
                    for (i, v) in plane.iter_mut().take(count).enumerate() {
                        let n = end - count as u64 + i as u64;
                        *v = ((n % 48) as f64 / 48.0 * std::f64::consts::TAU).sin() as f32 * 0.5;
                    }
                }
                Ok(())
            }
        }
        tx.send(Some(Box::new(Sine))).unwrap();
        let config = PlayerConfig { commit, delay: 144 };
        let m = Metrics::default();
        let rate = 1.0 + ppm * 1e-6;
        let mut owed = 0.0;
        let mut primed = false;
        let mut head = 100_000u64;
        let mut last: Option<f32> = None;
        let mut worst = 0.0f32;
        let mut after_start_underruns = 0;
        for i in 0..blocks {
            read_ports(&mut ports, &mut player, head, &config, &m);
            player.push(true, &m);
            head += commit as u64;
            owed += commit as f64 * rate;
            while owed >= period as f64 {
                owed -= period as f64;
                let have = cons.slots() / channels;
                if !primed && have >= target {
                    primed = true;
                }
                if primed && have >= period {
                    let v = pop_frames(&mut cons, period, channels);
                    for f in 0..period {
                        let x = v[f * channels];
                        if let Some(l) = last {
                            worst = worst.max((x - l).abs());
                        }
                        last = Some(x);
                    }
                } else if primed {
                    primed = false;
                    last = None;
                    if i > 2000 {
                        after_start_underruns += 1;
                    }
                }
            }
        }
        let fill = player.fill_frames();
        (m, after_start_underruns, fill as f64, worst)
    }

    #[test]
    fn a_drifting_card_is_followed_without_underruns() {
        for ppm in [-100.0, 0.0, 100.0] {
            let (m, underruns, fill, worst) = run_sim(ppm, 48, 60_000);
            assert_eq!(underruns, 0, "{ppm} ppm");
            assert_eq!(m.overruns.load(Relaxed), 0, "{ppm} ppm");
            assert_eq!(m.resyncs.load(Relaxed), 0, "{ppm} ppm");
            assert!((fill - 96.0).abs() <= 96.0, "{ppm} ppm: fill {fill}");
            assert!(worst < 0.1, "{ppm} ppm: step {worst}");
        }
    }

    #[test]
    fn a_large_period_needs_no_resyncs() {
        for period in [480, 1024] {
            let (m, underruns, _, _) = run_sim(50.0, period, 30_000);
            assert_eq!(underruns, 0, "period {period}");
            assert_eq!(m.resyncs.load(Relaxed), 0, "period {period}");
        }
    }

    #[test]
    fn a_missing_card_drops_blocks_instead_of_filling_the_fifo() {
        let (mut ports, _tx) = setup(2, 48);
        let (prod, cons) = fifo(1024, 2);
        let mut player = BlockPlayer::new(prod, 1024, 2, 48, 96, 48);
        let config = PlayerConfig {
            commit: 48,
            delay: 48,
        };
        let m = Metrics::default();
        for i in 0..100u64 {
            read_ports(&mut ports, &mut player, 5000 + i * 48, &config, &m);
            assert_eq!(player.push(false, &m), Pushed::NoCard);
        }
        assert_eq!(cons.slots(), 0);
    }

    #[test]
    fn a_card_that_stops_taking_makes_the_player_drop_blocks() {
        let (mut ports, _tx) = setup(2, 48);
        let (prod, _cons) = fifo(2048, 2);
        let mut player = BlockPlayer::new(prod, 2048, 2, 48, 96, 48);
        let config = PlayerConfig {
            commit: 48,
            delay: 48,
        };
        let m = Metrics::default();
        let mut dropped = 0;
        for i in 0..200u64 {
            read_ports(&mut ports, &mut player, 5000 + i * 48, &config, &m);
            if player.push(true, &m) == Pushed::Dropped {
                dropped += 1;
            }
        }
        assert!(dropped > 100, "dropped {dropped}");
        assert!(player.fill_frames() < 2048);
    }
}
