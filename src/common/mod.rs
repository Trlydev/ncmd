//! Shared helpers: logging (and its macros), small utilities, COM setup.
#[macro_use]
pub mod log;
#[cfg(windows)]
pub mod com;
pub mod util;
