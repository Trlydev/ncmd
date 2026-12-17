//! Desktop helpers on Linux: clipboard, notifications, dialogs, speech, sounds, screenshots.

use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use super::sys;
use crate::cli::types::{Buttons, Icon, SysSound};

fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

// ------------------------------------------------------------------ clipboard

pub fn clip_get() -> Result<String> {
    if wayland() {
        // --no-newline: give back exactly what was copied; empty clipboard = exit 1 → ""
        Ok(Command::new("wl-paste").args(["--no-newline", "--type", "text"]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).map_err(|_| anyhow::anyhow!("`wl-paste` is not installed (install wl-clipboard)"))?)
    } else {
        sys::run("xclip", &["-selection", "clipboard", "-o"])
    }
}

fn pipe_to(prog: &str, args: &[&str], data: &[u8]) -> Result<()> {
    let mut c = Command::new(prog)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| anyhow::anyhow!("`{prog}` is not installed ({})", sys::package_hint(prog)))?;
    c.stdin.take().unwrap().write_all(data)?;
    // wl-copy / xclip keep a process around that serves the clipboard; don't wait for it
    std::thread::sleep(std::time::Duration::from_millis(50));
    Ok(())
}

pub fn clip_set(text: &str) -> Result<()> {
    if wayland() { pipe_to("wl-copy", &[], text.as_bytes()) } else { pipe_to("xclip", &["-selection", "clipboard", "-i"], text.as_bytes()) }
}

pub fn clip_image(png: &[u8]) -> Result<()> {
    if wayland() { pipe_to("wl-copy", &["--type", "image/png"], png) } else { pipe_to("xclip", &["-selection", "clipboard", "-t", "image/png", "-i"], png) }
}

pub fn clip_clear() -> Result<()> {
    if wayland() {
        sys::run("wl-copy", &["--clear"])?;
    } else {
        pipe_to("xclip", &["-selection", "clipboard", "-i"], b"")?;
    }
    Ok(())
}

// ------------------------------------------------------------------ notifications

pub fn notify(title: &str, text: &str, icon: Icon, timeout_ms: u64) -> Result<()> {
    let icon_name = match icon {
        Icon::None => "",
        Icon::Info => "dialog-information",
        Icon::Warning => "dialog-warning",
        Icon::Error => "dialog-error",
        Icon::Question => "dialog-question",
    };
    let t = timeout_ms.min(i32::MAX as u64).to_string();
    sys::dbus(
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        "susssasa{sv}i",
        &["ncmd", "0", icon_name, title, text, "0", "0", &t],
    )
    .map_err(|e| anyhow::anyhow!("no notification service answered ({e:#}) — is a notification daemon (mako, dunst, your desktop's) running?"))?;
    Ok(())
}

// ------------------------------------------------------------------ dialogs

/// Message box via zenity (or kdialog). Returns (button name, Windows-compatible exit code):
/// ok 1, cancel 2, abort 3, retry 4, ignore 5, yes 6, no 7.
pub fn msgbox(text: &str, title: &str, icon: Icon, buttons: Buttons) -> Result<(&'static str, i32)> {
    if sys::have("zenity") {
        let kind = match (buttons, icon) {
            (Buttons::Ok, Icon::Warning) => "--warning",
            (Buttons::Ok, Icon::Error) => "--error",
            (Buttons::Ok, _) => "--info",
            _ => "--question",
        };
        let mut a: Vec<String> = vec![kind.into(), format!("--title={title}"), format!("--text={text}"), "--no-markup".into()];
        let (yes, no, extra): (&str, &str, Option<&str>) = match buttons {
            Buttons::Ok => ("OK", "", None),
            Buttons::OkCancel => ("OK", "Cancel", None),
            Buttons::YesNo => ("Yes", "No", None),
            Buttons::YesNoCancel => ("Yes", "No", Some("Cancel")),
            Buttons::RetryCancel => ("Retry", "Cancel", None),
            Buttons::AbortRetryIgnore => ("Retry", "Abort", Some("Ignore")),
        };
        if kind == "--question" {
            a.push(format!("--ok-label={yes}"));
            a.push(format!("--cancel-label={no}"));
            if let Some(x) = extra {
                a.push(format!("--extra-button={x}"));
            }
        }
        let o = Command::new("zenity").args(&a).stderr(Stdio::null()).output()?;
        let printed = String::from_utf8_lossy(&o.stdout).trim().to_string();
        let ok = o.status.code() == Some(0);
        return Ok(match (buttons, ok, printed.as_str()) {
            (_, _, "Cancel") => ("cancel", 2),
            (_, _, "Ignore") => ("ignore", 5),
            (Buttons::Ok, _, _) => ("ok", 1),
            (Buttons::OkCancel, true, _) => ("ok", 1),
            (Buttons::YesNo | Buttons::YesNoCancel, true, _) => ("yes", 6),
            (Buttons::YesNo | Buttons::YesNoCancel, false, _) => ("no", 7),
            (Buttons::RetryCancel | Buttons::AbortRetryIgnore, true, _) => ("retry", 4),
            (Buttons::AbortRetryIgnore, false, _) => ("abort", 3),
            _ => ("cancel", 2),
        });
    }
    if sys::have("kdialog") {
        let flag = match buttons {
            Buttons::Ok => if matches!(icon, Icon::Error) { "--error" } else if matches!(icon, Icon::Warning) { "--sorry" } else { "--msgbox" },
            Buttons::YesNoCancel => "--yesnocancel",
            _ => "--yesno",
        };
        let st = Command::new("kdialog").args(["--title", title, flag, text]).status()?;
        return Ok(match (buttons, st.code()) {
            (Buttons::Ok, _) => ("ok", 1),
            (_, Some(0)) => if matches!(buttons, Buttons::OkCancel) { ("ok", 1) } else { ("yes", 6) },
            (_, Some(1)) => if matches!(buttons, Buttons::OkCancel) { ("cancel", 2) } else { ("no", 7) },
            _ => ("cancel", 2),
        });
    }
    bail!("no dialog tool found — install zenity (or kdialog)")
}

// ------------------------------------------------------------------ speech & sound

pub fn speak(text: &str, rate: i32, volume: u16) -> Result<()> {
    if sys::have("spd-say") {
        sys::run("spd-say", &["-w", "-r", &(rate.clamp(-10, 10) * 10).to_string(), "-i", &((volume.min(100) as i32) * 2 - 100).to_string(), text])?;
    } else if sys::have("espeak-ng") {
        sys::run("espeak-ng", &["-s", &(175 + rate.clamp(-10, 10) * 15).to_string(), "-a", &(volume.min(100) * 2).to_string(), text])?;
    } else {
        bail!("no speech engine found — install speech-dispatcher (spd-say) or espeak-ng");
    }
    Ok(())
}

/// A sine tone as a WAV file in memory.
fn tone_wav(freq: u32, ms: u32) -> Vec<u8> {
    let rate = 44_100u32;
    let n = (rate as u64 * ms as u64 / 1000) as u32;
    let mut v = Vec::with_capacity(44 + n as usize * 2);
    let data_len = n * 2;
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes()); // PCM
    v.extend_from_slice(&1u16.to_le_bytes()); // mono
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * 2).to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..n {
        let t = i as f64 / rate as f64;
        // short fade in/out against clicks
        let edge = ((i.min(n - i)) as f64 / (rate as f64 * 0.005)).min(1.0);
        let s = (t * freq as f64 * std::f64::consts::TAU).sin() * 0.3 * edge;
        v.extend_from_slice(&((s * i16::MAX as f64) as i16).to_le_bytes());
    }
    v
}

fn player() -> Result<&'static str> {
    ["pw-play", "paplay"].into_iter().find(|p| sys::have(p)).context("no audio player found (pw-play from PipeWire, or paplay)")
}

pub fn beep(freq: u32, ms: u32) -> Result<()> {
    let f = std::env::temp_dir().join(format!("ncmd-beep-{}.wav", std::process::id()));
    std::fs::write(&f, tone_wav(freq.clamp(37, 20_000), ms.min(10_000)))?;
    let r = sys::run(player()?, &[&f.display().to_string()]);
    let _ = std::fs::remove_file(&f);
    r.map(|_| ())
}

/// The desktop's sound theme (freedesktop); falls back to a tone.
pub fn sys_sound(s: SysSound) -> Result<()> {
    let name = match s {
        SysSound::Default => "bell",
        SysSound::Info => "dialog-information",
        SysSound::Warning => "dialog-warning",
        SysSound::Error => "dialog-error",
        SysSound::Question => "dialog-question",
    };
    for base in ["/usr/share/sounds/freedesktop/stereo", "/usr/share/sounds/ocean/stereo"] {
        for ext in ["oga", "ogg", "wav"] {
            let f = format!("{base}/{name}.{ext}");
            if std::path::Path::new(&f).is_file() {
                sys::run(player()?, &[&f])?;
                return Ok(());
            }
        }
    }
    beep(if matches!(s, SysSound::Error) { 440 } else { 880 }, 150)
}

pub struct Play<'a> {
    pub file: &'a str,
    pub volume: Option<u32>,
    pub for_ms: Option<u64>,
    pub repeat: bool,
}

/// Play an audio file (wav, ogg, flac, mp3 … whatever PipeWire's player or mpv can open).
pub fn play(p: &Play) -> Result<()> {
    let path = std::path::absolute(p.file)?;
    if !path.is_file() {
        bail!("{}: no such file", path.display());
    }
    let start = std::time::Instant::now();
    loop {
        let mut c = if sys::have("pw-play") {
            let mut c = Command::new("pw-play");
            if let Some(v) = p.volume {
                c.arg(format!("--volume={:.2}", v.min(100) as f32 / 100.0));
            }
            c
        } else if sys::have("mpv") {
            let mut c = Command::new("mpv");
            c.args(["--no-video", "--really-quiet"]);
            if let Some(v) = p.volume {
                c.arg(format!("--volume={}", v.min(100)));
            }
            c
        } else {
            Command::new(player()?)
        };
        let mut child = c.arg(&path).stdin(Stdio::null()).spawn()?;
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if p.for_ms.is_some_and(|ms| start.elapsed().as_millis() as u64 >= ms) {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        if !p.repeat {
            return Ok(());
        }
    }
}

// ------------------------------------------------------------------ screen

/// PNG of the whole screen, or a region (x, y, w, h). Wayland via grim (wlroots, Hyprland, niri).
/// What to capture.
pub enum Area<'a> {
    All,
    Region(i32, i32, i32, i32),
    /// A monitor by output name (exact pixels even with scaling).
    Output(&'a str),
}

/// A PNG of the screen: grim on wlroots Wayland (Hyprland, sway, niri …), maim or ImageMagick on X11.
pub fn capture_png_area(area: Area) -> Result<Vec<u8>> {
    let run = |prog: &str, a: &[String]| -> Result<Vec<u8>> {
        let o = Command::new(prog).args(a).output().map_err(|_| anyhow::anyhow!("`{prog}` is not installed ({})", super::sys::package_hint(prog)))?;
        if !o.status.success() || o.stdout.is_empty() {
            bail!("{prog} failed: {} (this desktop may not allow screenshots this way)", String::from_utf8_lossy(&o.stderr).trim());
        }
        Ok(o.stdout)
    };
    if wayland() {
        let mut a: Vec<String> = Vec::new();
        match area {
            Area::All => {}
            Area::Region(x, y, w, h) => a.extend(["-g".into(), format!("{x},{y} {w}x{h}")]),
            Area::Output(o) => a.extend(["-o".into(), o.to_string()]),
        }
        a.extend(["-t".into(), "png".into(), "-".into()]);
        return run("grim", &a);
    }
    // X11: monitors are regions of the one root window
    let region = match area {
        Area::All => None,
        Area::Region(x, y, w, h) => Some((x, y, w, h)),
        Area::Output(o) => {
            let m = super::wm::monitors()?.into_iter().find(|m| m.device == o).context("no such monitor")?;
            Some((m.x, m.y, m.width, m.height))
        }
    };
    if super::sys::have("maim") {
        let mut a: Vec<String> = vec!["-f".into(), "png".into()];
        if let Some((x, y, w, h)) = region {
            a.extend(["-g".into(), format!("{w}x{h}+{x}+{y}")]);
        }
        return run("maim", &a);
    }
    let mut a: Vec<String> = vec!["-window".into(), "root".into()];
    if let Some((x, y, w, h)) = region {
        a.extend(["-crop".into(), format!("{w}x{h}+{x}+{y}")]);
    }
    a.push("png:-".into());
    run("import", &a).map_err(|e| anyhow::anyhow!("{e:#} — install maim or imagemagick for X11 screenshots"))
}

pub fn capture_png(region: Option<(i32, i32, i32, i32)>) -> Result<Vec<u8>> {
    capture_png_area(match region {
        Some((x, y, w, h)) => Area::Region(x, y, w, h),
        None => Area::All,
    })
}

pub fn get_pixel(x: i32, y: i32) -> Result<(u8, u8, u8)> {
    let png = capture_png(Some((x, y, 1, 1)))?;
    let dec = png::Decoder::new(std::io::Cursor::new(png));
    let mut r = dec.read_info()?;
    let mut buf = vec![0u8; r.output_buffer_size()];
    let info = r.next_frame(&mut buf)?;
    let px = &buf[..info.line_size];
    Ok(match info.color_type {
        png::ColorType::Rgb | png::ColorType::Rgba => (px[0], px[1], px[2]),
        png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha => (px[0], px[0], px[0]),
        _ => bail!("unexpected screenshot format"),
    })
}
