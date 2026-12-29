//! MXL I/O: the library, the gateway's own output domain, the flow writer and the flow reader.

pub mod domain;
pub mod reader;
pub mod writer;

use std::sync::Arc;

use uuid::Uuid;

pub use mxl::MxlApi;

/// libmxl, found through the dynamic linker (the image installs it in the linker
/// path; locally `LD_LIBRARY_PATH=/opt/mxl/lib`).
pub const LIBRARY: &str = "libmxl.so.1";

pub type Api = Arc<MxlApi>;

pub fn load() -> Result<Api, String> {
    mxl::load_api(LIBRARY).map_err(|e| format!("cannot load {LIBRARY}: {e}"))
}

/// The flow definition of an audio output: float32, 48 kHz, fixed channel count.
pub fn audio_flow_def(
    flow: Uuid,
    source: Uuid,
    device: Uuid,
    label: &str,
    channels: usize,
) -> String {
    serde_json::json!({
        "id": flow.to_string(),
        "source_id": source.to_string(),
        "device_id": device.to_string(),
        "label": label,
        "description": label,
        "format": "urn:x-nmos:format:audio",
        "tags": {"urn:x-nmos:tag:grouphint/v1.0": [format!("{label}:Audio")]},
        "version": "0:0",
        "parents": [],
        "media_type": "audio/float32",
        "sample_rate": {"numerator": 48000, "denominator": 1},
        "channel_count": channels,
        "bit_depth": 32
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flow_definition_has_the_audio_fields() {
        let id = Uuid::nil();
        let v: serde_json::Value =
            serde_json::from_str(&audio_flow_def(id, id, id, "Capture 1", 8)).unwrap();
        assert_eq!(v["media_type"], "audio/float32");
        assert_eq!(v["channel_count"], 8);
        assert_eq!(v["sample_rate"]["numerator"], 48000);
    }
}
