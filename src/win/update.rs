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

/// The copy that updates keep current; the agent must start from this one. Scoop's wins: another copy
/// in Program Files can be older, and restarting the agent from it would downgrade it.
pub fn newest_exe() -> Result<std::path::PathBuf> {
    if let Some((root, _)) = scoop_install() {
        return Ok(root.join("apps").join("ncmd").join("current").join("ncmd.exe"));
    }
    crate::install::installed_exe().map_or_else(|| std::env::current_exe().map_err(Into::into), Ok)
}

/// Restart the agent if it still runs another version than `new` (the installers normally did it).
pub fn refresh_agent(new: &std::path::Path) {
    let Some(copy) = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("ncmd").join("agent").join("ncmd.exe")) else { return };
    let (Ok(a), Ok(b)) = (std::fs::read(&copy), std::fs::read(new)) else { return };
    if a == b || crate::common::updates::self_updated() {
        return;
    }
    if crate::common::agentio::relayed() {
        crate::common::updates::SELF_UPDATED.store(true, std::sync::atomic::Ordering::Relaxed);
        crate::common::updates::restart_agent_after_update(); // a moment later: we run through it
    } else if crate::agent::restart_from(new) {
        println!("agent: restarted on the new version");
    }
}

fn read_json(p: &std::path::Path) -> Option<serde_json::Value> {
    serde_json::from_str(std::fs::read_to_string(p).ok()?.trim_start_matches('\u{feff}')).ok()
}

/// Scoop's record of an installed app: `scoop-manifest.json` / `scoop-install.json`; without the
/// prefix in older versions of Scoop.
fn scoop_record(app: &std::path::Path, what: &str) -> Option<serde_json::Value> {
    read_json(&app.join(format!("scoop-{what}.json"))).or_else(|| read_json(&app.join(format!("{what}.json"))))
}

/// Bring Scoop's copy of our app list up to date. `scoop update ncmd` skips that if it did it in
/// the last hours, and can't pull at all if the repo's history changed; it then calls the old
/// version the latest. Only ever touches a clone of our own repo.
fn refresh_bucket(app: &std::path::Path, scoop_root: &std::path::Path) -> Result<()> {
    let name = scoop_record(app, "install").and_then(|v| v["bucket"].as_str().map(str::to_string)).context("not installed from a bucket")?;
    let dir = scoop_root.join("buckets").join(&name);
    let shim = scoop_root.join("shims").join("git.exe");
    let git = |args: &[&str]| -> Result<String> {
        let o = std::process::Command::new(if shim.is_file() { shim.as_os_str() } else { "git".as_ref() }).arg("-C").arg(&dir).args(args).output().context("run git")?;
        if !o.status.success() {
            bail!("git {}: {}", args[0], String::from_utf8_lossy(&o.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let url = git(&["remote", "get-url", "origin"])?.to_lowercase();
    if !url.trim_end_matches(".git").ends_with(&format!("/{}", ncmd_client::REPO.to_lowercase())) {
        bail!("bucket '{name}' is from {url}");
    }
    git(&["fetch", "-q", "origin"])?;
    git(&["reset", "-q", "--hard", "@{u}"])?;
    Ok(())
}

/// Scoop owns ncmd here: let Scoop update it (its post-install step restarts the agent).
fn scoop_update(root: &std::path::Path, global: bool, check: bool) -> Result<i32> {
    let current = env!("CARGO_PKG_VERSION");
    let app = root.join("apps").join("ncmd").join("current");
    let version = || scoop_record(&app, "manifest").and_then(|v| v["version"].as_str().map(str::to_string)).unwrap_or_else(|| current.to_string());
    let installed = version();
    let newest = ncmd_client::latest(ncmd_client::release_asset())?.version;
    if check {
        if ncmd_client::newer(&newest, &installed) {
            println!("update available: {installed} -> {newest} (installed by Scoop; `ncmd update` runs `scoop update ncmd`)");
        } else {
            println!("ncmd {installed} (Scoop) is up to date");
        }
        return Ok(0);
    }
    if !ncmd_client::newer(&newest, &installed) {
        println!("ncmd {installed} (Scoop) is up to date");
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
    let scoop_root = shim.parent().and_then(std::path::Path::parent).unwrap_or(root).to_path_buf();
    if let Err(e) = refresh_bucket(&app, &scoop_root) {
        warn!("update: refreshing Scoop's list: {e:#}"); // scoop still tries by itself
    }
    println!("ncmd is installed by Scoop: running `scoop update{} ncmd`", if global { " -g" } else { "" });
    let line = format!("\"\"{}\" update{} ncmd\"", shim.display(), if global { " -g" } else { "" });
    let mut c = std::process::Command::new("cmd.exe");
    {
        use std::os::windows::process::CommandExt;
        c.raw_arg(format!("/d /c {line}"));
    }
    // Scoop refuses while an ncmd from its folder runs, and that may be this very process. It has a
    // setting for that; give it to this one run through a copy of its config.
    let cfg = std::env::temp_dir().join(format!("ncmd-scoop-{}", std::process::id()));
    let home = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".config"));
    let mut conf = read_json(&home.join("scoop").join("config.json")).filter(|v| v.is_object()).unwrap_or_else(|| serde_json::json!({}));
    conf["ignore_running_processes"] = true.into();
    if std::fs::create_dir_all(cfg.join("scoop")).and_then(|_| std::fs::write(cfg.join("scoop").join("config.json"), conf.to_string())).is_ok() {
        c.env("XDG_CONFIG_HOME", &cfg);
    }
    let st = c.status().context("run scoop");
    let _ = std::fs::remove_dir_all(&cfg);
    let code = st?.code().unwrap_or(1);
    // Scoop says "latest version installed" and exits 0 even when it couldn't look
    let now = version();
    if ncmd_client::newer(&newest, &now) {
        bail!("Scoop left ncmd at {now}, but {newest} is out. If it was released minutes ago, try again soon; otherwise: scoop bucket rm ncmd; scoop bucket add ncmd https://github.com/{}; scoop update ncmd", ncmd_client::REPO);
    }
    println!("updated {installed} -> {now}");
    Ok(code)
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
