//! Block stretching for drift correction.
//!
//! The gateway never changes the commit grid of an MXL flow. When the sound
//! card runs a little faster or slower than the platform clock, the elastic
//! buffer between the two takes `in_len` source samples for a block of
//! `out_len` samples, where `in_len` differs from `out_len` by one. This
//! function maps one onto the other by cubic (Catmull-Rom) interpolation. Over a
//! corrected block the error of a sine against the ideal one is 4.7 % at 10 kHz and
//! 19 % at 15 kHz (RMS); linear interpolation gives 15 % and 33 %. Up to about 5 kHz it
//! is below 1 %. A longer sinc filter would be better still.
//!
//! With `in_len == out_len` the block is copied bit for bit.

/// Why a block could not be stretched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StretchError {
    /// `src` is shorter than `in_len + 3` or a length is zero.
    BadLength,
}

/// Stretch a block of `in_len` samples to `dst.len()` samples.
///
/// `src` has the layout `[previous, block (in_len samples), next, next + 1]`, so
/// `in_len + 3` samples. The three neighbours are not consumed: the previous sample is
/// the last of the block before, the other two are the first of the block after, so
/// the signal stays continuous across blocks.
pub fn stretch(src: &[f32], in_len: usize, dst: &mut [f32]) -> Result<(), StretchError> {
    let out_len = dst.len();
    if in_len == 0 || out_len == 0 || src.len() < in_len + 3 {
        return Err(StretchError::BadLength);
    }
    if in_len == out_len {
        dst.copy_from_slice(&src[1..=out_len]);
        return Ok(());
    }
    for (i, out) in dst.iter_mut().enumerate() {
        // position i * in_len / out_len in the block, kept as an exact fraction
        let num = i * in_len;
        let base = num / out_len + 1;
        let rem = num % out_len;
        *out = if rem == 0 {
            src[base]
        } else {
            let t = rem as f32 / out_len as f32;
            let (p0, p1, p2, p3) = (src[base - 1], src[base], src[base + 1], src[base + 2]);
            0.5 * (2.0 * p1
                + (p2 - p0) * t
                + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t * t
                + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t * t * t)
        };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_lengths_copy_exactly() {
        let src: Vec<f32> = (0..51).map(|i| (i as f32 * 0.37).sin()).collect();
        let mut dst = [0.0f32; 48];
        stretch(&src, 48, &mut dst).unwrap();
        assert_eq!(&dst[..], &src[1..49]);
    }

    #[test]
    fn a_ramp_stays_a_ramp_when_stretched() {
        // block samples are src[1..]: value i - 1 at index i, so the block is 0, 1, 2, ...
        let src: Vec<f32> = (0..60).map(|i| i as f32 - 1.0).collect();
        for in_len in [49usize, 47] {
            let mut dst = [0.0f32; 48];
            stretch(&src, in_len, &mut dst).unwrap();
            for (i, v) in dst.iter().enumerate() {
                let expect = i as f32 * in_len as f32 / 48.0;
                assert!((v - expect).abs() < 1e-3, "{in_len} {i}: {v} vs {expect}");
            }
        }
    }

    #[test]
    fn blocks_join_without_a_step() {
        let src: Vec<f32> = (0..400).map(|i| i as f32).collect();
        let mut pos = 0usize;
        let mut last = None;
        for in_len in [49usize, 48, 47, 48, 49] {
            let mut dst = [0.0f32; 48];
            stretch(&src[pos..], in_len, &mut dst).unwrap();
            if let Some(prev) = last {
                let step = dst[0] - prev;
                assert!((0.9..=1.1).contains(&step), "step {step} at {pos}");
            }
            last = Some(dst[47]);
            pos += in_len;
        }
    }

    /// Relative error of a stretched sine against the ideal sine at the stretched positions.
    fn sine_error(freq: f64, in_len: usize) -> f64 {
        let w = std::f64::consts::TAU * freq / 48_000.0;
        // block sample k is at time k; src[0] is time -1
        let src: Vec<f32> = (0..in_len + 3)
            .map(|i| ((i as f64 - 1.0) * w).sin() as f32)
            .collect();
        let mut dst = [0.0f32; 48];
        stretch(&src, in_len, &mut dst).unwrap();
        let (mut err, mut sig) = (0.0, 0.0);
        for (i, v) in dst.iter().enumerate() {
            let ideal = (i as f64 * in_len as f64 / 48.0 * w).sin();
            err += (f64::from(*v) - ideal).powi(2);
            sig += ideal.powi(2);
        }
        (err / sig).sqrt()
    }

    #[test]
    fn high_tones_keep_their_level() {
        // measured: linear interpolation gives 15 % at 10 kHz and 33 % at 15 kHz
        for in_len in [47usize, 49] {
            let e10 = sine_error(10_000.0, in_len);
            let e15 = sine_error(15_000.0, in_len);
            assert!(e10 < 0.05, "10 kHz, {in_len}: {e10}");
            assert!(e15 < 0.2, "15 kHz, {in_len}: {e15}");
            assert!(sine_error(1_000.0, in_len) < 0.002);
        }
    }

    #[test]
    fn short_or_empty_input_is_refused() {
        let mut dst = [0.0f32; 4];
        assert_eq!(
            stretch(&[0.0; 6], 4, &mut dst),
            Err(StretchError::BadLength)
        );
        assert_eq!(
            stretch(&[0.0; 7], 0, &mut dst),
            Err(StretchError::BadLength)
        );
        assert_eq!(stretch(&[0.0; 7], 4, &mut []), Err(StretchError::BadLength));
    }
}
