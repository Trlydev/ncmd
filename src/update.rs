//! `ncmd update` for Windows: Scoop / winget installs are left to their package manager; an
//! `ncmd install`ed copy is updated through `ncmd install` (which also restarts the agent); a
//! loose ncmd.exe replaces itself.

use anyhow::{Context, Result, bail};

pub fn run(check: bool, force: bool) -> Result<i32> {
    let current = env!("CARGO_PKG_VERSION");
    let me = std::env::current_exe()?;
    if let Some(pm) = crate::install::package_manager(&me) {
        let how = if pm == "Scoop" { "scoop update ncmd" } else { "winget upgrade ncmd" };
        println!("ncmd {current} was installed by {pm} — update it with `{how}`");
        return Ok(0);
    }
    let r = ncmd_client::latest("ncmd.exe")?;
    if !ncmd_client::newer(&r.version, current) && !force {
        println!("ncmd {current} is up to date");
        return Ok(0);
    }
    if check {
        println!("update available: {current} -> {}  (run `ncmd update`)", r.version);
        return Ok(0);
    }
    let dir = std::env::temp_dir().join(format!("ncmd-update-{}", std::process::id()));
    let new = ncmd_client::download_verified(&r, &dir, "ncmd.exe")?;
    println!("downloaded {} (checksum verified)", r.version);
    let result = match crate::install::installed_exe() {
        // installed: let the new version install itself (same scope; restarts the agent)
        Some(inst) => {
            let system = !inst.starts_with(std::env::var_os("LOCALAPPDATA").unwrap_or_default());
            if system && !crate::util::is_elevated() {
                bail!("ncmd is installed for all users ({}) — run `ncmd update` from an elevated terminal", inst.display());
            }
            let st = std::process::Command::new(&new)
                .args(["install", if system { "--system" } else { "--user" }])
                .status()
                .context("run the new installer")?;
            if !st.success() {
                bail!("the new version's installer failed");
            }
            Ok(())
        }
        // a loose ncmd.exe: replace it (a running exe can be renamed, not overwritten)
        None => {
            let old = me.with_extension("old.exe");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&me, &old).with_context(|| format!("move {} aside", me.display()))?;
            match std::fs::copy(&new, &me) {
                Ok(_) => Ok(()),
                Err(e) => {
                    let _ = std::fs::rename(&old, &me);
                    Err(e).with_context(|| format!("write {}", me.display()))
                }
            }
        }
    };
    let _ = std::fs::remove_dir_all(&dir);
    result?;
    println!("updated {current} -> {}", r.version);
    Ok(0)
}
