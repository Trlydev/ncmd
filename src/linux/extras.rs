//! Linux-only conveniences: do-not-disturb, night light, removable drives.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::sys;
use crate::util::Toggle;

fn running(name: &str) -> bool {
    std::fs::read_dir("/proc").is_ok_and(|rd| rd.flatten().any(|e| std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == name)))
}

// ------------------------------------------------------------------ do not disturb

const MAKO_MODE: &str = "\n# added by `ncmd dnd`: hide notifications while do-not-disturb is on\n[mode=do-not-disturb]\ninvisible=1\n";

/// mako has no do-not-disturb until its config defines the mode: add it once.
fn mako_mode_ready() -> Result<Option<String>> {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"));
    let p = base.join("mako").join("config");
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    if text.contains("[mode=do-not-disturb]") {
        return Ok(None);
    }
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(&p, format!("{text}{MAKO_MODE}")).with_context(|| format!("write {}", p.display()))?;
    let _ = sys::run("makoctl", &["reload"]);
    Ok(Some(format!("added a do-not-disturb mode to {}", p.display())))
}

fn dnd_state() -> Result<(&'static str, bool)> {
    if running("mako") {
        return Ok(("mako", sys::run("makoctl", &["mode"])?.lines().any(|l| l.trim() == "do-not-disturb")));
    }
    if running("swaync") {
        return Ok(("swaync", sys::run("swaync-client", &["-D"])?.trim() == "true"));
    }
    if running("dunst") {
        return Ok(("dunst", sys::run("dunstctl", &["is-paused"])?.trim() == "true"));
    }
    if sys::have("gsettings") && running("gnome-shell") {
        return Ok(("GNOME", sys::run("gsettings", &["get", "org.gnome.desktop.notifications", "show-banners"])?.trim() == "false"));
    }
    bail!("no supported notification daemon is running (mako, swaync, dunst or GNOME)")
}

/// None = show the state. Returns a message.
pub fn dnd(state: Option<Toggle>) -> Result<String> {
    let (daemon, on) = dnd_state()?;
    let Some(st) = state else {
        return Ok(format!("do-not-disturb is {} ({daemon})", if on { "on" } else { "off" }));
    };
    let want = st.apply(on);
    let mut note = None;
    match daemon {
        "mako" => {
            if want {
                note = mako_mode_ready()?;
            }
            sys::run("makoctl", &["mode", if want { "-a" } else { "-r" }, "do-not-disturb"])?;
        }
        "swaync" => {
            sys::run("swaync-client", &[if want { "--dnd-on" } else { "--dnd-off" }])?;
        }
        "dunst" => {
            sys::run("dunstctl", &["set-paused", if want { "true" } else { "false" }])?;
        }
        _ => {
            sys::run("gsettings", &["set", "org.gnome.desktop.notifications", "show-banners", if want { "false" } else { "true" }])?;
        }
    }
    let msg = format!("do-not-disturb {} ({daemon})", if want { "on" } else { "off" });
    Ok(match note {
        Some(n) => format!("{msg} — {n}"),
        None => msg,
    })
}

// ------------------------------------------------------------------ night light

fn pid_file() -> PathBuf {
    PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into())).join("ncmd-night-light.pid")
}

/// Stop the night-light helper ncmd started earlier (not one the user runs themselves).
fn stop_ours() {
    if let Some(pid) = std::fs::read_to_string(pid_file()).ok().and_then(|s| s.trim().parse::<i32>().ok()) {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if matches!(comm.trim(), "hyprsunset" | "wlsunset") {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    let _ = std::fs::remove_file(pid_file());
}

fn spawn_ours(prog: &str, args: &[String]) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(prog);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = c.spawn().map_err(|_| anyhow::anyhow!("`{prog}` is not installed ({})", sys::package_hint(prog)))?;
    std::fs::write(pid_file(), child.id().to_string())?;
    // let it exit by itself later without leaving a zombie behind in our own process
    std::thread::spawn(move || drop(child));
    Ok(())
}

/// RGB multipliers for a colour temperature (Tanner Helland's approximation), 0..1.
fn rgb_for(kelvin: u32) -> (f64, f64, f64) {
    let t = kelvin as f64 / 100.0;
    let r = if t <= 66.0 { 255.0 } else { 329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2) };
    let g = if t <= 66.0 { 99.470_802_586_1 * t.ln() - 161.119_568_166_1 } else { 288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2) };
    let b = if t >= 66.0 { 255.0 } else if t <= 19.0 { 0.0 } else { 138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7 };
    let c = |v: f64| (v.clamp(0.0, 255.0) / 255.0).max(0.1);
    (c(r), c(g), c(b))
}

/// `value`: a colour temperature (1000-10000 K), "on" (= 4000) or "off".
pub fn night_light(value: &str) -> Result<String> {
    let kelvin = match value.to_lowercase().as_str() {
        "off" | "0" => None,
        "on" => Some(4000),
        v => {
            let k: u32 = v.trim_end_matches(['k', 'K']).parse().map_err(|_| anyhow::anyhow!("give a temperature like 4000 (warmer = lower), or on / off"))?;
            if !(1000..=10000).contains(&k) {
                bail!("use 1000 – 10000 K (6500 is neutral, 3000 very warm)");
            }
            Some(k)
        }
    };
    use super::wm::{Wm, detect};
    match detect() {
        Wm::Hyprland => {
            // a hyprsunset that's already running takes orders over hyprctl
            if running("hyprsunset") && !std::fs::metadata(pid_file()).is_ok() {
                let r = match kelvin {
                    Some(k) => sys::run("hyprctl", &["hyprsunset", "temperature", &k.to_string()]),
                    None => sys::run("hyprctl", &["hyprsunset", "identity"]),
                };
                r.context("hyprsunset is running but didn't take the command")?;
            } else {
                stop_ours();
                if let Some(k) = kelvin {
                    spawn_ours("hyprsunset", &["-t".into(), k.to_string()])?;
                }
            }
        }
        Wm::Sway | Wm::Niri => {
            stop_ours();
            if let Some(k) = kelvin {
                // night all day: sunset just after midnight, sunrise just before
                spawn_ours("wlsunset", &["-t".into(), k.to_string(), "-T".into(), (k + 1).to_string(), "-s".into(), "00:00".into(), "-S".into(), "23:59".into(), "-d".into(), "1".into()])?;
            }
        }
        Wm::X11 => {
            let (r, g, b) = kelvin.map_or((1.0, 1.0, 1.0), rgb_for);
            for m in super::wm::monitors()? {
                sys::run("xrandr", &["--output", &m.device, "--gamma", &format!("{r:.3}:{g:.3}:{b:.3}")])?;
            }
        }
        Wm::Other => bail!("night light here: use your desktop's own setting (GNOME / KDE Night Light)"),
    }
    Ok(match kelvin {
        Some(k) => format!("night light {k} K"),
        None => "night light off".into(),
    })
}

// ------------------------------------------------------------------ removable drives

#[derive(Serialize, Clone)]
pub struct Drive {
    pub device: String,
    pub label: String,
    pub size: String,
    pub fstype: String,
    pub mountpoint: String,
    /// the whole disk this partition is on (for eject)
    #[serde(skip)]
    pub disk: String,
}

pub fn drives() -> Result<Vec<Drive>> {
    let v = sys::json("lsblk", &["-J", "-o", "NAME,PATH,LABEL,SIZE,FSTYPE,MOUNTPOINT,RM,HOTPLUG,TYPE,TRAN"])?;
    let mut out = Vec::new();
    for disk in v["blockdevices"].as_array().into_iter().flatten() {
        // USB disks count even when they call themselves fixed (USB SSDs, some card readers)
        let removable = disk["rm"].as_bool() == Some(true) || disk["hotplug"].as_bool() == Some(true) || disk["tran"] == "usb";
        if !removable || disk["type"] != "disk" {
            continue;
        }
        let parts: Vec<&serde_json::Value> = disk["children"].as_array().map(|c| c.iter().collect()).unwrap_or_else(|| vec![disk]);
        for p in parts {
            if p["fstype"].is_null() {
                continue;
            }
            let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
            out.push(Drive { device: s("path"), label: s("label"), size: s("size"), fstype: s("fstype"), mountpoint: s("mountpoint"), disk: disk["path"].as_str().unwrap_or_default().to_string() });
        }
    }
    Ok(out)
}

/// By device (/dev/sdb1, sdb1), label, or nothing when there's only one.
fn pick(name: Option<&str>) -> Result<Drive> {
    let all = drives()?;
    if all.is_empty() {
        bail!("no USB / removable drive found");
    }
    let hits: Vec<Drive> = match name {
        None => all.clone(),
        Some(n) => {
            let n = n.to_lowercase();
            all.iter().filter(|d| d.device.to_lowercase() == n || d.device.trim_start_matches("/dev/").to_lowercase() == n || d.label.to_lowercase() == n).cloned().collect()
        }
    };
    match hits.as_slice() {
        [d] => Ok(d.clone()),
        [] => bail!("no drive '{}' — `ncmd drive list` shows them", name.unwrap_or_default()),
        _ => bail!("several drives: say which ({})", hits.iter().map(|d| if d.label.is_empty() { d.device.clone() } else { d.label.clone() }).collect::<Vec<_>>().join(", ")),
    }
}

fn udisks(args: &[&str]) -> Result<String> {
    if !sys::have("udisksctl") {
        bail!("`udisksctl` is not installed ({})", sys::package_hint("udisksctl"));
    }
    let mut a = args.to_vec();
    a.push("--no-user-interaction");
    sys::run("udisksctl", &a).map_err(|e| {
        if format!("{e:#}").contains("NotAuthorized") || format!("{e:#}").contains("Not authorized") {
            anyhow::anyhow!("not allowed from this login — drives can be managed from the desktop session: start the agent there (`ncmd agent start`) and ncmd uses it")
        } else {
            e
        }
    })
}

pub fn mount(name: Option<&str>) -> Result<String> {
    let d = pick(name)?;
    if !d.mountpoint.is_empty() {
        return Ok(format!("{} is already mounted at {}", d.device, d.mountpoint));
    }
    Ok(udisks(&["mount", "-b", &d.device])?.trim().trim_end_matches('.').to_string())
}

pub fn unmount(name: Option<&str>) -> Result<String> {
    let d = pick(name)?;
    if d.mountpoint.is_empty() {
        return Ok(format!("{} isn't mounted", d.device));
    }
    udisks(&["unmount", "-b", &d.device])?;
    Ok(format!("unmounted {}", d.device))
}

/// Unmount every partition of the drive, then power it off: safe to pull out.
pub fn eject(name: Option<&str>) -> Result<String> {
    let d = pick(name)?;
    for p in drives()?.into_iter().filter(|p| p.disk == d.disk && !p.mountpoint.is_empty()) {
        udisks(&["unmount", "-b", &p.device])?;
    }
    udisks(&["power-off", "-b", &d.disk])?;
    Ok(format!("{} can be removed now", if d.label.is_empty() { d.disk } else { d.label }))
}
