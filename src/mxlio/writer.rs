//! Continuous-flow writers through `mxl-sys`.
//!
//! The safe `MxlInstance::create_flow_writer` at the pinned revision frees the
//! options string before libmxl reads it, so the commit and sync batch hints
//!  could not be set. This wrapper owns its own
//! instance and passes the options while they are alive. Back to the safe API once
//! a v1.1 release has the upstream fix (aed4cac6).

use std::ffi::CString;
use std::path::Path;
use std::sync::Arc;

use super::Api;

fn status(code: mxl_sys::Status, what: &str) -> Result<(), String> {
    if code == mxl_sys::MXL_STATUS_OK {
        Ok(())
    } else {
        Err(format!("{what}: MXL status {code}"))
    }
}

/// An MXL instance for writers in one domain.
pub struct WriterInstance {
    api: Api,
    instance: mxl_sys::Instance,
}

// The MXL API is thread-safe at the instance level.
unsafe impl Send for WriterInstance {}
unsafe impl Sync for WriterInstance {}

impl WriterInstance {
    pub fn new(api: Api, domain: &Path) -> Result<Self, String> {
        let domain = CString::new(domain.display().to_string()).map_err(|e| e.to_string())?;
        let options = CString::new("").map_err(|e| e.to_string())?;
        // SAFETY: both strings live until the call returns.
        let instance = unsafe { api.create_instance(domain.as_ptr(), options.as_ptr()) };
        if instance.is_null() {
            return Err("MXL instance for the output domain could not be created".into());
        }
        Ok(Self { api, instance })
    }

    /// Remove flows that no writer holds any more (left behind by a crash).
    pub fn garbage_collect(&self) -> Result<(), String> {
        // SAFETY: valid instance.
        status(
            unsafe { self.api.garbage_collect_flows(self.instance) },
            "garbage collect flows",
        )
    }

    /// Create (or open) a continuous flow. `commit_samples` becomes both the commit
    /// and the sync batch hint.
    pub fn create_samples_writer(
        self: &Arc<Self>,
        flow_def: &str,
        commit_samples: u32,
    ) -> Result<SamplesWriter, String> {
        let def = CString::new(flow_def).map_err(|e| e.to_string())?;
        let options = CString::new(
            serde_json::json!({"maxCommitBatchSizeHint": commit_samples, "maxSyncBatchSizeHint": commit_samples}).to_string(),
        )
        .map_err(|e| e.to_string())?;
        let mut writer: mxl_sys::FlowWriter = std::ptr::null_mut();
        let mut info = std::mem::MaybeUninit::<mxl_sys::FlowConfigInfo>::zeroed();
        let mut created = false;
        // SAFETY: the strings and out-pointers are valid for the duration of the call.
        let code = unsafe {
            self.api.create_flow_writer(
                self.instance,
                def.as_ptr(),
                options.as_ptr(),
                &mut writer,
                info.as_mut_ptr(),
                &mut created,
            )
        };
        status(code, "create flow writer")?;
        if writer.is_null() {
            return Err("create flow writer returned no writer".into());
        }
        // SAFETY: initialised by libmxl on success.
        let info = unsafe { info.assume_init() };
        // SAFETY: the union holds the continuous part for audio flows.
        let (channels, buffer) = unsafe {
            (
                info.__bindgen_anon_1.continuous.channelCount,
                info.__bindgen_anon_1.continuous.bufferLength,
            )
        };
        Ok(SamplesWriter {
            owner: self.clone(),
            writer,
            channels: channels as usize,
            buffer_length: buffer,
            commit_hint: info.common.maxCommitBatchSizeHint,
            created,
        })
    }
}

impl Drop for WriterInstance {
    fn drop(&mut self) {
        // SAFETY: the instance was created by this wrapper and all writers borrow it.
        unsafe { self.api.destroy_instance(self.instance) };
    }
}

/// A continuous-flow writer. Not thread-safe; owned by one thread at a time.
pub struct SamplesWriter {
    owner: Arc<WriterInstance>,
    writer: mxl_sys::FlowWriter,
    pub channels: usize,
    pub buffer_length: u32,
    pub commit_hint: u32,
    pub created: bool,
}

unsafe impl Send for SamplesWriter {}

impl SamplesWriter {
    /// Write `count` samples per channel ending before head index `head`
    /// (`[head − count, head)`). `fill(channel, offset, samples)` fills the samples
    /// starting at `offset` within the range (a range that wraps the ring comes in
    /// two pieces).
    pub fn write(
        &mut self,
        head: u64,
        count: usize,
        mut fill: impl FnMut(usize, usize, &mut [f32]),
    ) -> Result<(), String> {
        let mut slice = std::mem::MaybeUninit::<mxl_sys::MutableWrappedMultiBufferSlice>::zeroed();
        // SAFETY: valid writer and out-pointer.
        let code = unsafe {
            self.owner
                .api
                .flow_writer_open_samples(self.writer, head, count, slice.as_mut_ptr())
        };
        status(code, "open samples")?;
        // SAFETY: initialised on success.
        let slice = unsafe { slice.assume_init() };
        for c in 0..slice.count.min(self.channels) {
            let mut done = 0;
            for fragment in &slice.base.fragments {
                let n = fragment.size / 4;
                if n == 0 {
                    continue;
                }
                // SAFETY: libmxl hands out `size` bytes per channel at `pointer + stride * c`,
                // aligned for f32 samples.
                let samples = unsafe {
                    std::slice::from_raw_parts_mut(
                        (fragment.pointer as *mut u8)
                            .add(slice.stride * c)
                            .cast::<f32>(),
                        n,
                    )
                };
                fill(c, done, samples);
                done += n;
            }
            debug_assert_eq!(done, count);
        }
        // SAFETY: valid writer with an open range.
        status(
            unsafe { self.owner.api.flow_writer_commit_samples(self.writer) },
            "commit samples",
        )
    }
}

impl Drop for SamplesWriter {
    fn drop(&mut self) {
        // SAFETY: the writer belongs to this instance. Releasing the last writer
        // deletes the flow (§4.2), so writers are only dropped on unpublish or stop.
        unsafe {
            self.owner
                .api
                .release_flow_writer(self.owner.instance, self.writer)
        };
    }
}

impl crate::engine::BlockSink for SamplesWriter {
    fn write(&mut self, head: u64, count: usize, planes: &[Vec<f32>]) -> Result<(), String> {
        if planes.len() != self.channels || planes.iter().any(|p| p.len() < count) {
            return Err("block does not match the flow's channels".into());
        }
        SamplesWriter::write(self, head, count, |c, offset, dst| {
            dst.copy_from_slice(&planes[c][offset..offset + dst.len()]);
        })
    }
}

/// A flow that follows the `master_enable` of its NMOS sender (BCP-007-03): while it is
/// off the flow does not exist (the writer is released, which removes the flow); when it
/// goes on again the flow is created with the same id. The next block after a switch
/// creates or removes it, so the (rare) file work happens in the writer thread.
pub struct SwitchedWriter {
    writer: Option<SamplesWriter>,
    enabled: Arc<std::sync::atomic::AtomicBool>,
    make: Box<dyn Fn() -> Result<SamplesWriter, String> + Send>,
    retry_at: Option<std::time::Instant>,
}

impl SwitchedWriter {
    pub fn new(
        writer: SamplesWriter,
        enabled: Arc<std::sync::atomic::AtomicBool>,
        make: Box<dyn Fn() -> Result<SamplesWriter, String> + Send>,
    ) -> Self {
        Self {
            writer: Some(writer),
            enabled,
            make,
            retry_at: None,
        }
    }
}

impl crate::engine::BlockSink for SwitchedWriter {
    fn write(&mut self, head: u64, count: usize, planes: &[Vec<f32>]) -> Result<(), String> {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.enabled.load(Relaxed) {
            if self.writer.take().is_some() {
                tracing::info!("sender disabled: flow removed");
            }
            return Ok(());
        }
        if self.writer.is_none() {
            if self.retry_at.is_some_and(|t| std::time::Instant::now() < t) {
                return Ok(());
            }
            match (self.make)() {
                Ok(w) => {
                    tracing::info!("sender enabled: flow created");
                    self.writer = Some(w);
                    self.retry_at = None;
                }
                Err(e) => {
                    self.retry_at =
                        Some(std::time::Instant::now() + std::time::Duration::from_secs(1));
                    return Err(format!("flow could not be created: {e}"));
                }
            }
        }
        match self.writer.as_mut() {
            Some(w) => crate::engine::BlockSink::write(w, head, count, planes),
            None => Ok(()),
        }
    }
}
