//! `ncmd service …` on Linux: systemd (system services, and your user services).

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::sys;
use crate::cli::types::Startup;

#[derive(Serialize, Clone)]
pub struct SvcInfo {
    pub name: String,
    pub display_name: String,
    pub state: &'static str,
    pub pid: u32,
    #[serde(skip)]
    user: bool,
}

fn state(active: &str, sub: &str) -> &'static str {
    match (active, sub) {
        (_, "frozen") => "paused",
        ("active", _) => "running",
        ("activating", _) => "starting",
        ("deactivating", _) => "stopping",
        ("failed", _) => "failed",
        _ => "stopped",
    }
}

fn units(user: bool) -> Result<Vec<SvcInfo>> {
    let mut a = vec!["list-units", "--type=service", "--all", "-o", "json", "--no-pager"];
    if user {
        a.insert(0, "--user");
    }
    let v = sys::json("systemctl", &a)?;
    Ok(v.as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|u| SvcInfo {
            name: u["unit"].as_str().unwrap_or_default().trim_end_matches(".service").to_string(),
            display_name: u["description"].as_str().unwrap_or_default().to_string(),
            state: state(u["active"].as_str().unwrap_or(""), u["sub"].as_str().unwrap_or("")),
            pid: 0,
            user,
        })
        .collect())
}

pub fn list() -> Result<Vec<SvcInfo>> {
    let mut v = units(false)?;
    v.extend(units(true).unwrap_or_default());
    v.sort_by_key(|s| s.name.to_lowercase());
    Ok(v)
}

/// Exact unit name (".service" optional), then description, then a unique part of either.
fn resolve(q: &str) -> Result<SvcInfo> {
    let all = list()?;
    let l = q.trim_end_matches(".service").to_lowercase();
    if let Some(s) = all.iter().find(|s| s.name.to_lowercase() == l || s.display_name.to_lowercase() == l) {
        return Ok(s.clone());
    }
    let hits: Vec<&SvcInfo> = all.iter().filter(|s| s.name.to_lowercase().contains(&l) || s.display_name.to_lowercase().contains(&l)).collect();
    match hits.len() {
        0 => bail!("no service matching '{q}' (see `ncmd service list`)"),
        1 => Ok(hits[0].clone()),
        n => bail!("'{q}' matches {n} services: {} — be more specific", hits.iter().take(6).map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")),
    }
}

fn ctl(s: &SvcInfo, args: &[&str]) -> Result<String> {
    let unit = format!("{}.service", s.name);
    let mut a: Vec<&str> = if s.user { vec!["--user"] } else { vec![] };
    a.extend_from_slice(args);
    a.push(&unit);
    sys::run("systemctl", &a).map_err(|e| {
        let m = format!("{e:#}");
        if m.contains("Access denied") || m.contains("authentication") {
            anyhow::anyhow!("controlling the system service '{}' needs root: run with sudo (or from your desktop session, where polkit can ask)", s.name)
        } else {
            e
        }
    })
}

#[derive(Serialize)]
pub struct SvcStatus {
    pub name: String,
    pub display_name: String,
    pub state: &'static str,
    pub startup: String,
    pub pid: u32,
}

pub fn status(q: &str) -> Result<SvcStatus> {
    let s = resolve(q)?;
    let out = ctl(&s, &["show", "-p", "ActiveState,SubState,UnitFileState,MainPID,Description"])?;
    let get = |k: &str| out.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).unwrap_or("").to_string();
    Ok(SvcStatus {
        state: state(&get("ActiveState"), &get("SubState")),
        startup: match get("UnitFileState").as_str() {
            "enabled" | "enabled-runtime" | "alias" => "auto",
            "masked" | "masked-runtime" => "disabled",
            "static" | "indirect" | "generated" => "static",
            _ => "manual",
        }
        .into(),
        pid: get("MainPID").parse().unwrap_or(0),
        display_name: get("Description"),
        name: s.name,
    })
}

pub enum Action {
    Start,
    Stop,
    Restart,
    Pause,
    Continue,
}

pub fn control(q: &str, a: Action) -> Result<String> {
    let s = resolve(q)?;
    match a {
        Action::Start => ctl(&s, &["start"])?,
        Action::Stop => ctl(&s, &["stop"])?,
        Action::Restart => ctl(&s, &["restart"])?,
        Action::Pause => ctl(&s, &["freeze"])?,
        Action::Continue => ctl(&s, &["thaw"])?,
    };
    let st = status(&s.name)?;
    Ok(format!("{} ({}): {}", st.display_name, st.name, st.state))
}

pub fn set_startup(q: &str, t: Startup) -> Result<String> {
    let s = resolve(q)?;
    match t {
        Startup::Auto | Startup::Delayed => {
            let _ = ctl(&s, &["unmask"]);
            ctl(&s, &["enable"])?
        }
        Startup::Manual => {
            let _ = ctl(&s, &["unmask"]);
            ctl(&s, &["disable"])?
        }
        Startup::Disabled => ctl(&s, &["mask"])?,
    };
    let st = status(&s.name)?;
    Ok(format!("{} ({}): startup {}", st.display_name, st.name, st.startup))
}

/// `ncmd shell`: the user's shell (or --using), exit code passed through.
pub fn shell(script: &str, using: Option<&str>) -> Result<i32> {
    let sh = match using {
        Some(u) if u.contains('/') => u.to_string(),
        Some(u) => sys::find(u).map(|p| p.display().to_string()).with_context(|| format!("shell '{u}' not found"))?,
        None => std::env::var("SHELL").ok().filter(|s| !s.is_empty() && std::path::Path::new(s).is_file()).unwrap_or_else(|| "/bin/sh".into()),
    };
    let st = std::process::Command::new(&sh).args(["-c", script]).status().with_context(|| format!("start {sh}"))?;
    Ok(st.code().unwrap_or(1))
}
