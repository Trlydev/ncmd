//! The desktop agent (lets ncmd work over SSH) and `ncmd install` / `uninstall`.
pub mod install;
pub mod relay;
pub mod remote;

pub use relay::*;
