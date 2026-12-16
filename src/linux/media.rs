//! `ncmd media …` on Linux: MPRIS over D-Bus (Spotify, browsers, mpv, VLC …). Same output as Windows.

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;

use super::sys;

const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

fn players() -> Result<Vec<String>> {
    let v = sys::dbus("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ListNames", "", &[])?;
    Ok(v["data"][0]
        .as_array()
        .map(|a| a.iter().filter_map(|n| n.as_str()).filter(|n| n.starts_with("org.mpris.MediaPlayer2.")).map(str::to_string).collect())
        .unwrap_or_default())
}

fn identity(bus: &str) -> String {
    sys::dbus_prop(bus, PATH, "org.mpris.MediaPlayer2", "Identity")
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| bus.trim_start_matches("org.mpris.MediaPlayer2.").split('.').next().unwrap_or(bus).to_string())
}

fn status(bus: &str) -> &'static str {
    match sys::dbus_prop(bus, PATH, PLAYER, "PlaybackStatus").ok().as_ref().and_then(Value::as_str) {
        Some("Playing") => "playing",
        Some("Paused") => "paused",
        Some("Stopped") => "stopped",
        _ => "unknown",
    }
}

/// The player for `app` (part of its name), else a playing one, else the first.
fn pick(app: Option<&str>) -> Result<String> {
    let all = players()?;
    if all.is_empty() {
        bail!("nothing is playing (no app is reporting media)");
    }
    if let Some(a) = app {
        let a = a.to_lowercase();
        return all
            .into_iter()
            .find(|b| b.to_lowercase().contains(&a) || identity(b).to_lowercase().contains(&a))
            .with_context(|| format!("no media app matching '{a}' (see `ncmd media list`)"));
    }
    Ok(all.iter().find(|b| status(b) == "playing").cloned().unwrap_or_else(|| all[0].clone()))
}

#[derive(Copy, Clone)]
pub enum Action {
    Play,
    Pause,
    Toggle,
    Next,
    Prev,
    Stop,
}

pub fn control(app: Option<&str>, a: Action) -> Result<String> {
    let bus = pick(app)?;
    let m = match a {
        Action::Play => "Play",
        Action::Pause => "Pause",
        Action::Toggle => "PlayPause",
        Action::Next => "Next",
        Action::Prev => "Previous",
        Action::Stop => "Stop",
    };
    sys::dbus(&bus, PATH, PLAYER, m, "", &[])?;
    Ok(identity(&bus))
}

#[derive(Serialize)]
pub struct Info {
    pub app: String,
    pub app_id: String,
    pub status: &'static str,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub position_s: f64,
    pub duration_s: f64,
}

fn info_of(bus: &str) -> Info {
    let md = sys::dbus_prop(bus, PATH, PLAYER, "Metadata").unwrap_or(Value::Null);
    let s = |k: &str| -> String {
        let d = &md[k]["data"];
        d.as_str().map(str::to_string).or_else(|| d.as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))).unwrap_or_default()
    };
    let us = |v: &Value| v.as_i64().or_else(|| v.as_u64().map(|x| x as i64)).unwrap_or(0) as f64 / 1e6;
    Info {
        app: identity(bus),
        app_id: bus.to_string(),
        status: status(bus),
        title: s("xesam:title"),
        artist: s("xesam:artist"),
        album: s("xesam:album"),
        position_s: sys::dbus_prop(bus, PATH, PLAYER, "Position").map(|v| us(&v)).unwrap_or(0.0),
        duration_s: us(&md["mpris:length"]["data"]),
    }
}

pub fn info(app: Option<&str>) -> Result<Info> {
    Ok(info_of(&pick(app)?))
}

pub fn list() -> Result<Vec<Info>> {
    Ok(players()?.iter().map(|b| info_of(b)).collect())
}
