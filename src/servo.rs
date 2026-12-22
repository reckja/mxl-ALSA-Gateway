//! Drift control between a sound card clock and the platform clock.
//!
//! A sound card runs on its own quartz. The platform runs on PTP/TAI time. The
//! gateway keeps an elastic buffer between the two and measures its fill level at
//! every commit block. This servo turns the fill level into a correction of at
//! most one sample per block: it tells the block stretcher (`resample`) to
//! consume or to produce one sample more or less than nominal.
//!
//! The servo is a proportional-integral controller on a low-pass filtered fill
//! error. The integral term converges on the drift of the card in parts per
//! million, which the gateway reports as a metric. A fractional accumulator
//! turns the small, continuous demand (for example 0.005 samples per block at
//! 100 ppm) into rare whole-sample corrections.
//!
//! Sign convention: the error is `fill - target`. A positive result means "drain
//! faster than nominal":
//! - capture (card to MXL): consume `block + adjustment` samples from the buffer;
//! - playback (MXL to card): produce `block - adjustment` samples into the buffer.

use crate::timing::SAMPLE_RATE;

/// Seconds over which the fill error is averaged.
pub const FILTER_S: f64 = 0.5;
/// Approximate settling time of the control loop in seconds.
/// Distance from the target, in blocks, beyond which a resync is due.
pub const RESYNC_BLOCKS: f64 = 4.0;
pub const SETTLE_S: f64 = 10.0;

/// A drift servo for one audio stream.
#[derive(Debug, Clone)]
pub struct DriftServo {
    target: f64,
    block: f64,
    alpha: f64,
    kp: f64,
    ki: f64,
    filtered: f64,
    integral: f64,
    integral_limit: f64,
    acc: f64,
    /// Extra distance (frames) allowed before a resync: the card's period makes the
    /// fill a sawtooth of that size.
    slack: f64,
}

impl DriftServo {
    /// A servo for blocks of `block` samples that keeps the buffer at
    /// `target_fill` samples.
    pub fn new(target_fill: usize, block: usize) -> Self {
        Self::with_times(target_fill, block, FILTER_S, SETTLE_S)
    }

    /// Like `new`, with the filter time constant and the settling time in seconds.
    pub fn with_times(target_fill: usize, block: usize, filter_s: f64, settle_s: f64) -> Self {
        let blocks_per_s = SAMPLE_RATE as f64 / block.max(1) as f64;
        let alpha = 1.0 - (-1.0 / (filter_s * blocks_per_s)).exp();
        // critically damped loop, natural frequency in radians per block
        let wn = 5.0 / (settle_s * blocks_per_s);
        let kp = 2.0 * wn;
        let ki = wn * wn;
        Self {
            target: target_fill as f64,
            block: block.max(1) as f64,
            alpha,
            kp,
            ki,
            filtered: 0.0,
            integral: 0.0,
            // the integral term alone may demand at most one sample per block
            integral_limit: 1.0 / ki,
            acc: 0.0,
            slack: 0.0,
        }
    }

    /// Feed the current buffer fill in samples. Returns -1, 0 or +1.
    pub fn update(&mut self, fill: usize) -> i32 {
        let error = fill as f64 - self.target;
        self.filtered += self.alpha * (error - self.filtered);
        // Anti-windup: do not integrate further while the output is saturated
        // and the error pushes the same way.
        let raw = self.kp * self.filtered + self.ki * self.integral;
        if raw.abs() < 1.0 || raw * self.filtered < 0.0 {
            self.integral =
                (self.integral + self.filtered).clamp(-self.integral_limit, self.integral_limit);
        }
        let demand = (self.kp * self.filtered + self.ki * self.integral).clamp(-1.0, 1.0);
        self.acc += demand;
        let adjustment = if self.acc >= 1.0 {
            1
        } else if self.acc <= -1.0 {
            -1
        } else {
            0
        };
        self.acc -= f64::from(adjustment);
        adjustment
    }

    /// Allow `frames` more distance before `needs_resync` (the card's period).
    pub fn set_slack(&mut self, frames: usize) {
        self.slack = frames as f64;
    }

    /// The fill is so far from the target that slipping samples would take too
    /// long: the caller should drop or pad the buffer and call `reset`.
    pub fn needs_resync(&self, fill: usize) -> bool {
        (fill as f64 - self.target).abs() > RESYNC_BLOCKS * self.block + self.slack
    }

    /// The drift the integral term has learned, in parts per million. Positive:
    /// the buffer fills up, so the card runs faster than the platform clock (for
    /// capture; for playback the sign is the opposite).
    pub fn drift_ppm(&self) -> f64 {
        self.ki * self.integral / self.block * 1e6
    }

    /// Start again with an empty memory (after a resync or a device restart).
    pub fn reset(&mut self) {
        self.filtered = 0.0;
        self.integral = 0.0;
        self.acc = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny deterministic generator, so tests need no extra crate.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    struct Outcome {
        min_fill: i64,
        max_fill: i64,
        mean_last: f64,
        slips_last: u32,
        /// mean of the learned drift over the last 20 s
        ppm: f64,
    }

    /// Capture model: the card delivers periods of `period` samples at a clock that
    /// is `drift_ppm` fast; every tick of the platform clock the gateway consumes
    /// `block + adjustment` samples.
    fn simulate(drift_ppm: f64, jitter: f64, block: usize, period: usize, seconds: f64) -> Outcome {
        let target = block + period;
        let mut servo = DriftServo::new(target, block);
        let mut rng = Lcg(12345);
        let ticks = (seconds * SAMPLE_RATE as f64 / block as f64) as usize;
        let last_ticks = (20.0 * SAMPLE_RATE as f64 / block as f64) as usize;
        // The fill is measured right after a block was delivered and before it is
        // consumed, so the card starts one block behind the target.
        let mut device = (target - block) as f64;
        let mut consumed: i64 = 0;
        let (mut min_fill, mut max_fill) = (i64::MAX, i64::MIN);
        let (mut sum_last, mut slips_last, mut ppm_sum) = (0.0, 0u32, 0.0);
        for t in 0..ticks {
            device += block as f64 * (1.0 + drift_ppm * 1e-6);
            let seen = device + (rng.next() - 0.5) * jitter;
            let delivered = (seen / period as f64).floor() as i64 * period as i64;
            let fill = delivered - consumed;
            if t > (2.0 * SAMPLE_RATE as f64 / block as f64) as usize {
                min_fill = min_fill.min(fill);
                max_fill = max_fill.max(fill);
            }
            let adj = servo.update(fill.max(0) as usize);
            consumed += block as i64 + i64::from(adj);
            if t >= ticks - last_ticks {
                sum_last += fill as f64;
                ppm_sum += servo.drift_ppm();
                slips_last += u32::from(adj != 0);
            }
        }
        Outcome {
            min_fill,
            max_fill,
            mean_last: sum_last / last_ticks as f64,
            slips_last,
            ppm: ppm_sum / last_ticks as f64,
        }
    }

    #[test]
    fn no_drift_means_almost_no_corrections() {
        let o = simulate(0.0, 0.0, 48, 48, 60.0);
        assert!(o.slips_last <= 2, "{} slips in 20 s", o.slips_last);
        assert!(o.ppm.abs() < 2.0, "{} ppm", o.ppm);
    }

    #[test]
    fn a_fast_card_is_followed_without_over_or_underrun() {
        let o = simulate(100.0, 48.0, 48, 48, 90.0);
        assert!(o.min_fill >= 0, "underrun: {}", o.min_fill);
        assert!(o.max_fill <= 6 * 48, "overrun: {}", o.max_fill);
        assert!((o.mean_last - 96.0).abs() < 48.0, "mean {}", o.mean_last);
        // 100 ppm of 48 kHz is 4.8 samples per second, 96 in 20 s
        assert!((60..=140).contains(&o.slips_last), "{} slips", o.slips_last);
        assert!((o.ppm - 100.0).abs() < 25.0, "{} ppm", o.ppm);
    }

    #[test]
    fn a_slow_card_is_followed_too() {
        let o = simulate(-80.0, 48.0, 48, 48, 90.0);
        assert!(o.min_fill >= 0, "underrun: {}", o.min_fill);
        assert!(o.max_fill <= 6 * 48, "overrun: {}", o.max_fill);
        assert!((o.ppm + 80.0).abs() < 25.0, "{} ppm", o.ppm);
    }

    #[test]
    fn larger_blocks_and_periods_work() {
        let o = simulate(40.0, 128.0, 240, 128, 90.0);
        assert!(o.min_fill >= 0, "underrun: {}", o.min_fill);
        assert!(o.max_fill <= 2000, "overrun: {}", o.max_fill);
        assert!((o.ppm - 40.0).abs() < 20.0, "{} ppm", o.ppm);
    }

    #[test]
    fn a_large_error_does_not_wind_up_into_an_underrun() {
        let mut servo = DriftServo::new(96, 48);
        let mut fill = 960i64; // 20 ms too full
        let mut min = fill;
        for _ in 0..(60 * 1000) {
            if servo.needs_resync(fill.max(0) as usize) {
                break; // a real caller drops samples here
            }
            let adj = servo.update(fill.max(0) as usize);
            fill -= i64::from(adj);
            min = min.min(fill);
        }
        // either it resynced at once or it never undershoots by more than a block
        assert!(min >= 96 - 48, "min fill {min}");
    }

    #[test]
    fn resync_is_asked_for_only_far_from_the_target() {
        let servo = DriftServo::new(96, 48);
        assert!(!servo.needs_resync(96 + 4 * 48));
        assert!(servo.needs_resync(96 + 4 * 48 + 1));
        assert!(servo.needs_resync(0) == (96.0 > 4.0 * 48.0));
    }

    #[test]
    fn a_wrong_start_level_is_pulled_back() {
        let mut servo = DriftServo::new(100, 48);
        // the buffer starts 40 samples too full and the card runs true
        let mut fill = 140i64;
        for _ in 0..(40 * 1000) {
            let adj = servo.update(fill.max(0) as usize);
            fill -= i64::from(adj);
        }
        assert!((fill - 100).abs() <= 3, "fill {fill}");
    }

    #[test]
    fn reset_forgets_the_drift() {
        let mut servo = DriftServo::new(96, 48);
        for _ in 0..2000 {
            servo.update(200);
        }
        assert!(servo.drift_ppm() != 0.0);
        servo.reset();
        assert_eq!(servo.drift_ppm(), 0.0);
    }
}
