//! The desktop agent (lets ncmd work over SSH) and `ncmd install` / `uninstall`.
pub mod install;
pub mod pty;
pub mod relay;
pub mod service;
pub use crate::common::remote;

pub use relay::*;
