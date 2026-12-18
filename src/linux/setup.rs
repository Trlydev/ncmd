//! Linux `ncmd install` / `update` / `uninstall`: the binary in ~/.local/bin (or /usr/local/bin).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};


fn home() -> Result<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).context("$HOME not set")
}

fn install_dir(system: bool) -> Result<PathBuf> {
    Ok(if system { PathBuf::from("/usr/local/bin") } else { home()?.join(".local/bin") })
}

fn on_path(dir: &Path) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d == dir))
}

/// Copy `src` over `dst` atomically (write next to it, then rename — safe even if `dst` is running).
fn replace_file(src: &Path, dst: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = dst.parent().context("bad path")?;
    let tmp = dir.join(format!(".ncmd-new-{}", std::process::id()));
    std::fs::copy(src, &tmp).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            anyhow::anyhow!("no permission to write {} — use sudo, or install for your user only", dir.display())
        } else {
            anyhow::anyhow!("write {}: {e}", tmp.display())
        }
    })?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, dst).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
}

/// The installed ncmd (user install first), if any.
pub fn installed() -> Option<PathBuf> {
    [false, true].into_iter().filter_map(|s| install_dir(s).ok()).map(|d| d.join("ncmd")).find(|p| p.is_file())
}

pub fn install(system: bool, no_agent: bool, agent_only: bool) -> Result<i32> {
    let me = std::env::current_exe()?;
    let dir = install_dir(system)?;
    let dst = dir.join("ncmd");
    if !agent_only {
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        if me.canonicalize().ok() == dst.canonicalize().ok() {
            println!("already installed at {}", dst.display());
        } else {
            replace_file(&me, &dst)?;
            println!("installed   {}", dst.display());
        }
    }
    if !no_agent {
        setup_agent();
    }
    setup_completions();
    if !on_path(&dir) {
        let d = dir.display();
        println!("\n{d} is not on your PATH yet. Add it:");
        println!("  bash/zsh:  echo 'export PATH=\"{d}:$PATH\"' >> ~/.bashrc   (or ~/.zshrc)");
        println!("  fish:      fish_add_path {d}");
    }
    println!("\nControl other PCs:  `ncmd discover`, then `ncmd login <pc>`.");
    println!("Let others control this one:  `ncmd remote on`.   Updates: `ncmd update`.");
    Ok(0)
}

/// Tab completion for bash / zsh / fish, in the per-user places each shell looks.
fn setup_completions() {
    use clap_complete::Shell;
    let Ok(home) = home() else { return };
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or(home.join(".local/share"));
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or(home.join(".config"));
    let targets = [
        (Shell::Bash, data.join("bash-completion/completions/ncmd")),
        (Shell::Zsh, data.join("zsh/site-functions/_ncmd")),
        (Shell::Fish, config.join("fish/completions/ncmd.fish")),
    ];
    let mut done = Vec::new();
    for (sh, p) in targets {
        if p.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&p, crate::cli::completions(sh)).is_ok() {
            done.push(sh.to_string());
        }
    }
    if !done.is_empty() {
        println!("completion  {} (zsh: add `fpath+=({}/zsh/site-functions)` before compinit if it isn't there)", done.join(", "), data.display());
    }
}

/// Autostart entry + start the agent now (it runs commands from SSH and other PCs in the desktop).
fn setup_agent() {
    use crate::agent;
    match agent::set_autostart(true) {
        Ok(()) => println!("agent       starts at login (~/.config/autostart/ncmd-agent.desktop)"),
        Err(e) => println!("agent       autostart entry not written: {e:#}"),
    }
    if let Some((wm, file, line)) = agent::compositor_autostart_hint() {
        println!("            {wm} doesn't read autostart entries — add this line to {}:", file.display());
        println!("              {line}");
    }
    if agent::running().is_some() {
        let ok = agent::restart_from(&agent::agent_exe());
        println!("agent       {}", if ok { "restarted with this version" } else { "running (restart it: `ncmd agent stop`, `ncmd agent start`)" });
    } else {
        match agent::start() {
            Ok(m) => println!("agent       {m}"),
            Err(e) => println!("agent       not started: {e:#}"),
        }
    }
}

pub fn update(check: bool, force: bool) -> Result<i32> {
    if !matches!(std::env::consts::ARCH, "x86_64" | "aarch64") {
        bail!("releases are built for x86_64 and aarch64 — build from source on this machine");
    }
    let current = env!("CARGO_PKG_VERSION");
    let r = ncmd_client::latest(ncmd_client::release_asset())?;
    if !ncmd_client::newer(&r.version, current) && !force {
        println!("ncmd for Linux {current} is up to date");
        return Ok(0);
    }
    if check {
        println!("update available: {current} -> {}  (run `ncmd update`)", r.version);
        return Ok(0);
    }
    let me = std::env::current_exe()?;
    let dir = me.parent().context("bad path")?;
    let tmpdir = std::env::temp_dir().join(format!("ncmd-update-{}", std::process::id()));
    let new = ncmd_client::download_verified(&r, &tmpdir, ncmd_client::release_asset())?;
    let r2 = replace_file(&new, &me);
    let _ = std::fs::remove_dir_all(&tmpdir);
    r2.with_context(|| format!("replace {}", me.display()))?;
    println!("updated {current} -> {} ({}, checksum verified)", r.version, dir.join(me.file_name().unwrap()).display());
    crate::common::updates::SELF_UPDATED.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(0)
}

pub fn uninstall(purge: bool, agent_only: bool) -> Result<i32> {
    crate::agent::stop_quiet();
    let _ = crate::agent::set_autostart(false);
    println!("agent       stopped, autostart removed");
    if agent_only {
        return Ok(0);
    }
    let mut removed = false;
    for system in [false, true] {
        let p = install_dir(system)?.join("ncmd");
        if p.is_file() {
            match std::fs::remove_file(&p) {
                Ok(()) => {
                    println!("removed     {}", p.display());
                    removed = true;
                }
                Err(e) => println!("couldn't remove {} ({e}) — try sudo", p.display()),
            }
        }
    }
    if !removed {
        println!("no installed copy found in ~/.local/bin or /usr/local/bin");
    }
    let cfg = ncmd_client::config_dir()?;
    if purge && cfg.exists() {
        std::fs::remove_dir_all(&cfg)?;
        println!("removed     {} (saved logins)", cfg.display());
    } else if cfg.exists() {
        println!("kept        {} (saved logins; --purge removes them)", cfg.display());
    }
    Ok(0)
}

