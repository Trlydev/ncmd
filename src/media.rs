//! `ncmd media …` — control whatever is playing via the Windows "now playing" system
//! (GlobalSystemMediaTransportControls): Spotify, browsers, Media Player, VLC, games …

use anyhow::{Context, Result, bail};
use serde::Serialize;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};

fn manager() -> Result<Manager> {
    Manager::RequestAsync()?.get().context("Windows media controls are not available")
}

fn sessions(m: &Manager) -> Result<Vec<Session>> {
    let v = m.GetSessions()?;
    Ok((0..v.Size()?).filter_map(|i| v.GetAt(i).ok()).collect())
}

/// "Spotify.exe" / "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic" -> "spotify" / "zunemusic"
fn app_name(s: &Session) -> String {
    let id = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
    let base = id.rsplit('!').next().unwrap_or(&id);
    let base = base.rsplit('.').find(|p| !p.eq_ignore_ascii_case("exe")).unwrap_or(base);
    // friendly names for apps whose ids say little
    match base.to_lowercase().as_str() {
        "zunemusic" | "zunevideo" => "Media Player".into(),
        "msedge" => "Edge".into(),
        "chrome" => "Chrome".into(),
        "spotify" => "Spotify".into(),
        "308046b0af4a39cb" | "firefox" => "Firefox".into(),
        _ => base.to_string(),
    }
}

fn status_name(s: &Session) -> &'static str {
    match s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()) {
        Ok(Status::Playing) => "playing",
        Ok(Status::Paused) => "paused",
        Ok(Status::Stopped) => "stopped",
        Ok(Status::Changing) => "changing",
        Ok(Status::Opened) => "opened",
        _ => "unknown",
    }
}

/// The session for `app` (substring of the app id), else the one Windows considers current,
/// else the first playing one.
fn pick(m: &Manager, app: Option<&str>) -> Result<Session> {
    let all = sessions(m)?;
    if all.is_empty() {
        bail!("nothing is playing (no app is reporting media to Windows)");
    }
    if let Some(a) = app {
        let a = a.to_lowercase();
        return all
            .into_iter()
            .find(|s| {
                s.SourceAppUserModelId().is_ok_and(|id| id.to_string().to_lowercase().contains(&a))
                    || app_name(s).to_lowercase().contains(&a)
            })
            .with_context(|| format!("no media app matching '{a}' (see `ncmd media list`)"));
    }
    if let Ok(cur) = m.GetCurrentSession() {
        return Ok(cur);
    }
    Ok(all.iter().find(|s| status_name(s) == "playing").cloned().unwrap_or_else(|| all[0].clone()))
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Action {
    Play,
    Pause,
    Toggle,
    Next,
    Prev,
    Stop,
}

pub fn control(app: Option<&str>, a: Action) -> Result<String> {
    let m = manager()?;
    let s = pick(&m, app)?;
    let ok = match a {
        Action::Play => s.TryPlayAsync()?.get()?,
        Action::Pause => s.TryPauseAsync()?.get()?,
        Action::Toggle => s.TryTogglePlayPauseAsync()?.get()?,
        Action::Next => s.TrySkipNextAsync()?.get()?,
        Action::Prev => s.TrySkipPreviousAsync()?.get()?,
        Action::Stop => s.TryStopAsync()?.get()?,
    };
    if !ok {
        bail!("{} ignored the request (it may not support it right now)", app_name(&s));
    }
    Ok(app_name(&s))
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

fn info_of(s: &Session) -> Info {
    let props = s.TryGetMediaPropertiesAsync().and_then(|op| op.get()).ok();
    let txt = |f: &dyn Fn(&windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties) -> windows::core::Result<windows::core::HSTRING>| {
        props.as_ref().and_then(|p| f(p).ok()).map(|h| h.to_string()).unwrap_or_default()
    };
    let tl = s.GetTimelineProperties().ok();
    // TimeSpan is in 100 ns units
    let secs = |t: Option<windows::Foundation::TimeSpan>| t.map_or(0.0, |t| t.Duration as f64 / 1e7);
    Info {
        app: app_name(s),
        app_id: s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default(),
        status: status_name(s),
        title: txt(&|p| p.Title()),
        artist: txt(&|p| p.Artist()),
        album: txt(&|p| p.AlbumTitle()),
        position_s: secs(tl.as_ref().and_then(|t| t.Position().ok())),
        duration_s: secs(tl.as_ref().and_then(|t| t.EndTime().ok())),
    }
}

pub fn info(app: Option<&str>) -> Result<Info> {
    let m = manager()?;
    Ok(info_of(&pick(&m, app)?))
}

pub fn list() -> Result<Vec<Info>> {
    let m = manager()?;
    Ok(sessions(&m)?.iter().map(info_of).collect())
}

pub fn fmt_time(s: f64) -> String {
    let s = s.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}
