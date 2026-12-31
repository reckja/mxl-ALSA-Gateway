//! Counters and state shared by the threads, rendered for `/metrics` and `/readyz`.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};

#[derive(Default)]
pub struct Metrics {
    pub card_open: AtomicBool,
    /// The card keeps failing (xruns in a row): open, but not playing or recording.
    pub card_stalled: AtomicBool,
    pub flows_ready: AtomicBool,
    pub clock_ok: AtomicBool,
    /// The NMOS node is registered, or no registry is required.
    /// Currently registered with the registry (or none required).
    pub nmos_ok: AtomicBool,
    /// The registry was reached at least once (or none required).
    pub registry_seen: AtomicBool,
    /// A real-time priority is in force on the audio threads.
    pub rt_active: AtomicBool,
    /// Name of the thread on the commit grid ("writer" or "player"), for `/livez`.
    pub grid_thread: std::sync::OnceLock<&'static str>,
    /// `CLOCK_TAI - CLOCK_REALTIME` in seconds, as measured at start.
    pub tai_offset_s: AtomicI64,
    pub blocks_written: AtomicU64,
    /// Blocks committed as silence because the card delivered too little.
    pub underruns: AtomicU64,
    /// Blocks the writer thread started more than one block late.
    pub late_blocks: AtomicU64,
    /// Periods lost because the FIFO was full.
    pub overruns: AtomicU64,
    /// ALSA xruns (the card's own buffer ran over).
    pub xruns: AtomicU64,
    pub resyncs: AtomicU64,
    pub clock_jumps: AtomicU64,
    pub device_losses: AtomicU64,
    pub write_errors: AtomicU64,
    /// Playback: blocks of a connected receiver that could not be read in time (played as silence).
    pub source_misses: AtomicU64,
    /// Playback: receivers with a flow connected.
    pub sources_connected: AtomicU64,
    /// TAI time of the writer's last block, for `/livez` (0 before the first).
    pub last_block_ns: AtomicU64,
    pub fill_frames: AtomicU64,
    /// Learned drift of the card against the platform clock, parts per billion.
    pub drift_ppb: AtomicI64,
    /// The part of the latency that does not change, in frames (see `render`).
    pub latency_fixed_frames: AtomicU64,
    /// Playback: the largest read delay of the connected sources, in frames (0 on capture).
    pub read_delay_frames: AtomicU64,
}

impl Metrics {
    /// `(ready, text)`. Ready (HTTP 200): the API and the flows are there and the registry
    /// was reached once. The card, the clock and the current registration only show in
    /// the text and the metrics: a missing card must not take the pod's web access away.
    pub fn readiness(&self) -> (bool, String) {
        let card = self.card_open.load(Relaxed);
        let running = card && !self.card_stalled.load(Relaxed);
        let flows = self.flows_ready.load(Relaxed);
        let clock = self.clock_ok.load(Relaxed);
        let nmos = self.nmos_ok.load(Relaxed);
        let ready = flows && self.registry_seen.load(Relaxed);
        (
            ready,
            format!(
                "{{\"ready\":{ready},\"card_open\":{card},\"card_running\":{running},\"flows\":{flows},\"clock_ok\":{clock},\"registered\":{nmos},\"tai_offset_s\":{}}}\n",
                self.tai_offset_s.load(Relaxed)
            ),
        )
    }

    /// Alive while the audio thread on the grid commits blocks: the last one is less
    /// than 10 s old. Before the first block (start-up) the process counts as alive.
    pub fn liveness(&self, now_ns: u64) -> (bool, String) {
        let last = self.last_block_ns.load(Relaxed);
        if last == 0 || now_ns.saturating_sub(last) < 10_000_000_000 {
            (true, "ok\n".into())
        } else {
            (
                false,
                format!(
                    "the {} thread has stopped committing\n",
                    self.grid_thread.get().copied().unwrap_or("audio")
                ),
            )
        }
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "# HELP mxl_alsa_gateway_build_info Version of the gateway\n# TYPE mxl_alsa_gateway_build_info gauge\nmxl_alsa_gateway_build_info{{version=\"{}\"}} 1\n",
            env!("CARGO_PKG_VERSION")
        ));
        let causes: [(&str, &AtomicU64); 9] = [
            ("xrun", &self.xruns),
            ("underrun", &self.underruns),
            ("overrun", &self.overruns),
            ("late_block", &self.late_blocks),
            ("resync", &self.resyncs),
            ("clock_jump", &self.clock_jumps),
            ("device_loss", &self.device_losses),
            ("write_error", &self.write_errors),
            ("source_miss", &self.source_misses),
        ];
        out.push_str("# HELP mxl_alsa_gateway_errors_total Problems by cause\n# TYPE mxl_alsa_gateway_errors_total counter\n");
        for (cause, counter) in causes {
            out.push_str(&format!(
                "mxl_alsa_gateway_errors_total{{cause=\"{cause}\"}} {}\n",
                counter.load(Relaxed)
            ));
        }
        let mut line = |name: &str, kind: &str, help: &str, value: i64| {
            out.push_str(&format!(
                "# HELP mxl_alsa_gateway_{name} {help}\n# TYPE mxl_alsa_gateway_{name} {kind}\nmxl_alsa_gateway_{name} {value}\n"
            ));
        };
        let g = |a: &AtomicU64| a.load(Relaxed) as i64;
        let b = |a: &AtomicBool| i64::from(a.load(Relaxed));
        line(
            "rt_active",
            "gauge",
            "1 while the audio threads run with a real-time priority",
            b(&self.rt_active),
        );
        line(
            "card_open",
            "gauge",
            "1 while the sound card is open",
            b(&self.card_open),
        );
        line(
            "card_running",
            "gauge",
            "1 while the open card is running; 0 when it has not been opened or keeps failing with xruns",
            i64::from(self.card_open.load(Relaxed) && !self.card_stalled.load(Relaxed)),
        );
        line(
            "flows_ready",
            "gauge",
            "1 when the MXL flows exist",
            b(&self.flows_ready),
        );
        line(
            "nmos_registered",
            "gauge",
            "1 when the NMOS node is registered or no registry is needed",
            b(&self.nmos_ok),
        );
        line(
            "clock_ok",
            "gauge",
            "1 when CLOCK_TAI minus CLOCK_REALTIME is 37 s",
            b(&self.clock_ok),
        );
        line(
            "tai_offset_seconds",
            "gauge",
            "CLOCK_TAI minus CLOCK_REALTIME",
            self.tai_offset_s.load(Relaxed),
        );
        line(
            "blocks_written_total",
            "counter",
            "Blocks committed to MXL",
            g(&self.blocks_written),
        );
        line(
            "underruns_total",
            "counter",
            "Blocks of silence for lack of card data (capture) or a card that ran dry (playback)",
            g(&self.underruns),
        );
        line(
            "late_blocks_total",
            "counter",
            "Blocks started more than one block late",
            g(&self.late_blocks),
        );
        line(
            "overruns_total",
            "counter",
            "Card periods dropped because the FIFO was full",
            g(&self.overruns),
        );
        line("xruns_total", "counter", "ALSA xruns", g(&self.xruns));
        line(
            "read_delay_frames",
            "gauge",
            "Playback: the largest read delay of the connected sources in frames (the set delay, or the higher one a source needs); the set delay while none is connected",
            g(&self.read_delay_frames),
        );
        line(
            "latency_estimate_frames",
            "gauge",
            "Estimated delay between the card and the MXL index in frames at 48 kHz: capture is one card period plus the buffer fill, playback the largest read delay of the connected sources plus the buffer fill plus the ALSA buffer. Not measured; USB and converter delays are not included",
            g(&self.latency_fixed_frames) + g(&self.read_delay_frames) + g(&self.fill_frames),
        );
        line(
            "resyncs_total",
            "counter",
            "FIFO resynchronisations",
            g(&self.resyncs),
        );
        line(
            "clock_jumps_total",
            "counter",
            "Clock steps seen by the writer",
            g(&self.clock_jumps),
        );
        line(
            "device_losses_total",
            "counter",
            "Times the card was lost",
            g(&self.device_losses),
        );
        line(
            "write_errors_total",
            "counter",
            "Failed MXL writes",
            g(&self.write_errors),
        );
        line(
            "source_misses_total",
            "counter",
            "Playback blocks of a connected receiver that were not available in time",
            g(&self.source_misses),
        );
        line(
            "sources_connected",
            "gauge",
            "Playback receivers that are connected to a flow",
            g(&self.sources_connected),
        );
        line(
            "fifo_fill_frames",
            "gauge",
            "Frames waiting in the FIFO",
            g(&self.fill_frames),
        );
        line(
            "drift_ppb",
            "gauge",
            "Learned card clock drift, parts per billion",
            self.drift_ppb.load(Relaxed),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_needs_flows_and_one_registration_but_not_the_card() {
        let m = Metrics::default();
        assert!(!m.readiness().0);
        m.flows_ready.store(true, Relaxed);
        assert!(!m.readiness().0);
        m.registry_seen.store(true, Relaxed);
        // no card, no clock, registry gone again: still ready
        let (ready, text) = m.readiness();
        assert!(ready);
        assert!(text.contains("\"card_open\":false"));
        assert!(text.contains("\"card_running\":false"));
    }

    #[test]
    fn liveness_needs_a_recent_block() {
        let m = Metrics::default();
        assert!(m.liveness(10_000_000_000).0);
        m.last_block_ns.store(10_000_000_000, Relaxed);
        assert!(m.liveness(11_000_000_000).0);
        assert!(!m.liveness(21_000_000_000).0);
    }

    #[test]
    fn errors_by_cause_and_the_latency_estimate_are_reported() {
        let m = Metrics::default();
        m.xruns.store(3, Relaxed);
        m.underruns.store(2, Relaxed);
        m.latency_fixed_frames.store(48, Relaxed);
        m.read_delay_frames.store(48, Relaxed);
        m.fill_frames.store(48, Relaxed);
        let text = m.render();
        assert!(text.contains("mxl_alsa_gateway_errors_total{cause=\"xrun\"} 3"));
        assert!(text.contains("mxl_alsa_gateway_errors_total{cause=\"underrun\"} 2"));
        assert!(text.contains("mxl_alsa_gateway_latency_estimate_frames 144"));
        assert!(text.contains("mxl_alsa_gateway_read_delay_frames 48"));
        assert!(text.contains("mxl_alsa_gateway_build_info{version="));
    }

    #[test]
    fn the_metrics_carry_the_prefix() {
        let m = Metrics::default();
        m.xruns.store(3, Relaxed);
        let text = m.render();
        assert!(text.contains("mxl_alsa_gateway_xruns_total 3"));
        assert!(text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .all(|l| l.starts_with("mxl_alsa_gateway_")));
    }
}
