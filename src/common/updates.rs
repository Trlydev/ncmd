//! `ncmd update drivers` / `ncmd update all`: gather what can be updated on this PC, show it as a
//! numbered list, let the user pick (`1 2`, `1-3`, `0` = all, Enter = none), install the picks.
//! Each OS supplies the sources (src/linux/updates.rs, src/win/updates.rs).

use std::io::{BufRead, IsTerminal, Write};

use anyhow::{Result, bail};
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// drivers, firmware, kernel / graphics stack — nothing else
    Drivers,
    /// everything: system packages, apps, firmware, ncmd itself
    All,
}

#[derive(Serialize, Clone, Debug)]
pub struct Item {
    /// what it is: kernel, firmware, graphics, driver, package, app, windows, ncmd …
    pub kind: String,
    pub name: String,
    pub from: String,
    pub to: String,
    /// which tool installs it (pacman, apt, flatpak, fwupd, windows-update, winget, scoop, ncmd)
    pub source: String,
    /// the source's own id for it
    #[serde(skip)]
    pub id: String,
}

pub struct Options {
    pub check: bool,
    pub yes: bool,
    pub select: Option<String>,
    pub json: bool,
}

/// "1 2 5", "1-3 7", "0" (all) -> 0-based indexes.
pub fn parse_selection(s: &str, n: usize) -> Result<Vec<usize>> {
    let mut v = Vec::new();
    for part in s.split([' ', ',']).filter(|p| !p.is_empty()) {
        if part == "0" || part.eq_ignore_ascii_case("all") || part.eq_ignore_ascii_case("a") {
            return Ok((0..n).collect());
        }
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (a, b): (usize, usize) = (a.trim().parse().map_err(|_| anyhow::anyhow!("'{part}' isn't a number"))?, b.trim().parse().map_err(|_| anyhow::anyhow!("'{part}' isn't a number"))?);
        if a == 0 || b < a || b > n {
            bail!("'{part}' is outside 1-{n}");
        }
        for i in a..=b {
            if !v.contains(&(i - 1)) {
                v.push(i - 1);
            }
        }
    }
    v.sort();
    Ok(v)
}

fn print_list(title: &str, items: &[Item]) {
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let bold = |s: &str| if color { format!("\x1b[1m{s}\x1b[0m") } else { s.to_string() };
    let dim = |s: &str| if color { format!("\x1b[2m{s}\x1b[0m") } else { s.to_string() };
    println!("{}", bold(title));
    let w = items.iter().map(|i| i.name.chars().count()).max().unwrap_or(10).min(64);
    let wv = items.iter().map(|i| if i.from.is_empty() { i.to.chars().count() } else { i.from.chars().count() + 4 + i.to.chars().count() }).max().unwrap_or(10).min(40);
    for (n, i) in items.iter().enumerate() {
        let ver = if i.from.is_empty() { i.to.clone() } else { format!("{} -> {}", i.from, i.to) };
        let name: String = if i.name.chars().count() > 64 { i.name.chars().take(63).chain(['…']).collect() } else { i.name.clone() };
        println!("  {:>3}  {name:<w$}  {ver:<wv$}  {}", n + 1, dim(&format!("{} · {}", i.kind, i.source)));
    }
}

/// The whole flow. `gather` finds the updates; `install` installs a picked subset (grouped by the
/// caller by source) and returns a summary per line.
pub fn run(scope: Scope, opts: &Options, gather: impl FnOnce(Scope) -> Result<(Vec<Item>, Vec<String>)>, install: impl FnOnce(&[Item]) -> Result<Vec<String>>) -> Result<i32> {
    let what = if scope == Scope::Drivers { "driver and firmware updates" } else { "updates" };
    if opts.json {
        eprintln!("checking for {what}…"); // stdout stays pure JSON
    } else {
        println!("checking for {what}…");
    }
    let (items, notes) = gather(scope)?;
    let show_notes = || {
        for n in &notes {
            println!("note: {n}");
        }
    };
    if opts.json {
        crate::util::print_json(&items);
        for n in &notes {
            eprintln!("note: {n}");
        }
        if opts.check || items.is_empty() {
            return Ok(0);
        }
    }
    if items.is_empty() {
        // no all-clear when a source couldn't be asked
        println!(
            "{}",
            match (notes.is_empty(), scope) {
                (true, Scope::Drivers) => "drivers and firmware are up to date",
                (true, Scope::All) => "everything is up to date",
                (false, _) => "no updates found where ncmd could look:",
            }
        );
        show_notes();
        return Ok(0);
    }
    if !opts.json {
        print_list(&format!("{} update{} available:", items.len(), if items.len() == 1 { "" } else { "s" }), &items);
        show_notes();
    }
    if opts.check {
        return Ok(0);
    }
    let picked = if opts.yes {
        (0..items.len()).collect()
    } else if let Some(s) = &opts.select {
        parse_selection(s, items.len())?
    } else {
        if !std::io::stdin().is_terminal() {
            bail!("no terminal to ask in — add --yes (everything) or --select \"1 3\"");
        }
        loop {
            print!("\nInstall which? (e.g. 1 2, 1-3; 0 = all; Enter = none): ");
            std::io::stdout().flush()?;
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line)?;
            let l = line.trim();
            if l.is_empty() {
                println!("nothing installed");
                return Ok(0);
            }
            match parse_selection(l, items.len()) {
                Ok(v) if !v.is_empty() => break v,
                Ok(_) => continue,
                Err(e) => eprintln!("{e}"),
            }
        }
    };
    let chosen: Vec<Item> = picked.iter().map(|&i| items[i].clone()).collect();
    let results = install(&chosen)?;
    for line in &results {
        println!("{line}");
    }
    // scripts and other PCs need to know when something didn't install
    Ok(if results.iter().any(|l| l.starts_with('✗')) { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selections() {
        assert_eq!(parse_selection("1 3", 5).unwrap(), vec![0, 2]);
        assert_eq!(parse_selection("2-4,1", 5).unwrap(), vec![0, 1, 2, 3]);
        assert_eq!(parse_selection("0", 3).unwrap(), vec![0, 1, 2]);
        assert!(parse_selection("6", 5).is_err() && parse_selection("x", 5).is_err() && parse_selection("3-1", 5).is_err());
        assert_eq!(parse_selection("1 1", 5).unwrap(), vec![0]);
    }
}

/// Set when this run replaced ncmd's own binary (then the agent / service follow).
pub static SELF_UPDATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn self_updated() -> bool {
    SELF_UPDATED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Restart the agent on the new version. Inside the agent's own child (a command from another PC
/// or SSH), the restart would cut the connection that is reporting the result: do it a moment
/// later, from a detached process.
pub fn restart_agent_after_update() {
    if !self_updated() {
        return;
    }
    if crate::common::agentio::relayed() {
        let Ok(exe) = std::env::current_exe() else { return };
        let mut c = std::process::Command::new(&exe);
        c.args(["agent", "restart", "--delay", "3"]).env_remove(crate::common::agentio::RELAYED_ENV);
        c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        #[cfg(unix)]
        unsafe {
            use std::os::unix::process::CommandExt;
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // or it holds our output open and the answer only arrives when the agent goes down
            crate::util::stdio_not_inheritable();
            c.creation_flags(0x0800_0000 | 0x0000_0008); // no window, detached
        }
        let _ = c.spawn();
        println!("the agent restarts on the new version in a moment");
    } else {
        #[cfg(unix)]
        if crate::agent::running().is_some() {
            crate::agent::restart_from(&crate::agent::agent_exe());
        }
    }
}

/// `ncmd update` (ncmd itself), shared by both OSes: with --everywhere the other PCs go first;
/// afterwards, say which PCs still run an older ncmd.
pub fn update_self(check: bool, everywhere: bool, me: impl FnOnce() -> Result<i32>) -> Result<i32> {
    let mut failed = false;
    if everywhere && !check {
        println!("updating your other PCs first…");
        for l in ncmd_client::update_pcs() {
            println!("  {l}");
            failed |= l.starts_with('✗');
        }
    }
    let r = me()?.max(failed as i32);
    if !everywhere {
        let newest = ncmd_client::latest(ncmd_client::release_asset()).map(|r| r.version).unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string());
        let behind: Vec<String> = ncmd_client::pc_versions()
            .into_iter()
            .filter_map(|(n, v)| v.filter(|v| ncmd_client::newer(&newest, v)).map(|v| format!("{n} ({v})")))
            .collect();
        if !behind.is_empty() {
            println!("older ncmd on: {} — `ncmd @all update` (or next time `ncmd update --everywhere`)", behind.join(", "));
        }
    }
    Ok(r)
}
