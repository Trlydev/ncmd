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
        if opts.check {
            return Ok(0);
        }
    }
    if items.is_empty() {
        println!("{}", if scope == Scope::Drivers { "drivers and firmware are up to date" } else { "everything is up to date" });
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
    for line in install(&chosen)? {
        println!("{line}");
    }
    Ok(0)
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
