//! Power and session on Linux: systemd / logind (no root needed for the logged-in user).

use anyhow::{Result, bail};

use super::sys;

pub fn lock() -> Result<()> {
    sys::run("loginctl", &["lock-session"])?;
    Ok(())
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
