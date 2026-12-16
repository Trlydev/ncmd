//! The command line (shared by every platform) and the help.
pub mod args;
pub mod help;
pub mod types;

use clap::Parser;

/// Does this parse as an ncmd command line? (used to validate hotkey commands)
pub fn check_args(args: &[String]) -> anyhow::Result<()> {
    args::Cli::try_parse_from(std::iter::once("ncmd".to_string()).chain(args.iter().cloned()))?;
    Ok(())
}
