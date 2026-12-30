//! The MXL reader of a playback receiver: opens a flow of another domain and reads
//! blocks of samples from it.

use std::path::Path;
use std::time::Duration;

use uuid::Uuid;

use super::Api;
use crate::player::{Source, SourceError};

/// A connected flow. Owned by the playback thread once opened.
pub struct MxlSource {
    reader: mxl::SamplesReader,
    channels: usize,
    timeout: Duration,
    hint: usize,
    /// What the flow keeps for readers: half its ring.
    span: usize,
}

impl MxlSource {
    /// Open `flow` in the domain at `domain`. Fails when the flow does not exist
    /// (yet), is not float32 audio at 48 kHz, or has not `channels` channels.
    pub fn open(
        api: Api,
        domain: &Path,
        flow: Uuid,
        channels: usize,
        timeout: Duration,
    ) -> Result<Self, String> {
        let instance = mxl::MxlInstance::new(api, &domain.display().to_string(), "")
            .map_err(|e| format!("domain {}: {e}", domain.display()))?;
        let reader = instance
            .create_flow_reader(&flow.to_string())
            .map_err(|e| format!("flow {flow}: {e}"))?
            .to_samples_reader()
            .map_err(|e| format!("flow {flow}: {e}"))?;
        let info = reader
            .get_config_info()
            .map_err(|e| format!("flow {flow}: {e}"))?;
        let rate = info
            .common()
            .sample_rate()
            .map_err(|e| format!("flow {flow}: {e}"))?;
        if rate.numerator != 48_000 || rate.denominator != 1 {
            return Err(format!(
                "flow {flow} runs at {}/{} Hz, not 48000",
                rate.numerator, rate.denominator
            ));
        }
        let continuous = info.continuous().map_err(|e| format!("flow {flow}: {e}"))?;
        let have = continuous.channelCount as usize;
        let span = continuous.bufferLength as usize / 2;
        if have != channels {
            return Err(format!(
                "flow {flow} has {have} channels, the receiver {channels}"
            ));
        }
        Ok(Self {
            reader,
            channels,
            timeout,
            hint: info.common().max_commit_batch_size_hint() as usize,
            span,
        })
    }
}

impl Source for MxlSource {
    fn required_delay(&self) -> usize {
        // the sender commits in blocks of `hint`: a block is complete up to one block late;
        // twice that, plus a block of our own, covers the jitter on the same host
        self.hint * 2 + 48
    }

    fn readable_span(&self) -> usize {
        self.span
    }

    fn read(&mut self, end: u64, count: usize, planes: &mut [Vec<f32>]) -> Result<(), SourceError> {
        if planes.len() != self.channels {
            return Err(SourceError::Gone);
        }
        let data = match self.reader.get_samples(end, count, self.timeout) {
            Ok(d) => d,
            Err(
                mxl::Error::OutOfRangeTooEarly
                | mxl::Error::OutOfRangeTooLate
                | mxl::Error::Timeout,
            ) => return Err(SourceError::Missed),
            Err(_) => return Err(SourceError::Gone),
        };
        for (c, plane) in planes.iter_mut().enumerate() {
            let (a, b) = data.channel_data(c).map_err(|_| SourceError::Gone)?;
            if a.len() + b.len() < count * 4 {
                return Err(SourceError::Missed);
            }
            let samples = a
                .as_chunks::<4>()
                .0
                .iter()
                .chain(b.as_chunks::<4>().0)
                .take(count);
            for (out, chunk) in plane.iter_mut().zip(samples) {
                *out = f32::from_ne_bytes(*chunk);
            }
        }
        Ok(())
    }
}
