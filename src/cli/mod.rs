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

/// The completion script for a shell.
pub fn completions(shell: clap_complete::Shell) -> Vec<u8> {
    use clap::CommandFactory;
    let mut out = Vec::new();
    clap_complete::generate(shell, &mut args::Cli::command(), "ncmd", &mut out);
    out
}

/// `ncmd completions …`
pub fn print_completions(shell: clap_complete::Shell) -> anyhow::Result<()> {
    use std::io::Write;
    std::io::stdout().write_all(&completions(shell))?;
    if shell == clap_complete::Shell::PowerShell && std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        eprintln!("\n# to load it in every PowerShell: add this line to $PROFILE\n#   ncmd completions powershell | Out-String | Invoke-Expression");
    }
    Ok(())
}
