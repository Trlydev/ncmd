//! `ncmd vol …` on Linux via PipeWire / PulseAudio (`pactl`). Same output as on Windows.

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;

use super::sys;
use crate::util::Toggle;

#[derive(Serialize)]
pub struct VolState {
    pub device: String,
    pub volume: f32,
    pub muted: bool,
}

#[derive(Serialize)]
pub struct DeviceInfo {
    pub kind: &'static str,
    pub name: String,
    pub id: String,
    pub default: bool,
}

#[derive(Serialize)]
pub struct AppSession {
    pub pid: u32,
    pub process: String,
    pub device: String,
    pub volume: f32,
    pub muted: bool,
    #[serde(skip)]
    index: u64,
}

fn kind(mic: bool) -> (&'static str, &'static str) {
    if mic { ("source", "sources") } else { ("sink", "sinks") }
}

/// Average channel volume in percent from pactl's {"front-left": {"value_percent": "40%"}, …}.
fn percent(v: &Value) -> f32 {
    let vals: Vec<f32> = v
        .as_object()
        .map(|m| m.values().filter_map(|c| c["value_percent"].as_str()?.trim_end_matches('%').parse().ok()).collect())
        .unwrap_or_default();
    if vals.is_empty() { 0.0 } else { vals.iter().sum::<f32>() / vals.len() as f32 }
}

fn list(mic: bool) -> Result<Vec<Value>> {
    let v = sys::json("pactl", &["-f", "json", "list", kind(mic).1])?;
    Ok(v.as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        // "Monitor of …" sources are loopbacks of the speakers, not microphones
        .filter(|d| !(mic && d["properties"]["device.class"].as_str() == Some("monitor")))
        .collect())
}

fn default_name(mic: bool) -> Result<String> {
    Ok(sys::run("pactl", &[if mic { "get-default-source" } else { "get-default-sink" }])?.trim().to_string())
}

/// `None` → default device; otherwise a case-insensitive part of its description, or its name.
fn find(mic: bool, q: Option<&str>) -> Result<Value> {
    let want = match q {
        None => {
            // right after login PipeWire may not have picked a default yet ("@DEFAULT_SINK@"): wait a bit
            for _ in 0..20 {
                let d = default_name(mic)?;
                if !d.starts_with('@')
                    && let Some(x) = list(mic)?.into_iter().find(|x| x["name"] == d)
                {
                    return Ok(x);
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            bail!("no default {} device yet (is the audio service still starting?)", if mic { "recording" } else { "playback" });
        }
        Some(q) => q.to_lowercase(),
    };
    list(mic)?
        .into_iter()
        .find(|x| x["name"].as_str() == Some(want.as_str()) || x["description"].as_str().is_some_and(|d| d.to_lowercase().contains(&want)))
        .with_context(|| format!("no active {} device matching '{want}' (see `ncmd vol devices`)", if mic { "recording" } else { "playback" }))
}

pub fn get(mic: bool, dev: Option<&str>) -> Result<VolState> {
    let d = find(mic, dev)?;
    Ok(VolState {
        device: d["description"].as_str().unwrap_or_default().to_string(),
        volume: percent(&d["volume"]),
        muted: d["mute"].as_bool().unwrap_or(false),
    })
}

fn set_raw(mic: bool, dev: Option<&str>, value: &str) -> Result<()> {
    let d = find(mic, dev)?;
    let name = d["name"].as_str().unwrap_or_default();
    sys::run("pactl", &[if mic { "set-source-volume" } else { "set-sink-volume" }, name, value])?;
    Ok(())
}

pub fn set(mic: bool, dev: Option<&str>, pct: f32) -> Result<()> {
    set_raw(mic, dev, &format!("{}%", pct.clamp(0.0, 100.0).round()))
}

/// Relative change, clamped to 0-100 % (pactl alone would go past 100).
pub fn change(mic: bool, dev: Option<&str>, delta: f32) -> Result<f32> {
    let now = get(mic, dev)?.volume;
    let t = (now + delta).clamp(0.0, 100.0);
    set(mic, dev, t)?;
    Ok(t)
}

pub fn mute(mic: bool, dev: Option<&str>, t: Toggle) -> Result<bool> {
    let cur = get(mic, dev)?.muted;
    let on = t.apply(cur);
    let d = find(mic, dev)?;
    sys::run("pactl", &[if mic { "set-source-mute" } else { "set-sink-mute" }, d["name"].as_str().unwrap_or_default(), if on { "1" } else { "0" }])?;
    Ok(on)
}

pub fn devices() -> Result<Vec<DeviceInfo>> {
    let mut out = Vec::new();
    for mic in [false, true] {
        let def = default_name(mic).unwrap_or_default();
        for d in list(mic)? {
            let name = d["name"].as_str().unwrap_or_default().to_string();
            out.push(DeviceInfo {
                kind: if mic { "recording" } else { "playback" },
                name: d["description"].as_str().unwrap_or(&name).to_string(),
                default: name == def,
                id: name,
            });
        }
    }
    Ok(out)
}

pub fn set_default(mic: bool, q: &str) -> Result<String> {
    let d = find(mic, Some(q))?;
    sys::run("pactl", &[if mic { "set-default-source" } else { "set-default-sink" }, d["name"].as_str().unwrap_or_default()])?;
    Ok(d["description"].as_str().unwrap_or_default().to_string())
}

pub fn sessions(mic: bool) -> Result<Vec<AppSession>> {
    let items = sys::json("pactl", &["-f", "json", "list", if mic { "source-outputs" } else { "sink-inputs" }])?;
    let devs: Vec<Value> = list(mic).unwrap_or_default();
    // PipeWire keeps the process id / binary on the owning client, not on the stream
    let clients = sys::json("pactl", &["-f", "json", "list", "clients"]).unwrap_or(Value::Null);
    // (the stream's "client" is a string, the client's "index" a number: compare as text)
    let txt = |v: &Value| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
    let client = |idx: &Value| clients.as_array().and_then(|a| a.iter().find(|c| txt(&c["index"]) == txt(idx))).map(|c| c["properties"].clone()).unwrap_or(Value::Null);
    let dev_name = |idx: &Value| devs.iter().find(|d| d["index"] == *idx).and_then(|d| d["description"].as_str()).unwrap_or("").to_string();
    Ok(items
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|s| {
            let p = &s["properties"];
            let c = client(&s["client"]);
            let prop = |k: &str| p[k].as_str().or(c[k].as_str()).map(str::to_string);
            AppSession {
                pid: prop("application.process.id").and_then(|x| x.parse().ok()).unwrap_or(0),
                process: prop("application.process.binary").or(prop("application.name")).unwrap_or_else(|| "?".into()),
                device: dev_name(if mic { &s["source"] } else { &s["sink"] }),
                volume: percent(&s["volume"]),
                muted: s["mute"].as_bool().unwrap_or(false),
                index: s["index"].as_u64().unwrap_or(0),
            }
        })
        .collect())
}

pub enum AppOp {
    Set(f32),
    Change(f32),
    Mute(Toggle),
}

/// Per-app volume: process name (with or without path), pid, or application name.
pub fn app(mic: bool, target: &str, op: AppOp) -> Result<()> {
    let t = target.to_lowercase();
    let hits: Vec<AppSession> = sessions(mic)?
        .into_iter()
        .filter(|s| s.pid.to_string() == t || s.process.to_lowercase() == t || s.process.to_lowercase().trim_end_matches(".exe") == t)
        .collect();
    if hits.is_empty() {
        bail!("no app '{target}' is playing audio right now (see `ncmd vol apps`)");
    }
    let (vol_cmd, mute_cmd) = if mic { ("set-source-output-volume", "set-source-output-mute") } else { ("set-sink-input-volume", "set-sink-input-mute") };
    for s in hits {
        let idx = s.index.to_string();
        match op {
            AppOp::Set(p) => sys::run("pactl", &[vol_cmd, &idx, &format!("{}%", p.clamp(0.0, 100.0).round())])?,
            AppOp::Change(d) => sys::run("pactl", &[vol_cmd, &idx, &format!("{}%", (s.volume + d).clamp(0.0, 100.0).round())])?,
            AppOp::Mute(m) => sys::run("pactl", &[mute_cmd, &idx, if m.apply(s.muted) { "1" } else { "0" }])?,
        };
    }
    Ok(())
}
