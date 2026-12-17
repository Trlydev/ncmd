//! Dark mode, wallpaper and Bluetooth on Linux.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use super::sys;
use super::wm::{Wm, detect};
use crate::cli::types::Fit;
use crate::util::Toggle;

fn running(name: &str) -> bool {
    std::fs::read_dir("/proc").is_ok_and(|rd| rd.flatten().any(|e| std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == name)))
}

// ------------------------------------------------------------------ dark mode

/// The freedesktop "prefer dark" setting that GTK 4 / libadwaita apps, Firefox, Chromium and the
/// desktop portal follow (via gsettings); KDE colour schemes on Plasma.
pub fn dark_mode(state: Option<Toggle>) -> Result<String> {
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_uppercase().contains("KDE")) && sys::have("plasma-apply-colorscheme");
    if kde {
        let cur = sys::run("kreadconfig6", &["--key", "ColorScheme", "--group", "General"]).or_else(|_| sys::run("kreadconfig5", &["--key", "ColorScheme", "--group", "General"])).unwrap_or_default();
        let dark = cur.to_lowercase().contains("dark");
        let Some(st) = state else { return Ok(format!("dark mode is {} ({})", if dark { "on" } else { "off" }, cur.trim())) };
        let want = st.apply(dark);
        sys::run("plasma-apply-colorscheme", &[if want { "BreezeDark" } else { "BreezeLight" }])?;
        return Ok(format!("dark mode {}", if want { "on" } else { "off" }));
    }
    if !sys::have("gsettings") {
        bail!("`gsettings` is not installed ({})", sys::package_hint("gsettings"));
    }
    let cur = sys::run("gsettings", &["get", "org.gnome.desktop.interface", "color-scheme"])?;
    let dark = cur.contains("dark");
    let Some(st) = state else { return Ok(format!("dark mode is {}", if dark { "on" } else { "off" })) };
    let want = st.apply(dark);
    sys::run("gsettings", &["set", "org.gnome.desktop.interface", "color-scheme", if want { "prefer-dark" } else { "default" }])?;
    // GTK 3 apps only follow the theme name: switch Adwaita <-> Adwaita-dark, leave other themes alone
    if let Ok(t) = sys::run("gsettings", &["get", "org.gnome.desktop.interface", "gtk-theme"]) {
        let t = t.trim().trim_matches('\'');
        if t == "Adwaita" || t == "Adwaita-dark" {
            let _ = sys::run("gsettings", &["set", "org.gnome.desktop.interface", "gtk-theme", if want { "Adwaita-dark" } else { "Adwaita" }]);
        }
    }
    Ok(format!("dark mode {}", if want { "on" } else { "off" }))
}

// ------------------------------------------------------------------ wallpaper

fn pid_file() -> PathBuf {
    PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into())).join("ncmd-wallpaper.pid")
}

fn state_file() -> Result<PathBuf> {
    Ok(ncmd_client::config_dir()?.join("wallpaper"))
}

/// Run swaybg for the wallpaper (any wlroots desktop: Hyprland, sway, niri …), replacing ours.
fn swaybg(path: &str, fit: Fit) -> Result<()> {
    use std::os::unix::process::CommandExt;
    if let Some(pid) = std::fs::read_to_string(pid_file()).ok().and_then(|s| s.trim().parse::<i32>().ok())
        && std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "swaybg")
    {
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let mode = match fit {
        Fit::Fill | Fit::Span => "fill",
        Fit::Fit => "fit",
        Fit::Stretch => "stretch",
        Fit::Center => "center",
        Fit::Tile => "tile",
    };
    let mut c = Command::new("swaybg");
    c.args(["-i", path, "-m", mode]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = c.spawn().map_err(|_| anyhow::anyhow!("no wallpaper tool found — install swaybg (or run hyprpaper / swww)"))?;
    std::fs::write(pid_file(), child.id().to_string())?;
    std::thread::spawn(move || drop(child));
    Ok(())
}

pub fn wallpaper(image: Option<&str>, fit: Fit, monitor: Option<usize>) -> Result<String> {
    let Some(img) = image else {
        let saved = state_file().ok().and_then(|p| std::fs::read_to_string(p).ok());
        let gnome = sys::run("gsettings", &["get", "org.gnome.desktop.background", "picture-uri"]).ok().map(|s| s.trim().trim_matches('\'').trim_start_matches("file://").to_string());
        return Ok(saved.or(gnome).filter(|s| !s.is_empty()).unwrap_or_else(|| "(not set by ncmd)".into()));
    };
    let path = std::path::absolute(img)?;
    if !path.is_file() {
        bail!("{}: no such image", path.display());
    }
    let p = path.display().to_string();
    let output = match monitor {
        Some(i) => Some(super::wm::monitors()?.into_iter().find(|m| m.index == i).with_context(|| format!("no monitor {i}"))?.device),
        None => None,
    };
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_uppercase();
    if desktop.contains("GNOME") {
        let uri = format!("file://{p}");
        sys::run("gsettings", &["set", "org.gnome.desktop.background", "picture-uri", &uri])?;
        let _ = sys::run("gsettings", &["set", "org.gnome.desktop.background", "picture-uri-dark", &uri]);
        let opt = match fit {
            Fit::Fill | Fit::Span => "zoom",
            Fit::Fit => "scaled",
            Fit::Stretch => "stretched",
            Fit::Center => "centered",
            Fit::Tile => "wallpaper",
        };
        let _ = sys::run("gsettings", &["set", "org.gnome.desktop.background", "picture-options", opt]);
    } else if desktop.contains("KDE") && sys::have("plasma-apply-wallpaperimage") {
        sys::run("plasma-apply-wallpaperimage", &[&p])?;
    } else if running("swww-daemon") {
        let mut a = vec!["img", p.as_str()];
        if let Some(o) = &output {
            a.extend(["-o", o.as_str()]);
        }
        sys::run("swww", &a)?;
    } else if detect() == Wm::Hyprland && running("hyprpaper") {
        sys::run("hyprctl", &["hyprpaper", "preload", &p])?;
        sys::run("hyprctl", &["hyprpaper", "wallpaper", &format!("{},{p}", output.clone().unwrap_or_default())])?;
    } else if detect() == Wm::Sway {
        let mode = match fit {
            Fit::Fill | Fit::Span => "fill",
            Fit::Fit => "fit",
            Fit::Stretch => "stretch",
            Fit::Center => "center",
            Fit::Tile => "tile",
        };
        let out = output.clone().unwrap_or_else(|| "*".into());
        sys::run("swaymsg", &["output", &out, "bg", &p, mode])?;
    } else if detect() == Wm::X11 {
        if sys::have("feh") {
            let f = match fit {
                Fit::Fill | Fit::Span => "--bg-fill",
                Fit::Fit => "--bg-max",
                Fit::Stretch => "--bg-scale",
                Fit::Center => "--bg-center",
                Fit::Tile => "--bg-tile",
            };
            sys::run("feh", &["--no-fehbg", f, &p])?;
        } else if sys::have("xwallpaper") {
            sys::run("xwallpaper", &["--zoom", &p])?;
        } else {
            bail!("install feh or xwallpaper to set the X11 wallpaper");
        }
    } else {
        if output.is_some() {
            bail!("--monitor needs swww or hyprpaper here; swaybg sets every monitor");
        }
        swaybg(&p, fit)?;
    }
    if let Ok(f) = state_file() {
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        let _ = std::fs::write(f, &p);
    }
    Ok(format!("wallpaper set{}", monitor.map(|i| format!(" on monitor {i}")).unwrap_or_default()))
}

// ------------------------------------------------------------------ bluetooth

/// bluetoothctl waits forever for a missing bluetoothd: give it a few seconds.
fn btctl(args: &[&str]) -> Result<String> {
    let mut c = Command::new("bluetoothctl").args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("run bluetoothctl")?;
    let t = std::time::Instant::now();
    loop {
        if c.try_wait()?.is_some() {
            break;
        }
        if t.elapsed() > std::time::Duration::from_secs(6) {
            let _ = c.kill();
            let _ = c.wait();
            bail!("bluetoothctl didn't answer (is the bluetooth service running? sudo systemctl enable --now bluetooth)");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut c.stdout.take().unwrap(), &mut out)?;
    Ok(out)
}

pub fn bluetooth(state: Option<Toggle>) -> Result<String> {
    if !sys::have("bluetoothctl") {
        bail!("`bluetoothctl` is not installed ({})", sys::package_hint("bluetoothctl"));
    }
    if !Command::new("systemctl").args(["is-active", "--quiet", "bluetooth"]).status().is_ok_and(|s| s.success()) {
        bail!("the bluetooth service isn't running (sudo systemctl enable --now bluetooth), or this PC has no Bluetooth");
    }
    let text = btctl(&["show"])?;
    if text.trim().is_empty() || text.contains("No default controller") {
        bail!("no Bluetooth adapter found (or the bluetooth service isn't running: systemctl start bluetooth)");
    }
    let on = text.lines().any(|l| l.trim() == "Powered: yes");
    let Some(st) = state else { return Ok(format!("bluetooth is {}", if on { "on" } else { "off" })) };
    let want = st.apply(on);
    if want && sys::have("rfkill") {
        let _ = sys::run("rfkill", &["unblock", "bluetooth"]); // a soft block keeps power on from working
    }
    let out = btctl(&["power", if want { "on" } else { "off" }])?;
    if !out.contains("succeeded") {
        bail!("bluetoothctl: {}", out.lines().last().unwrap_or("failed").trim());
    }
    Ok(format!("bluetooth {}", if want { "on" } else { "off" }))
}
