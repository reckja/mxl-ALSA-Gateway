//! Process start-up. Exit codes: 0, 75 (a port cannot be bound or libmxl cannot
//! be loaded), 78 (invalid configuration), 143 (SIGTERM).

use std::process::ExitCode;

use mxl_alsa_gateway::config::{Config, MXL_REVISION};
use mxl_alsa_gateway::groups;

const EX_CONFIG: u8 = 78;

fn main() -> ExitCode {
    if std::env::args().any(|a| a == "--version") {
        println!("mxl-alsa-gateway {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let config = match Config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mxl-alsa-gateway: invalid configuration: {e}");
            return ExitCode::from(EX_CONFIG);
        }
    };
    let ports = groups::ports(config.direction, &config.groups);
    eprintln!(
        "mxl-alsa-gateway {} (MXL {}): {} {} channels, {} port(s)",
        env!("CARGO_PKG_VERSION"),
        MXL_REVISION,
        config.alsa_device,
        config.alsa_channels,
        ports.len()
    );
    for p in &ports {
        eprintln!("  {} ({} channels)", p.label, p.channels);
    }
    eprintln!("mxl-alsa-gateway: the audio path is not part of this build yet");
    ExitCode::SUCCESS
}
