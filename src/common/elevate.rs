//! `ncmd settings auto-elevate on`: a command that failed only because it needs admin rights is run
//! again with them. Only commands that do one thing and do nothing at all when refused are
//! eligible, so nothing is ever half-done twice.

use anyhow::Result;

use crate::cli::args::*;

pub fn eligible(c: &Cmd) -> bool {
    match c {
        Cmd::Reg(r) => matches!(r, RegCmd::Set { .. } | RegCmd::Del { .. } | RegCmd::Get { .. } | RegCmd::List { .. }),
        Cmd::Service(s) => !matches!(s, ServiceCmd::List { .. }),
        // `kill chrome` can end several processes; the ones already gone are simply gone
        Cmd::Proc(p) => !matches!(p, ProcCmd::List { .. } | ProcCmd::Exists { .. } | ProcCmd::WaitClose { .. }),
        Cmd::Drive(d) => matches!(d, DriveCmd::Mount { .. } | DriveCmd::Unmount { .. }),
        Cmd::File(_) => true,
        Cmd::Ini(i) => !matches!(i, IniCmd::Get { .. }),
        _ => false,
    }
}

/// Was it refused for lack of rights?
pub fn denied(e: &anyhow::Error) -> bool {
    let code = e.chain().any(|c| {
        #[cfg(windows)]
        if let Some(w) = c.downcast_ref::<windows::core::Error>() {
            return w.code().0 as u32 == 0x8007_0005;
        }
        c.downcast_ref::<std::io::Error>().is_some_and(|i| i.kind() == std::io::ErrorKind::PermissionDenied)
    });
    let t = format!("{e:#}").to_lowercase();
    code || ["access denied", "access is denied", "elevated", "permission denied", "operation not permitted", "interactive authentication required"].iter().any(|m| t.contains(m))
}

/// Run it again with admin rights. None: not set up / not possible, show the original error.
pub fn retry(args: &[String]) -> Option<Result<i32>> {
    #[cfg(windows)]
    {
        use crate::agent::service;
        if crate::util::is_elevated() || !service::allow_admin() || !service::reachable() {
            return None;
        }
        info!("auto-elevate: {args:?}");
        Some(service::admin(args.to_vec()))
    }
    #[cfg(unix)]
    {
        if unsafe { libc::geteuid() } == 0 || !crate::linux::sys::have("sudo") {
            return None;
        }
        let tty = std::io::IsTerminal::is_terminal(&std::io::stdin());
        // nobody to type a password: only if sudo doesn't need one
        if !tty && !std::process::Command::new("sudo").args(["-n", "true"]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()) {
            return None;
        }
        info!("auto-elevate: {args:?}");
        let exe = std::env::current_exe().ok()?;
        Some(std::process::Command::new("sudo").arg(exe).args(args).status().map(|s| s.code().unwrap_or(1)).map_err(Into::into))
    }
}

/// One line on how to avoid this next time.
pub fn hint(on: bool) -> &'static str {
    match (cfg!(windows), on) {
        (true, false) => "ncmd can do this by itself: ncmd settings auto-elevate on",
        (true, true) => "auto-elevate is on, but `ncmd admin` isn't set up: ncmd agent service on --allow-admin (once, in an elevated terminal)",
        (false, false) => "run it with sudo, or let ncmd do that: ncmd settings auto-elevate on",
        (false, true) => "auto-elevate is on, but there's no terminal to ask for the sudo password in",
    }
}

#[cfg(test)]
mod tests {
    use super::denied;

    #[test]
    fn recognizes_refusals() {
        assert!(denied(&std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()));
        assert!(denied(&anyhow::anyhow!("key HKLM\\X: access denied (HKLM and other users' keys need an elevated terminal)")));
        assert!(!denied(&anyhow::anyhow!("no service named 'x'")) && !denied(&std::io::Error::from(std::io::ErrorKind::NotFound).into()));
    }
}
