//! Gateway between local ALSA audio interfaces and MXL audio flows.
//!
//! The modules in this crate are free of hardware and of libmxl, so they run in
//! plain unit tests: sample format conversion, drift control and block
//! resampling, settings, and the port layout derived from the settings.

pub mod config;
pub mod convert;
pub mod groups;
pub mod resample;
pub mod rt;
pub mod servo;
pub mod timing;
