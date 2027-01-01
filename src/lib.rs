//! Gateway between local ALSA audio interfaces and MXL audio flows.
//!
//! The modules in this crate are free of hardware and of libmxl, so they run in
//! plain unit tests: sample format conversion, drift control and block
//! resampling, settings, and the port layout derived from the settings.

pub mod capture;
pub mod config;
pub mod controls;
pub mod convert;
pub mod engine;
pub mod groups;
pub mod http;
pub mod ids;
pub mod metrics;
pub mod mxlio;
pub mod nmos;
pub mod player;
pub mod resample;
pub mod rt;
pub mod servo;
pub mod state;
pub mod timing;
