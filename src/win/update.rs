//! `ncmd update` for Windows: Scoop / winget installs are left to their package manager; an
//! `ncmd install`ed copy is updated through `ncmd install` (which also restarts the agent); a
//! loose ncmd.exe replaces itself.

use anyhow::{Context, Result, bail};

/// A Scoop install of ncmd, wherever ncmd is run from: (scoop root, global?).
fn scoop_install() -> Option<(std::path::PathBuf, bool)> {
    use std::path::PathBuf;
    let user = std::env::var_os("SCOOP").map(PathBuf::from).or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("scoop")));
    let global = std::env::var_os("SCOOP_GLOBAL").map(PathBuf::from).or_else(|| std::env::var_os("ProgramData").map(|p| PathBuf::from(p).join("scoop")));
    [(user, false), (global, true)].into_iter().find_map(|(root, g)| root.filter(|r| r.join("apps").join("ncmd").join("current").join("ncmd.exe").is_file()).map(|r| (r, g)))
}

/// Scoop owns ncmd here: let Scoop update it (its post-install step restarts the agent).
fn scoop_update(root: &std::path::Path, global: bool, check: bool) -> Result<i32> {
    let current = env!("CARGO_PKG_VERSION");
    let installed = std::fs::read_to_string(root.join("apps").join("ncmd").join("current").join("manifest.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v["version"].as_str().map(str::to_string))
        .unwrap_or_else(|| current.to_string());
    if check {
        let r = ncmd_client::latest(ncmd_client::release_asset())?;
        if ncmd_client::newer(&r.version, &installed) {
            println!("update available: {installed} -> {} (installed by Scoop; `ncmd update` runs `scoop update ncmd`)", r.version);
        } else {
            println!("ncmd {installed} (Scoop) is up to date");
        }
        return Ok(0);
    }
    let shim = root.join("shims").join("scoop.cmd");
    // a global install is in the global root; scoop itself lives in the user's root
    let shim = if shim.is_file() { shim } else { std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("scoop").join("shims").join("scoop.cmd") };
    if !shim.is_file() {
        bail!("ncmd was installed by Scoop, but scoop itself wasn't found — run `scoop update ncmd`");
    }
    if global && !crate::util::is_elevated() {
        bail!("ncmd is installed globally by Scoop — run `ncmd update` (or `scoop update -g ncmd`) from an elevated terminal");
    }
    println!("ncmd is installed by Scoop: running `scoop update{} ncmd`", if global { " -g" } else { "" });
    let line = format!("\"\"{}\" update{} ncmd\"", shim.display(), if global { " -g" } else { "" });
    let mut c = std::process::Command::new("cmd.exe");
    {
        use std::os::windows::process::CommandExt;
        c.raw_arg(format!("/d /c {line}"));
    }
    let st = c.status().context("run scoop")?;
    Ok(st.code().unwrap_or(1))
}

pub fn run(check: bool, force: bool) -> Result<i32> {
    let current = env!("CARGO_PKG_VERSION");
    let me = std::env::current_exe()?;
    // Scoop owns ncmd on this PC (even when this copy is another one): never install beside it
    if let Some((root, global)) = scoop_install() {
        return scoop_update(&root, global, check);
    }
    if let Some(pm) = crate::install::package_manager(&me) {
        println!("ncmd {current} was installed by {pm} — update it with `winget upgrade ncmd`");
        return Ok(0);
    }
    let r = ncmd_client::latest(ncmd_client::release_asset())?;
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
                // from another PC / a normal terminal: the ncmd service can do it, if allowed
                if crate::agent::service::allow_admin() {
                    let _ = std::fs::remove_dir_all(&dir);
                    let code = crate::agent::service::admin(vec!["update".into()])?;
                    return Ok(code);
                }
                bail!("ncmd is installed for all users ({}) — run `ncmd update` from an elevated terminal (or set up `ncmd agent service on --allow-admin` once, then updates work from anywhere)", inst.display());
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
    crate::common::updates::SELF_UPDATED.store(true, std::sync::atomic::Ordering::Relaxed);
    // a loose copy: the agent (if it runs) picks up the new version too; an installed copy's
    // installer restarts it itself
    if crate::install::installed_exe().is_none() {
        crate::common::updates::restart_agent_after_update();
    }
    Ok(0)
}
