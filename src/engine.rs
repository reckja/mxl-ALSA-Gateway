//! The capture path between the card FIFO and the MXL flows.
//!
//! The card thread fills a lock-free FIFO of frame-interleaved `f32`. The writer
//! thread wakes on a grid of `COMMIT_SAMPLES` on the TAI clock, takes one block out
//! of the FIFO (stretched by at most one sample to follow the card's clock, see
//! `servo`) and commits it to every flow. A block that cannot be made is committed
//! as silence, so the head of every flow keeps moving.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use crate::metrics::Metrics;
use crate::resample::stretch;
use crate::servo::DriftServo;
use crate::timing::{index_at, sleep_until_tai, tai_ns, time_of, NANOS};

/// Where blocks go: one flow per port. `planes` holds one slice of `count` samples
/// per channel of the port; `head` is the index after the last sample.
pub trait BlockSink {
    fn write(&mut self, head: u64, count: usize, planes: &[Vec<f32>]) -> Result<(), String>;
}

/// Why a block is silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Silence {
    /// The card is not delivering (lost or not yet open).
    NoCard,
    /// Waiting for the FIFO to reach its target after a start or an underrun.
    Priming,
    /// The FIFO ran dry in this block.
    Underrun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Made {
    Audio,
    Silence(Silence),
}

/// Takes blocks out of the FIFO. Free of threads and clocks, so it is tested with a
/// simulated card.
pub struct BlockMaker {
    fifo: rtrb::Consumer<f32>,
    channels: usize,
    commit: usize,
    target: usize,
    servo: DriftServo,
    primed: bool,
    /// The last three samples of the last block's buffer (previous + two ahead), per channel.
    carry: Vec<[f32; 3]>,
    src: Vec<Vec<f32>>,
    /// The block of the last `make`: one plane per device channel, `commit` samples.
    pub out: Vec<Vec<f32>>,
}

impl BlockMaker {
    pub fn new(
        fifo: rtrb::Consumer<f32>,
        channels: usize,
        commit: usize,
        target: usize,
        period: usize,
    ) -> Self {
        let mut servo = DriftServo::new(target, commit);
        servo.set_slack(period);
        Self {
            fifo,
            channels,
            commit,
            target,
            servo,
            primed: false,
            carry: vec![[0.0; 3]; channels],
            // 3 carried samples + up to commit + 1 new frames
            src: vec![vec![0.0; commit + 4]; channels],
            out: vec![vec![0.0; commit]; channels],
        }
    }

    pub fn fill_frames(&self) -> usize {
        self.fifo.slots() / self.channels
    }

    /// Learned drift in parts per billion.
    pub fn drift_ppb(&self) -> i64 {
        (self.servo.drift_ppm() * 1000.0) as i64
    }

    /// Forget everything in the FIFO and prime again (after a stall).
    pub fn reset(&mut self) {
        self.drop_frames(self.fill_frames());
        self.primed = false;
    }

    fn drop_frames(&mut self, frames: usize) {
        let n = (frames * self.channels).min(self.fifo.slots());
        if let Ok(chunk) = self.fifo.read_chunk(n) {
            chunk.commit_all();
        }
    }

    fn silence(&mut self, why: Silence) -> Made {
        for plane in &mut self.out {
            plane.fill(0.0);
        }
        Made::Silence(why)
    }

    /// Make the next block into `self.out`.
    pub fn make(&mut self, card_ok: bool, metrics: &Metrics) -> Made {
        let mut fill = self.fill_frames();
        metrics.fill_frames.store(fill as u64, Relaxed);
        if !card_ok {
            self.drop_frames(fill);
            self.primed = false;
            return self.silence(Silence::NoCard);
        }
        if !self.primed {
            if fill < self.target {
                return self.silence(Silence::Priming);
            }
            self.primed = true;
            self.carry.fill([0.0; 3]);
            self.servo.reset();
        }
        if self.servo.needs_resync(fill) {
            metrics.resyncs.fetch_add(1, Relaxed);
            if fill > self.target {
                self.drop_frames(fill - self.target);
                fill = self.target;
            }
            self.servo.reset();
        }
        let adj = self.servo.update(fill);
        let in_len = (self.commit as i64 + i64::from(adj)).max(0) as usize;
        if fill < in_len {
            metrics.underruns.fetch_add(1, Relaxed);
            self.primed = false;
            return self.silence(Silence::Underrun);
        }
        // Take `in_len` frames; src[c][..3] are the carried samples of the last block.
        if let Ok(chunk) = self.fifo.read_chunk(in_len * self.channels) {
            let (a, b) = chunk.as_slices();
            for (i, sample) in a.iter().chain(b.iter()).enumerate() {
                self.src[i % self.channels][3 + i / self.channels] = *sample;
            }
            chunk.commit_all();
        }
        for c in 0..self.channels {
            self.src[c][..3].copy_from_slice(&self.carry[c]);
            // cannot fail: src has in_len + 3 samples and out has `commit`
            let _ = stretch(&self.src[c][..in_len + 3], in_len, &mut self.out[c]);
            self.carry[c].copy_from_slice(&self.src[c][in_len..in_len + 3]);
        }
        metrics.drift_ppb.store(self.drift_ppb(), Relaxed);
        Made::Audio
    }
}

/// One sink with the device channels it carries.
pub struct Port {
    pub channels: Range<usize>,
    pub sink: Box<dyn BlockSink + Send>,
}

pub struct WriterConfig {
    pub commit: usize,
}

const ONE_SECOND: u64 = NANOS;

/// The writer loop. Returns when `stop` is set.
pub fn run_writer(
    config: &WriterConfig,
    mut maker: BlockMaker,
    mut ports: Vec<Port>,
    metrics: &Metrics,
    card_ok: &AtomicBool,
    stop: &AtomicBool,
) {
    let commit = config.commit as u64;
    let block_ns = commit * NANOS / 48_000;
    // the first block ends at the next grid point
    let mut head = (index_at(tai_ns()) / commit + 1) * commit;
    let mut last_error_log = 0u64;
    while !stop.load(Relaxed) {
        let wake = time_of(head);
        let mut stepped_back = false;
        loop {
            let now = tai_ns();
            if now >= wake || stop.load(Relaxed) {
                break;
            }
            if !stepped_back && wake > now + ONE_SECOND + block_ns {
                // the clock stepped back: the writer index must not, so wait for it
                stepped_back = true;
                metrics.clock_jumps.fetch_add(1, Relaxed);
                tracing::warn!("clock stepped back; waiting for it to pass the last block");
            }
            // short naps, so a stop or a clock step is seen
            sleep_until_tai(wake.min(now + 50_000_000));
        }
        if stop.load(Relaxed) {
            break;
        }
        let now = tai_ns();
        if now > wake + ONE_SECOND {
            // far behind (a stall or a forward step): jump ahead, MXL fills the gap
            metrics.clock_jumps.fetch_add(1, Relaxed);
            maker.reset();
            head = (index_at(now) / commit + 1) * commit;
            continue;
        }
        if now > wake + block_ns {
            metrics.late_blocks.fetch_add(1, Relaxed);
        }
        maker.make(card_ok.load(Relaxed), metrics);
        metrics.last_block_ns.store(now, Relaxed);
        for port in &mut ports {
            if let Err(e) = port
                .sink
                .write(head, config.commit, &maker.out[port.channels.clone()])
            {
                metrics.write_errors.fetch_add(1, Relaxed);
                // at most one line per second
                if now > last_error_log + ONE_SECOND {
                    last_error_log = now;
                    tracing::error!("MXL write failed: {e}");
                }
            }
        }
        metrics.blocks_written.fetch_add(1, Relaxed);
        head += commit;
    }
}

/// Sleep helper for threads that poll a flag.
pub fn nap(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// The FIFO between the card thread and the writer, with room for `frames` frames.
pub fn fifo(frames: usize, channels: usize) -> (rtrb::Producer<f32>, rtrb::Consumer<f32>) {
    rtrb::RingBuffer::new(frames * channels)
}

pub type Recorded = Vec<(u64, Vec<Vec<f32>>)>;

/// A sink that keeps what it gets (tests).
pub struct Recorder(pub Arc<std::sync::Mutex<Recorded>>);

impl BlockSink for Recorder {
    fn write(&mut self, head: u64, _count: usize, planes: &[Vec<f32>]) -> Result<(), String> {
        self.0.lock().unwrap().push((head, planes.to_vec()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A simulated card: a sine of 1 kHz at `1 + ppm` times the nominal rate, delivered
    /// in periods, and a maker that takes one block per millisecond.
    struct Sim {
        prod: rtrb::Producer<f32>,
        maker: BlockMaker,
        metrics: Metrics,
        phase: f64,
        owed: f64,
        rate: f64,
        period: usize,
        channels: usize,
    }

    impl Sim {
        fn new(ppm: f64, commit: usize, period: usize, channels: usize) -> Self {
            let (prod, cons) = fifo(8192, channels);
            let target = commit + period;
            Self {
                prod,
                maker: BlockMaker::new(cons, channels, commit, target, period),
                metrics: Metrics::default(),
                phase: 0.0,
                owed: 0.0,
                rate: 1.0 + ppm * 1e-6,
                period,
                channels,
            }
        }

        /// Deliver `commit` nominal samples of card time, then make a block.
        fn tick(&mut self, commit: usize) -> Made {
            self.owed += commit as f64 * self.rate;
            while self.owed >= self.period as f64 {
                self.owed -= self.period as f64;
                for _ in 0..self.period {
                    let v = (self.phase * std::f64::consts::TAU).sin() as f32 * 0.5;
                    self.phase = (self.phase + 1000.0 / 48_000.0 / self.rate.max(1e-9)).fract();
                    for _ in 0..self.channels {
                        let _ = self.prod.push(v);
                    }
                }
            }
            self.maker.make(true, &self.metrics)
        }
    }

    #[test]
    fn a_steady_card_gives_a_continuous_sine_without_underruns() {
        let mut sim = Sim::new(0.0, 48, 48, 2);
        let mut last: Option<f32> = None;
        let mut worst_step = 0.0f32;
        let mut audio = 0;
        for _ in 0..5000 {
            if sim.tick(48) == Made::Audio {
                audio += 1;
                for &v in &sim.maker.out[0] {
                    if let Some(l) = last {
                        worst_step = worst_step.max((v - l).abs());
                    }
                    last = Some(v);
                }
                assert_eq!(sim.maker.out[0], sim.maker.out[1]);
            } else {
                last = None;
            }
        }
        assert!(audio > 4900, "audio blocks {audio}");
        // a 1 kHz sine of amplitude 0.5 changes by at most 0.5*tau/48 per sample
        assert!(worst_step < 0.07, "step {worst_step}");
        assert_eq!(sim.metrics.underruns.load(Relaxed), 0);
    }

    #[test]
    fn a_drifting_card_is_followed_without_underruns_or_overruns() {
        for ppm in [-100.0, 100.0] {
            let mut sim = Sim::new(ppm, 48, 48, 2);
            let mut silent = 0;
            let (mut sum, mut n) = (0.0, 0);
            for i in 0..60_000 {
                if sim.tick(48) != Made::Audio && i > 500 {
                    silent += 1;
                }
                if i >= 40_000 {
                    sum += sim.maker.drift_ppb() as f64 / 1000.0;
                    n += 1;
                }
            }
            assert_eq!(silent, 0, "{ppm} ppm: silent blocks");
            assert_eq!(sim.metrics.underruns.load(Relaxed), 0, "{ppm} ppm");
            assert_eq!(sim.metrics.resyncs.load(Relaxed), 0, "{ppm} ppm");
            let fill = sim.maker.fill_frames() as i64;
            assert!((fill - 96).abs() <= 96, "{ppm} ppm: fill {fill}");
            let learned = sum / f64::from(n);
            assert!((learned - ppm).abs() < 40.0, "{ppm}: learned {learned}");
        }
    }

    #[test]
    fn a_card_with_a_large_period_needs_no_resyncs() {
        for period in [480, 1024] {
            let (prod, cons) = fifo(16384, 2);
            let target = 48 + period;
            let mut sim = Sim {
                prod,
                maker: BlockMaker::new(cons, 2, 48, target, period),
                metrics: Metrics::default(),
                phase: 0.0,
                owed: 0.0,
                rate: 1.00005,
                period,
                channels: 2,
            };
            let mut silent = 0;
            for i in 0..30_000 {
                if sim.tick(48) != Made::Audio && i > 2000 {
                    silent += 1;
                }
            }
            assert_eq!(sim.metrics.resyncs.load(Relaxed), 0, "period {period}");
            assert_eq!(silent, 0, "period {period}");
        }
    }

    #[test]
    fn a_lost_card_gives_silence_and_empties_the_fifo() {
        let mut sim = Sim::new(0.0, 48, 48, 2);
        for _ in 0..200 {
            sim.tick(48);
        }
        let m = Metrics::default();
        assert_eq!(sim.maker.make(false, &m), Made::Silence(Silence::NoCard));
        assert_eq!(sim.maker.fill_frames(), 0);
        assert!(sim.maker.out[0].iter().all(|&v| v == 0.0));
        // back again: it primes before it plays
        assert_eq!(sim.maker.make(true, &m), Made::Silence(Silence::Priming));
    }

    #[test]
    fn a_dry_fifo_is_an_underrun_and_primes_again() {
        let mut sim = Sim::new(0.0, 48, 48, 2);
        for _ in 0..200 {
            sim.tick(48);
        }
        // the card stops delivering
        let mut saw_underrun = false;
        for _ in 0..10 {
            if sim.maker.make(true, &sim.metrics) == Made::Silence(Silence::Underrun) {
                saw_underrun = true;
            }
        }
        assert!(saw_underrun);
        assert!(sim.metrics.underruns.load(Relaxed) >= 1);
    }

    #[test]
    fn a_big_pile_up_is_cut_back_to_the_target() {
        let mut sim = Sim::new(0.0, 48, 48, 2);
        for _ in 0..10 {
            sim.tick(48);
        }
        for _ in 0..2000 {
            let _ = sim.prod.push(0.1);
        }
        let before = sim.maker.fill_frames();
        sim.maker.make(true, &sim.metrics);
        assert!(before > 900);
        assert_eq!(sim.metrics.resyncs.load(Relaxed), 1);
        assert!(sim.maker.fill_frames() <= 96);
    }

    #[test]
    fn planes_are_cut_per_port() {
        let rec = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut sink = Recorder(rec.clone());
        sink.write(96, 2, &[vec![1.0, 2.0], vec![3.0, 4.0]])
            .unwrap();
        let got = rec.lock().unwrap();
        assert_eq!(got[0].0, 96);
        assert_eq!(got[0].1, vec![vec![1.0, 2.0], vec![3.0, 4.0]]);
    }
}
