//! Helpers for calling the standard Linux tools ncmd builds on (pactl, busctl, systemctl, …).

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};

/// Find a program on PATH (no `which` needed — minimal systems don't have it).
pub fn find(prog: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")
        .and_then(|p| std::env::split_paths(&p).map(|d| d.join(prog)).find(|f| f.is_file()))
}

pub fn have(prog: &str) -> bool {
    find(prog).is_some()
}

/// Run a program, return its stdout; error (with its stderr) if it fails or is missing.
pub fn run(prog: &str, args: &[&str]) -> Result<String> {
    debug!("run: {prog} {}", args.join(" "));
    let o = Command::new(prog).args(args).output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow::anyhow!("`{prog}` is not installed ({})", package_hint(prog))
        } else {
            anyhow::anyhow!("can't run {prog}: {e}")
        }
    })?;
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
        bail!("{prog} failed: {}", if err.is_empty() { format!("exit {}", o.status.code().unwrap_or(-1)) } else { err });
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Which package provides a tool, for error messages.
pub fn package_hint(prog: &str) -> &'static str {
    match prog {
        "pactl" => "PipeWire's pipewire-pulse or PulseAudio provides it",
        "wl-copy" | "wl-paste" => "install wl-clipboard",
        "xclip" => "install xclip",
        "grim" => "install grim",
        "zenity" => "install zenity (or kdialog)",
        "busctl" | "systemctl" | "loginctl" | "systemd-inhibit" => "part of systemd",
        "spd-say" => "install speech-dispatcher (or espeak-ng)",
        "pw-play" | "paplay" => "install pipewire or pulseaudio-utils",
        _ => "install it with your package manager",
    }
}

pub fn json(prog: &str, args: &[&str]) -> Result<serde_json::Value> {
    let out = run(prog, args)?;
    serde_json::from_str(&out).with_context(|| format!("{prog} gave unexpected output"))
}

/// Call a D-Bus method on the session bus via busctl; returns busctl's JSON reply.
pub fn dbus(dest: &str, path: &str, iface: &str, method: &str, sig: &str, args: &[&str]) -> Result<serde_json::Value> {
    let mut a = vec!["--user", "--json=short", "call", dest, path, iface, method];
    if !sig.is_empty() {
        a.push(sig);
        a.extend_from_slice(args);
    }
    let out = run("busctl", &a)?;
    Ok(serde_json::from_str(&out).unwrap_or(serde_json::Value::Null))
}

/// Read a D-Bus property via busctl (`data` of its JSON).
pub fn dbus_prop(dest: &str, path: &str, iface: &str, prop: &str) -> Result<serde_json::Value> {
    let out = run("busctl", &["--user", "--json=short", "get-property", dest, path, iface, prop])?;
    let v: serde_json::Value = serde_json::from_str(&out)?;
    Ok(v["data"].clone())
}
