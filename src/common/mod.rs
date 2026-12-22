//! Shared helpers: logging (and its macros), small utilities, COM setup.
#[macro_use]
pub mod log;
#[cfg(windows)]
pub mod com;
pub mod agentio;
pub mod clipsync;
pub mod elevate;
pub mod monitor_input;
pub mod remote;
pub mod settings;
pub mod updates;
pub mod util;
