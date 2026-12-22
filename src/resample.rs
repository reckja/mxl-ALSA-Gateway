//! Block stretching for drift correction.
//!
//! The gateway never changes the commit grid of an MXL flow. When the sound
//! card runs a little faster or slower than the platform clock, the elastic
//! buffer between the two takes `in_len` source samples for a block of
//! `out_len` samples, where `in_len` differs from `out_len` by one. This
//! function maps one onto the other by linear interpolation.
//!
//! With `in_len == out_len` the block is copied bit for bit.

/// Why a block could not be stretched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StretchError {
    /// `src` is shorter than `in_len + 1` or a length is zero.
    BadLength,
}

/// Stretch `src[..in_len]` to `dst.len()` samples.
///
/// `src` must hold `in_len + 1` samples: the interpolation of the last output
/// sample may look one sample ahead. That sample is not consumed; it is the
/// first sample of the next block, so the signal stays continuous across blocks.
pub fn stretch(src: &[f32], in_len: usize, dst: &mut [f32]) -> Result<(), StretchError> {
    let out_len = dst.len();
    if in_len == 0 || out_len == 0 || src.len() < in_len + 1 {
        return Err(StretchError::BadLength);
    }
    if in_len == out_len {
        dst.copy_from_slice(&src[..out_len]);
        return Ok(());
    }
    for (i, out) in dst.iter_mut().enumerate() {
        // position i * in_len / out_len in source samples, kept as an exact fraction
        let num = i * in_len;
        let j = num / out_len;
        let rem = num % out_len;
        *out = if rem == 0 {
            src[j]
        } else {
            let frac = rem as f32 / out_len as f32;
            src[j] + (src[j + 1] - src[j]) * frac
        };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_lengths_copy_exactly() {
        let src: Vec<f32> = (0..49).map(|i| (i as f32 * 0.37).sin()).collect();
        let mut dst = [0.0f32; 48];
        stretch(&src, 48, &mut dst).unwrap();
        assert_eq!(&dst[..], &src[..48]);
    }

    #[test]
    fn a_ramp_stays_a_ramp_when_stretched() {
        // 49 source samples of a ramp 0,1,2,...: 49 -> 48 output samples (consume more)
        let src: Vec<f32> = (0..50).map(|i| i as f32).collect();
        let mut dst = [0.0f32; 48];
        stretch(&src, 49, &mut dst).unwrap();
        for (i, v) in dst.iter().enumerate() {
            let expect = i as f32 * 49.0 / 48.0;
            assert!((v - expect).abs() < 1e-4, "{i}: {v} vs {expect}");
        }
        // and the other way: 47 source samples to 48 output samples
        let mut dst = [0.0f32; 48];
        stretch(&src, 47, &mut dst).unwrap();
        for (i, v) in dst.iter().enumerate() {
            let expect = i as f32 * 47.0 / 48.0;
            assert!((v - expect).abs() < 1e-4, "{i}: {v} vs {expect}");
        }
    }

    #[test]
    fn blocks_join_without_a_step() {
        // A ramp cut into blocks of 48 outputs that consume 49, 48, 47 samples:
        // the output ramp must keep a slope of about 1 per sample at every join.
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

    #[test]
    fn short_or_empty_input_is_refused() {
        let mut dst = [0.0f32; 4];
        assert_eq!(
            stretch(&[0.0; 4], 4, &mut dst),
            Err(StretchError::BadLength)
        );
        assert_eq!(
            stretch(&[0.0; 5], 0, &mut dst),
            Err(StretchError::BadLength)
        );
        assert_eq!(stretch(&[0.0; 5], 4, &mut []), Err(StretchError::BadLength));
    }
}
