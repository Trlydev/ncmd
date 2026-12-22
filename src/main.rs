#![doc = "ncmd — control Windows and Linux from the command line (a modern NirCmd)."]

#[macro_use]
mod common;
mod cli;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod win;

// Flat aliases so every module can say crate::util, crate::window, … regardless of folder.
use cli::help;
#[cfg(windows)]
use common::com;
use common::{log, util};
#[cfg(windows)]
use win::agent::install;
#[cfg(windows)]
use win::desktop::{hotkey, image, misc, shell, window};
#[cfg(windows)]
use win::devices::{audio, cdrom, display, input, media};
#[cfg(windows)]
use win::system::{files, power, process, reg, service, winshell};
#[cfg(windows)]
use win::{agent, update};

use std::process::ExitCode;

use clap::Parser;

pub use cli::args::Cli;
pub use cli::check_args;
#[cfg(target_os = "linux")]
use linux::{agent, dispatch};
#[cfg(windows)]
pub use win::dispatch::{dispatch, run_args};

/// `ncmd @pc …` / `ncmd run …`: forward the command untouched — the other PC decides what it means.
fn forward(target: Option<&str>, rest: &[String], verbose: bool) -> ExitCode {
    log::init(verbose);
    let r = if rest.is_empty() {
        Err(anyhow::anyhow!("give the command to run, e.g. `ncmd {} vol mute`", target.map_or("run".to_string(), |t| format!("@{t}"))))
    } else {
        match target {
            // `ncmd @all …`: every PC you're logged in to
            Some(t) if t.eq_ignore_ascii_case("all") => ncmd_client::run_all(rest.to_vec()),
            _ => ncmd_client::run(target, rest.to_vec()),
        }
    };
    match r {
        Ok(c) => ExitCode::from(c.clamp(0, 255) as u8),
        Err(e) => {
            eprintln!("ncmd: {e:#}");
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    // Manifest already declares PMv2; this covers the case where the exe is run without it.
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    // `ncmd … | head`: exit quietly when the reader stops reading, like other Unix tools
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() {
        help::overview();
        return ExitCode::SUCCESS;
    }
    // `ncmd @gamingpc vol mute` / `ncmd run vol mute` (default PC): run on another PC.
    // Global flags in front (`ncmd -v run …`, `ncmd --json @pc …`) go along to that PC.
    let lead = raw.iter().take_while(|a| matches!(a.as_str(), "-v" | "--verbose" | "--json")).count();
    if let Some(first) = raw.get(lead) {
        let target = if let Some(t) = first.strip_prefix('@') { Some(Some(t)) } else if first == "run" { Some(None) } else { None };
        if let Some(t) = target {
            let verbose = raw[..lead].iter().any(|a| a != "--json");
            let mut rest: Vec<String> = raw[lead + 1..].to_vec();
            if !rest.is_empty() {
                rest.splice(0..0, raw[..lead].iter().cloned());
            }
            return forward(t, &rest, verbose);
        }
    }
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            log::init(false);
            if e.kind() == clap::error::ErrorKind::InvalidSubcommand && help::explain_unknown(&raw) {
                error!("bad arguments {raw:?}: NirCmd command name");
                return ExitCode::from(2);
            }
            if e.use_stderr() {
                error!("bad arguments {raw:?}: {}", e.to_string().lines().next().unwrap_or(""));
            }
            e.exit();
        }
    };
    log::init(cli.verbose);
    debug!("ncmd {} on {}", env!("CARGO_PKG_VERSION"), log::os_version());
    #[cfg(windows)]
    debug!("dpi awareness: {}", util::dpi_awareness());
    #[cfg(windows)]
    let _com = com::Com::init();
    let start = std::time::Instant::now();
    let eligible = common::elevate::eligible(&cli.cmd);
    let mut r = dispatch(cli.cmd, cli.json, &raw);
    // refused for lack of admin rights: get them, if the user turned that on
    let mut hint = None;
    if eligible && let Err(e) = &r && common::elevate::denied(e) {
        let on = common::settings::auto_elevate();
        match on.then(|| common::elevate::retry(&raw)).flatten() {
            Some(again) => r = again,
            None => hint = Some(common::elevate::hint(on)),
        }
    }
    let ms = start.elapsed().as_millis();
    match r {
        Ok(code) => {
            info!("{raw:?} -> exit {code} ({ms} ms)");
            ExitCode::from(code.clamp(0, 255) as u8)
        }
        Err(e) => {
            error!("{raw:?} FAILED ({ms} ms): {e:#}");
            eprintln!("ncmd: {e:#}");
            if let Some(h) = hint {
                eprintln!("      {h}");
            }
            if !log::verbose() {
                eprintln!("      (re-run with -v for a full trace; log: {})", log::path().display());
            }
            ExitCode::from(1)
        }
    }
}
