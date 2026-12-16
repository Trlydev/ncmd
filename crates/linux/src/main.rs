//! ncmd for Linux: control Windows PCs running ncmd over the LAN — no SSH.
//! The client logic lives in crates/client (shared with Windows ncmd.exe).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use ncmd_client as client;

const ASSET: &str = "ncmd-linux-x86_64";

const USAGE: &str = "\
ncmd for Linux — control Windows PCs running ncmd over the LAN (no SSH)

On the Windows PC (once):  ncmd remote on --password <something>     (or: ncmd remote key)

  ncmd discover                     find PCs on the network
  ncmd login <pc|ip>                log in (asks for the password)
  ncmd login <pc|ip> --key <key>    log in with a shared key from `ncmd remote key`
  ncmd login <pc|ip> --password <p> non-interactive (scripts; lands in shell history)
  ncmd <command…>                   run on the default PC, e.g.  ncmd vol mute
  ncmd @<pc> <command…>             run on a specific PC, e.g.  ncmd @gamingpc win list
  ncmd root  /  ncmd @<pc> root     interactive shell on the PC, like SSH (`exit` leaves)
  ncmd hosts                        PCs you're logged in to (* = default)
  ncmd default <pc>                 change the default PC
  ncmd logout <pc>                  forget a PC

  ncmd install [--system]           put ncmd in ~/.local/bin (or /usr/local/bin)
  ncmd update [--check] [--force]   update to the latest release (checksum-verified)
  ncmd uninstall [--purge]          remove it (--purge: also your saved logins)

Everything else is the Windows ncmd: `ncmd help` shows what it can do.";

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

fn cmd_install(system: bool) -> Result<i32> {
    let me = std::env::current_exe()?;
    let dir = install_dir(system)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let dst = dir.join("ncmd");
    if me.canonicalize().ok() == dst.canonicalize().ok() {
        println!("already installed at {}", dst.display());
    } else {
        replace_file(&me, &dst)?;
        println!("installed   {}", dst.display());
    }
    if !on_path(&dir) {
        let d = dir.display();
        println!("\n{d} is not on your PATH yet. Add it:");
        println!("  bash/zsh:  echo 'export PATH=\"{d}:$PATH\"' >> ~/.bashrc   (or ~/.zshrc)");
        println!("  fish:      fish_add_path {d}");
    }
    println!("\nNext: `ncmd discover`, then `ncmd login <pc>`.  Updates: `ncmd update`.");
    Ok(0)
}

fn cmd_update(check: bool, force: bool) -> Result<i32> {
    if !cfg!(target_arch = "x86_64") {
        bail!("releases are built for x86_64 only — build from source on this machine");
    }
    let current = env!("CARGO_PKG_VERSION");
    let r = client::latest(ASSET)?;
    if !client::newer(&r.version, current) && !force {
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
    let new = client::download_verified(&r, &tmpdir, ASSET)?;
    let r2 = replace_file(&new, &me);
    let _ = std::fs::remove_dir_all(&tmpdir);
    r2.with_context(|| format!("replace {}", me.display()))?;
    println!("updated {current} -> {} ({}, checksum verified)", r.version, dir.join(me.file_name().unwrap()).display());
    Ok(0)
}

fn cmd_uninstall(purge: bool) -> Result<i32> {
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
    let cfg = client::config_dir()?;
    if purge && cfg.exists() {
        std::fs::remove_dir_all(&cfg)?;
        println!("removed     {} (saved logins)", cfg.display());
    } else if cfg.exists() {
        println!("kept        {} (saved logins; --purge removes them)", cfg.display());
    }
    Ok(0)
}

fn real_main() -> Result<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = |i: usize| args.get(i).map(String::as_str);
    let has = |f: &str| args.iter().any(|x| x == f);
    match a(0) {
        None | Some("-h") | Some("--linux-help") => {
            println!("{USAGE}");
            Ok(0)
        }
        Some("--client-version") => {
            println!("ncmd for Linux {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Some("discover") => client::cmd_discover(),
        Some("login") => {
            let t = a(1).context("ncmd login <pc|ip> [--key ncmd-…]")?;
            client::cmd_login(t, client::parse_cred(&args[2..])?)
        }
        Some("logout") => client::cmd_logout(a(1).context("ncmd logout <pc>")?),
        Some("hosts") => client::cmd_hosts(),
        Some("default") => match a(1) {
            Some(t) => client::cmd_default(t),
            None => client::cmd_hosts(),
        },
        Some("install") => cmd_install(has("--system")),
        Some("update") => cmd_update(has("--check"), has("--force")),
        Some("uninstall") => cmd_uninstall(has("--purge")),
        Some(t) if t.starts_with('@') => {
            if args.len() < 2 {
                bail!("ncmd {t} <command…>");
            }
            client::run(Some(&t[1..]), args[1..].to_vec())
        }
        Some(_) => client::run(None, args),
    }
}

fn main() -> ExitCode {
    match real_main() {
        Ok(c) => ExitCode::from(c.clamp(0, 255) as u8),
        Err(e) => {
            eprintln!("ncmd: {e:#}");
            ExitCode::from(1)
        }
    }
}
