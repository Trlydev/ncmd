//! Power and session on Linux: systemd / logind (no root needed for the logged-in user).

use anyhow::{Result, bail};

use super::sys;

pub fn lock() -> Result<()> {
    sys::run("loginctl", &["lock-session"])?;
    Ok(())
}

/// Screen lockers ncmd recognizes (their process names).
const LOCKERS: &[&str] = &["hyprlock", "swaylock", "gtklock", "waylock", "i3lock", "xsecurelock", "slock", "xscreensaver", "light-locker", "physlock"];

fn locker_running() -> Option<String> {
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|e| {
        let n = std::fs::read_to_string(e.path().join("comm")).ok()?;
        let n = n.trim();
        LOCKERS.contains(&n).then(|| n.to_string())
    })
}

/// logind's view: does the session say it's locked? (GNOME / KDE set it; many lockers don't)
fn locked_hint() -> bool {
    sys::run("busctl", &["--json=short", "get-property", "org.freedesktop.login1", "/org/freedesktop/login1/session/auto", "org.freedesktop.login1.Session", "LockedHint"])
        .ok()
        .and_then(|o| serde_json::from_str::<serde_json::Value>(&o).ok())
        .is_some_and(|v| v["data"].as_bool() == Some(true))
}

fn user_name() -> String {
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            return std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().to_string();
        }
    }
    std::env::var("USER").unwrap_or_default()
}

/// Check the password of the user running ncmd with PAM's own helper (it only checks the caller's
/// own account). None = can't check here (no helper); the lock screen will decide.
fn password_ok(pw: &str) -> Option<bool> {
    use std::io::Write;
    let helper = ["/usr/bin/unix_chkpwd", "/usr/sbin/unix_chkpwd", "/sbin/unix_chkpwd"].into_iter().find(|p| std::path::Path::new(p).exists())?;
    let mut c = std::process::Command::new(helper)
        .args([user_name().as_str(), "nullok"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut si = c.stdin.take()?;
    // pam_unix's format: the password and a NUL
    let _ = si.write_all(pw.as_bytes());
    let _ = si.write_all(&[0]);
    drop(si);
    Some(c.wait().ok()?.success())
}

/// Unlock the screen with the user's password (typed by the caller each time; never stored).
pub fn unlock(password: &str) -> Result<String> {
    let locker = locker_running();
    if locker.is_none() && !locked_hint() {
        return Ok("the screen isn't locked".into());
    }
    if password_ok(password) == Some(false) {
        crate::util::sleep_ms(1500); // like a real login: no fast guessing
        bail!("wrong password");
    }
    // desktops whose lock screen listens to logind (GNOME, KDE, light-locker …)
    let _ = sys::run("loginctl", &["unlock-session"]);
    let gone = |ms: u64| {
        for _ in 0..ms / 100 {
            if locker_running().is_none() && !locked_hint() {
                return true;
            }
            crate::util::sleep_ms(100);
        }
        false
    };
    if gone(800) {
        return Ok("unlocked".into());
    }
    // the rest (hyprlock, swaylock …): type the password into the lock screen like a keyboard would
    let name = locker.unwrap_or_else(|| "the lock screen".into());
    super::input::type_keys(&format!("{password}\n"), 5).map_err(|e| anyhow::anyhow!("can't type into {name}: {e:#}"))?;
    if gone(5000) {
        return Ok("unlocked".into());
    }
    bail!("{name} is still locked — the password is right, so its keyboard layout may differ from US (ncmd types US key positions)")
}

pub fn sleep(force: bool) -> Result<()> {
    sys::run("systemctl", &if force { vec!["suspend", "-i"] } else { vec!["suspend"] })?;
    Ok(())
}

pub fn hibernate(force: bool) -> Result<()> {
    sys::run("systemctl", &if force { vec!["hibernate", "-i"] } else { vec!["hibernate"] })
        .map_err(|e| anyhow::anyhow!("{e:#} (hibernation needs a swap partition/file and resume= set up)"))?;
    Ok(())
}

pub enum Exit {
    Shutdown,
    Reboot,
}

/// Now, or after `delay_s` (rounded up to whole minutes — `shutdown` works in minutes) with a message.
pub fn exit(kind: Exit, force: bool, delay_s: u32, message: Option<&str>) -> Result<()> {
    if delay_s > 0 || message.is_some() {
        let mins = format!("+{}", delay_s.div_ceil(60).max(if delay_s > 0 { 1 } else { 0 }));
        let mut a = vec![if matches!(kind, Exit::Reboot) { "-r" } else { "-P" }, mins.as_str()];
        if let Some(m) = message {
            a.push(m);
        }
        sys::run("shutdown", &a)?;
    } else {
        let verb = if matches!(kind, Exit::Reboot) { "reboot" } else { "poweroff" };
        sys::run("systemctl", &if force { vec![verb, "-i"] } else { vec![verb] })?;
    }
    Ok(())
}

pub fn logoff() -> Result<()> {
    match std::env::var("XDG_SESSION_ID") {
        Ok(id) if !id.is_empty() => sys::run("loginctl", &["terminate-session", &id])?,
        _ => sys::run("loginctl", &["terminate-user", &std::env::var("USER").unwrap_or_default()])?,
    };
    Ok(())
}

pub fn abort_shutdown() -> Result<()> {
    sys::run("shutdown", &["-c"]).map_err(|_| anyhow::anyhow!("no shutdown is pending"))?;
    Ok(())
}

/// Block sleep (and the screen going idle with `display`) for `secs`, or until killed (0).
pub fn keep_awake(secs: u64, display: bool) -> Result<()> {
    let what = if display { "sleep:idle" } else { "sleep" };
    let dur = if secs == 0 { "infinity".to_string() } else { secs.to_string() };
    let st = std::process::Command::new("systemd-inhibit")
        .args([&format!("--what={what}"), "--who=ncmd", "--why=ncmd keep-awake", "sleep", &dur])
        .status()
        .map_err(|e| anyhow::anyhow!("systemd-inhibit: {e}"))?;
    if !st.success() {
        bail!("systemd-inhibit failed");
    }
    Ok(())
}
