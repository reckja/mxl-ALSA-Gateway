//! Sample format conversion between ALSA interleaved integers and the MXL
//! audio format (planar `float32`, one buffer per channel).
//!
//! No function here allocates. The caller owns all buffers, so the functions can
//! run in the audio thread.

/// An interleaved PCM format of a sound card (little endian).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    /// 16 bit, 2 bytes per sample.
    S16Le,
    /// 24 bit packed in 3 bytes per sample.
    S24_3Le,
    /// 32 bit, 4 bytes per sample (24 bit devices often use this one).
    S32Le,
}

impl SampleFormat {
    /// Bytes of one sample of one channel.
    pub const fn bytes(self) -> usize {
        match self {
            SampleFormat::S16Le => 2,
            SampleFormat::S24_3Le => 3,
            SampleFormat::S32Le => 4,
        }
    }

    /// The setting value of the format.
    pub const fn name(self) -> &'static str {
        match self {
            SampleFormat::S16Le => "s16le",
            SampleFormat::S24_3Le => "s24_3le",
            SampleFormat::S32Le => "s32le",
        }
    }

    /// Parse the setting value (case does not matter).
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "s16le" => Some(SampleFormat::S16Le),
            "s24_3le" => Some(SampleFormat::S24_3Le),
            "s32le" => Some(SampleFormat::S32Le),
            _ => None,
        }
    }
}

/// Why a conversion was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConvertError {
    /// The byte count is not a whole number of frames.
    PartialFrame,
    /// The number of channel buffers differs from the channel count.
    ChannelCount,
    /// A channel buffer is shorter than the number of frames.
    ShortBuffer,
}

impl std::fmt::Display for ConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ConvertError::PartialFrame => "byte count is not a whole number of frames",
            ConvertError::ChannelCount => "wrong number of channel buffers",
            ConvertError::ShortBuffer => "a channel buffer is too short",
        })
    }
}

impl std::error::Error for ConvertError {}

const S16_SCALE: f32 = 32_768.0;
const S24_SCALE: f32 = 8_388_608.0;
const S32_SCALE: f64 = 2_147_483_648.0;

/// Convert interleaved integer samples to interleaved `f32` (same order, one
/// value per sample). Returns the number of samples written. `dst` must hold at
/// least `src.len() / format.bytes()` values.
pub fn decode_interleaved(
    format: SampleFormat,
    src: &[u8],
    dst: &mut [f32],
) -> Result<usize, ConvertError> {
    let sample = format.bytes();
    if !src.len().is_multiple_of(sample) {
        return Err(ConvertError::PartialFrame);
    }
    let n = src.len() / sample;
    if dst.len() < n {
        return Err(ConvertError::ShortBuffer);
    }
    let bytes = src.chunks_exact(sample);
    match format {
        SampleFormat::S16Le => {
            for (o, b) in dst.iter_mut().zip(bytes) {
                *o = f32::from(i16::from_le_bytes([b[0], b[1]])) / S16_SCALE;
            }
        }
        SampleFormat::S24_3Le => {
            for (o, b) in dst.iter_mut().zip(bytes) {
                let v = (i32::from(b[2] as i8) << 16) | (i32::from(b[1]) << 8) | i32::from(b[0]);
                *o = v as f32 / S24_SCALE;
            }
        }
        SampleFormat::S32Le => {
            for (o, b) in dst.iter_mut().zip(bytes) {
                let v = i32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                *o = (f64::from(v) / S32_SCALE) as f32;
            }
        }
    }
    Ok(n)
}

/// Split interleaved `src` into one buffer per channel and convert to `f32`.
/// Returns the number of frames. `dst` needs one slice per channel, each at
/// least as long as the number of frames.
pub fn deinterleave(
    format: SampleFormat,
    src: &[u8],
    channels: usize,
    dst: &mut [&mut [f32]],
) -> Result<usize, ConvertError> {
    if channels == 0 || dst.len() != channels {
        return Err(ConvertError::ChannelCount);
    }
    let sample = format.bytes();
    let frame = sample * channels;
    if !src.len().is_multiple_of(frame) {
        return Err(ConvertError::PartialFrame);
    }
    let frames = src.len() / frame;
    if dst.iter().any(|d| d.len() < frames) {
        return Err(ConvertError::ShortBuffer);
    }
    for (c, out) in dst.iter_mut().enumerate() {
        let column = src
            .chunks_exact(frame)
            .map(|f| &f[c * sample..(c + 1) * sample]);
        match format {
            SampleFormat::S16Le => {
                for (o, b) in out.iter_mut().zip(column) {
                    *o = f32::from(i16::from_le_bytes([b[0], b[1]])) / S16_SCALE;
                }
            }
            SampleFormat::S24_3Le => {
                for (o, b) in out.iter_mut().zip(column) {
                    let v =
                        (i32::from(b[2] as i8) << 16) | (i32::from(b[1]) << 8) | i32::from(b[0]);
                    *o = v as f32 / S24_SCALE;
                }
            }
            SampleFormat::S32Le => {
                for (o, b) in out.iter_mut().zip(column) {
                    let v = i32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                    *o = (f64::from(v) / S32_SCALE) as f32;
                }
            }
        }
    }
    Ok(frames)
}

/// Convert interleaved `f32` samples to interleaved integer samples (the reverse of
/// `decode_interleaved`). Values outside -1.0 to 1.0 are clipped, NaN becomes 0.
/// `dst` must hold `src.len() * format.bytes()` bytes.
pub fn encode_interleaved(
    format: SampleFormat,
    src: &[f32],
    dst: &mut [u8],
) -> Result<(), ConvertError> {
    let sample = format.bytes();
    if dst.len() < src.len() * sample {
        return Err(ConvertError::ShortBuffer);
    }
    let clean = |x: f32| if x.is_nan() { 0.0 } else { x.clamp(-1.0, 1.0) };
    for (b, &x) in dst.chunks_exact_mut(sample).zip(src) {
        match format {
            SampleFormat::S16Le => {
                let v = (clean(x) * S16_SCALE).round().clamp(-32_768.0, 32_767.0) as i16;
                b.copy_from_slice(&v.to_le_bytes());
            }
            SampleFormat::S24_3Le => {
                let v = (clean(x) * S24_SCALE)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                b.copy_from_slice(&v.to_le_bytes()[..3]);
            }
            SampleFormat::S32Le => {
                let v = (f64::from(clean(x)) * S32_SCALE)
                    .round()
                    .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
                b.copy_from_slice(&v.to_le_bytes());
            }
        }
    }
    Ok(())
}

/// Convert one buffer per channel to the interleaved format and write `frames`
/// frames to `dst`. Values outside -1.0 to 1.0 are clipped. `dst` must hold at
/// least `frames` frames; the function fills exactly those bytes.
pub fn interleave(
    format: SampleFormat,
    src: &[&[f32]],
    frames: usize,
    dst: &mut [u8],
) -> Result<(), ConvertError> {
    let channels = src.len();
    if channels == 0 {
        return Err(ConvertError::ChannelCount);
    }
    let sample = format.bytes();
    let frame = sample * channels;
    if src.iter().any(|s| s.len() < frames) || dst.len() < frames * frame {
        return Err(ConvertError::ShortBuffer);
    }
    let dst = &mut dst[..frames * frame];
    for (c, input) in src.iter().enumerate() {
        let column = dst
            .chunks_exact_mut(frame)
            .map(|f| &mut f[c * sample..(c + 1) * sample]);
        match format {
            SampleFormat::S16Le => {
                for (b, x) in column.zip(input.iter()) {
                    let v = (x.clamp(-1.0, 1.0) * S16_SCALE)
                        .round()
                        .clamp(-32_768.0, 32_767.0) as i16;
                    b.copy_from_slice(&v.to_le_bytes());
                }
            }
            SampleFormat::S24_3Le => {
                for (b, x) in column.zip(input.iter()) {
                    let v = (x.clamp(-1.0, 1.0) * S24_SCALE)
                        .round()
                        .clamp(-8_388_608.0, 8_388_607.0) as i32;
                    b.copy_from_slice(&v.to_le_bytes()[..3]);
                }
            }
            SampleFormat::S32Le => {
                for (b, x) in column.zip(input.iter()) {
                    let v = (f64::from(x.clamp(-1.0, 1.0)) * S32_SCALE)
                        .round()
                        .clamp(-2_147_483_648.0, 2_147_483_647.0)
                        as i32;
                    b.copy_from_slice(&v.to_le_bytes());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_reverses_decode_and_clips() {
        for format in [
            SampleFormat::S16Le,
            SampleFormat::S24_3Le,
            SampleFormat::S32Le,
        ] {
            let src = [0.0f32, 0.5, -0.5, 1.0, -1.0, 2.0, -3.0, f32::NAN, 0.25];
            let mut bytes = vec![0u8; src.len() * format.bytes()];
            encode_interleaved(format, &src, &mut bytes).unwrap();
            let mut back = vec![0.0f32; src.len()];
            decode_interleaved(format, &bytes, &mut back).unwrap();
            assert_eq!(back[0], 0.0);
            assert_eq!(back[1], 0.5);
            assert_eq!(back[2], -0.5);
            assert!(back[3] > 0.9999 && back[3] <= 1.0);
            assert_eq!(back[4], -1.0);
            assert!(back[5] > 0.9999 && back[5] <= 1.0, "clipped high");
            assert_eq!(back[6], -1.0, "clipped low");
            assert_eq!(back[7], 0.0, "NaN is silence");
            assert_eq!(back[8], 0.25);
        }
    }

    #[test]
    fn encode_checks_the_buffer_size() {
        let mut bytes = [0u8; 3];
        assert_eq!(
            encode_interleaved(SampleFormat::S16Le, &[0.0, 0.0], &mut bytes),
            Err(ConvertError::ShortBuffer)
        );
    }

    fn planar(frames: usize, channels: usize) -> Vec<Vec<f32>> {
        vec![vec![0.0; frames]; channels]
    }

    fn run_deinterleave(format: SampleFormat, bytes: &[u8], channels: usize) -> Vec<Vec<f32>> {
        let frames = bytes.len() / (format.bytes() * channels);
        let mut out = planar(frames, channels);
        let mut refs: Vec<&mut [f32]> = out.iter_mut().map(|v| v.as_mut_slice()).collect();
        assert_eq!(deinterleave(format, bytes, channels, &mut refs), Ok(frames));
        out
    }

    #[test]
    fn s16_values_and_channel_order() {
        // two frames of two channels: (1, -1) and (32767, -32768)
        let bytes = [1, 0, 0xFF, 0xFF, 0xFF, 0x7F, 0x00, 0x80];
        let out = run_deinterleave(SampleFormat::S16Le, &bytes, 2);
        assert_eq!(out[0], vec![1.0 / 32768.0, 32767.0 / 32768.0]);
        assert_eq!(out[1], vec![-1.0 / 32768.0, -1.0]);
    }

    #[test]
    fn s24_sign_extension() {
        // -1 and the most negative value, one channel
        let bytes = [0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x80];
        let out = run_deinterleave(SampleFormat::S24_3Le, &bytes, 1);
        assert_eq!(out[0], vec![-1.0 / 8_388_608.0, -1.0]);
    }

    #[test]
    fn s32_full_scale() {
        let bytes = [0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00];
        let out = run_deinterleave(SampleFormat::S32Le, &bytes, 1);
        assert_eq!(out[0], vec![-1.0, 0.0]);
    }

    #[test]
    fn s16_round_trip_is_exact_for_every_value() {
        let values: Vec<i16> = (i16::MIN..=i16::MAX).collect();
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let out = run_deinterleave(SampleFormat::S16Le, &bytes, 1);
        let mut back = vec![0u8; bytes.len()];
        interleave(SampleFormat::S16Le, &[&out[0]], values.len(), &mut back).unwrap();
        assert_eq!(back, bytes);
    }

    #[test]
    fn s24_round_trip_is_exact_for_a_sweep() {
        // f32 holds 24 bit integers exactly, so the round trip must be exact.
        let values: Vec<i32> = (-8_388_608..=8_388_607).step_by(4099).collect();
        let bytes: Vec<u8> = values
            .iter()
            .flat_map(|v| v.to_le_bytes()[..3].to_vec())
            .collect();
        let out = run_deinterleave(SampleFormat::S24_3Le, &bytes, 1);
        let mut back = vec![0u8; bytes.len()];
        interleave(SampleFormat::S24_3Le, &[&out[0]], values.len(), &mut back).unwrap();
        assert_eq!(back, bytes);
    }

    #[test]
    fn s32_round_trip_stays_within_float_precision() {
        let values: Vec<i32> = (0..2000).map(|i| (i - 1000) * 2_000_003).collect();
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let out = run_deinterleave(SampleFormat::S32Le, &bytes, 1);
        let mut back = vec![0u8; bytes.len()];
        interleave(SampleFormat::S32Le, &[&out[0]], values.len(), &mut back).unwrap();
        for (i, v) in values.iter().enumerate() {
            let got = i32::from_le_bytes(back[i * 4..i * 4 + 4].try_into().unwrap());
            // float32 has 24 bit of mantissa: the error is below 2^8 at full scale
            assert!(
                (i64::from(got) - i64::from(*v)).abs() <= 256,
                "{v} -> {got}"
            );
        }
    }

    #[test]
    fn interleave_clips_and_keeps_channel_order() {
        let a = [2.0f32, -2.0, 0.0];
        let b = [0.5f32, -0.5, f32::NAN];
        let mut bytes = vec![0u8; 3 * 2 * 2];
        interleave(SampleFormat::S16Le, &[&a, &b], 3, &mut bytes).unwrap();
        let s: Vec<i16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect();
        assert_eq!(s, vec![32767, 16384, -32768, -16384, 0, 0]);
    }

    #[test]
    fn decode_interleaved_matches_deinterleave() {
        for format in [
            SampleFormat::S16Le,
            SampleFormat::S24_3Le,
            SampleFormat::S32Le,
        ] {
            let bytes: Vec<u8> = (0..(format.bytes() * 2 * 5) as u32)
                .map(|i| (i * 37 % 251) as u8)
                .collect();
            let mut inter = vec![0.0f32; 10];
            assert_eq!(decode_interleaved(format, &bytes, &mut inter), Ok(10));
            let (mut l, mut r) = (vec![0.0f32; 5], vec![0.0f32; 5]);
            deinterleave(format, &bytes, 2, &mut [&mut l[..], &mut r[..]]).unwrap();
            for i in 0..5 {
                assert_eq!((inter[2 * i], inter[2 * i + 1]), (l[i], r[i]));
            }
        }
    }

    #[test]
    fn bad_lengths_are_refused() {
        let mut one = [0.0f32; 4];
        let mut refs: Vec<&mut [f32]> = vec![&mut one];
        assert_eq!(
            deinterleave(SampleFormat::S16Le, &[0, 0, 0], 1, &mut refs),
            Err(ConvertError::PartialFrame)
        );
        assert_eq!(
            deinterleave(SampleFormat::S16Le, &[0, 0], 2, &mut refs),
            Err(ConvertError::ChannelCount)
        );
        assert_eq!(
            deinterleave(SampleFormat::S16Le, &[0u8; 10], 1, &mut refs),
            Err(ConvertError::ShortBuffer)
        );
        let src = [0.0f32; 2];
        let mut dst = [0u8; 3];
        assert_eq!(
            interleave(SampleFormat::S16Le, &[&src], 2, &mut dst),
            Err(ConvertError::ShortBuffer)
        );
    }

    #[test]
    fn format_names_parse() {
        for f in [
            SampleFormat::S16Le,
            SampleFormat::S24_3Le,
            SampleFormat::S32Le,
        ] {
            assert_eq!(SampleFormat::parse(f.name()), Some(f));
        }
        assert_eq!(SampleFormat::parse(" S32LE "), Some(SampleFormat::S32Le));
        assert_eq!(SampleFormat::parse("float"), None);
    }
}
