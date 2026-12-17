//! Clipboard between PCs: `clip send @pc`, `clip get @pc`, and live two-way `clip sync @pc on`.
//!
//! Live sync runs in the agent: one connection runs `ncmd clip watch` on the other PC, which
//! prints each new clipboard text there (one JSON string per line); our own changes are pushed with
//! `clip set -`. A text equal to the last one seen either way is ignored, so nothing echoes back.
//! Only changes made after sync starts travel; text only, up to 1 MB.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const MAX: usize = 1 << 20;

pub fn local_get() -> Result<String> {
    #[cfg(windows)]
    return crate::misc::clip_get();
    #[cfg(unix)]
    return crate::linux::desktop::clip_get();
}

pub fn local_set(t: &str) -> Result<()> {
    #[cfg(windows)]
    return crate::misc::clip_set(t);
    #[cfg(unix)]
    return crate::linux::desktop::clip_set(t);
}

/// A cheap "did the clipboard change?" token (Windows: the sequence number; else the text itself).
fn change_token() -> Option<String> {
    #[cfg(windows)]
    {
        let n = unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        Some(n.to_string())
    }
    #[cfg(unix)]
    local_get().ok()
}

// ------------------------------------------------------------------ one-shot

/// `clip send @pc`
pub fn send(target: &str) -> Result<String> {
    let t = target.trim_start_matches('@');
    let text = local_get().context("read this PC's clipboard")?;
    if text.len() > MAX {
        bail!("the clipboard text is over 1 MB");
    }
    let (code, _, err) = ncmd_client::collect(t, vec!["clip".into(), "set".into(), "-".into()], Some(text.clone()))?;
    if code != 0 {
        bail!("{}", String::from_utf8_lossy(&err).trim().trim_start_matches("ncmd: "));
    }
    Ok(format!("sent the clipboard ({} characters) to {t}", text.chars().count()))
}

/// `clip get @pc`: that PC's clipboard into ours.
pub fn fetch(target: &str) -> Result<String> {
    let t = target.trim_start_matches('@');
    let (code, out, err) = ncmd_client::collect(t, vec!["clip".into(), "get".into()], None)?;
    if code != 0 {
        bail!("{}", String::from_utf8_lossy(&err).trim().trim_start_matches("ncmd: "));
    }
    let text = String::from_utf8_lossy(&out).to_string();
    local_set(&text)?;
    Ok(format!("copied {t}'s clipboard here ({} characters)", text.chars().count()))
}

// ------------------------------------------------------------------ `clip watch` (the other end)

/// Print every new clipboard text as a JSON line until stdout closes (the watcher hung up).
pub fn watch() -> Result<()> {
    use std::io::Write;
    let mut tok = change_token();
    let mut last = local_get().unwrap_or_default();
    let mut out = std::io::stdout();
    // a heartbeat line now and then notices a closed connection even when nothing changes
    let mut idle = 0;
    loop {
        std::thread::sleep(Duration::from_millis(400));
        let t = change_token();
        if t == tok {
            idle += 1;
            if idle >= 25 {
                idle = 0;
                writeln!(out, "null")?;
                out.flush()?;
            }
            continue;
        }
        tok = t;
        let Ok(text) = local_get() else { continue };
        if text != last && text.len() <= MAX {
            last = text.clone();
            writeln!(out, "{}", serde_json::to_string(&text)?)?;
            out.flush()?;
        }
    }
}

// ------------------------------------------------------------------ live sync (agent)

#[derive(Serialize, Deserialize, Default)]
struct Config {
    pcs: Vec<String>,
}

fn path() -> Result<std::path::PathBuf> {
    Ok(ncmd_client::config_dir()?.join("clipsync.json"))
}

fn load() -> Config {
    path().ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn list() -> Vec<String> {
    load().pcs
}

/// `clip sync @pc on|off`. Returns what changed; the caller restarts the agent.
pub fn set(target: &str, on: bool) -> Result<String> {
    let t = target.trim_start_matches('@').to_string();
    let host = ncmd_client::find_host(Some(&t)).with_context(|| format!("not logged in to '{t}' — `ncmd login {t}` first"))?;
    let mut c = load();
    c.pcs.retain(|p| !p.eq_ignore_ascii_case(&host.name));
    if on {
        c.pcs.push(host.name.clone());
    }
    let p = path()?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(&p, serde_json::to_string_pretty(&c)?)?;
    Ok(if on {
        format!("clipboard sync with {} on: text copied on either PC shows up on the other", host.name)
    } else {
        format!("clipboard sync with {} off", host.name)
    })
}

/// Agent start: one sync worker per configured PC.
pub fn start() {
    for pc in load().pcs {
        std::thread::spawn(move || worker(pc));
    }
}

fn worker(pc: String) {
    info!("clipsync: syncing with {pc}");
    let last = Arc::new(Mutex::new(local_get().unwrap_or_default()));
    // ours -> theirs
    {
        let (pc, last) = (pc.clone(), last.clone());
        std::thread::spawn(move || {
            let mut tok = change_token();
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let t = change_token();
                if t == tok {
                    continue;
                }
                tok = t;
                let Ok(text) = local_get() else { continue };
                if text.len() > MAX || *last.lock().unwrap() == text {
                    continue;
                }
                *last.lock().unwrap() = text.clone();
                match ncmd_client::collect(&pc, vec!["clip".into(), "set".into(), "-".into()], Some(text)) {
                    Ok((0, _, _)) => debug!("clipsync: sent to {pc}"),
                    Ok((_, _, e)) => warn!("clipsync: {pc}: {}", String::from_utf8_lossy(&e).trim()),
                    Err(e) => debug!("clipsync: {pc} unreachable: {e:#}"),
                }
            }
        });
    }
    // theirs -> ours (reconnects with a growing pause while the PC is away)
    let mut pause = 2;
    loop {
        match ncmd_client::stream_lines(&pc, vec!["clip".into(), "watch".into()], &mut |line| {
            let Ok(text) = serde_json::from_str::<Option<String>>(line) else { return };
            let Some(text) = text else { return }; // heartbeat
            let mut l = last.lock().unwrap();
            if *l != text {
                *l = text.clone();
                drop(l);
                match local_set(&text) {
                    Ok(()) => debug!("clipsync: got from {pc}"),
                    Err(e) => warn!("clipsync: set clipboard: {e:#}"),
                }
            }
        }) {
            Ok(()) => pause = 2,
            Err(e) => debug!("clipsync: {pc}: {e:#}"),
        }
        std::thread::sleep(Duration::from_secs(pause));
        pause = (pause * 2).min(60);
    }
}
