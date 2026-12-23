//! `ncmd install` / `ncmd uninstall`: put ncmd on PATH and start the desktop agent at logon.
//!
//! Per-user (default, no admin): %LOCALAPPDATA%\Programs\ncmd, user PATH, HKCU Run key.
//! `--system` (admin):          %ProgramFiles%\ncmd, machine PATH, HKLM Run key (agent for every user).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::util::h;

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: &str = "ncmd agent";

struct Scope {
    root: HKEY,
    dir: PathBuf,
    env_key: PCWSTR,
}

fn scope(system: bool) -> Result<Scope> {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from).with_context(|| format!("%{k}% not set"));
    Ok(if system {
        Scope {
            root: HKEY_LOCAL_MACHINE,
            dir: env("ProgramFiles")?.join("ncmd"),
            env_key: w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"),
        }
    } else {
        Scope { root: HKEY_CURRENT_USER, dir: env("LOCALAPPDATA")?.join("Programs").join("ncmd"), env_key: w!("Environment") }
    })
}

/// Where ncmd is installed, if it is (user install wins).
pub fn installed_exe() -> Option<PathBuf> {
    [false, true].into_iter().filter_map(|s| scope(s).ok()).map(|s| s.dir.join("ncmd.exe")).find(|p| p.is_file())
}

fn open_key(root: HKEY, path: PCWSTR, write: bool) -> Result<HKEY> {
    let mut k = HKEY::default();
    let access = if write { KEY_READ | KEY_WRITE } else { KEY_READ };
    let r = unsafe { RegCreateKeyExW(root, path, None, None, REG_OPTION_NON_VOLATILE, access, None, &mut k, None) };
    if r.is_err() {
        if r == windows::Win32::Foundation::ERROR_ACCESS_DENIED {
            bail!("access denied — run from an elevated (administrator) terminal for --system");
        }
        bail!("open registry key: {}", windows::core::Error::from(r.to_hresult()));
    }
    Ok(k)
}

fn get_str(k: HKEY, name: &str) -> Option<(String, REG_VALUE_TYPE)> {
    let mut ty = REG_VALUE_TYPE::default();
    let mut size = 0u32;
    let n = h(name);
    unsafe {
        if RegQueryValueExW(k, &n, None, Some(&mut ty), None, Some(&mut size)).is_err() {
            return None;
        }
        let mut buf = vec![0u16; size as usize / 2 + 1];
        RegQueryValueExW(k, &n, None, Some(&mut ty), Some(buf.as_mut_ptr() as *mut u8), Some(&mut size)).ok().ok()?;
        Some((crate::util::from_wide(&buf), ty))
    }
}

fn set_str(k: HKEY, name: &str, value: &str, ty: REG_VALUE_TYPE) -> Result<()> {
    let w: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2) };
    unsafe { RegSetValueExW(k, &h(name), None, ty, Some(bytes)).ok()? };
    Ok(())
}

fn same_dir(a: &str, b: &Path) -> bool {
    let norm = |s: &str| s.trim().trim_end_matches('\\').to_lowercase();
    norm(a) == norm(&b.display().to_string())
}

/// Add or remove `dir` in the PATH value under `s.env_key`. Returns true if changed.
fn edit_path(s: &Scope, dir: &Path, add: bool) -> Result<bool> {
    let k = open_key(s.root, s.env_key, true)?;
    let (cur, ty) = get_str(k, "Path").unwrap_or((String::new(), REG_EXPAND_SZ));
    let mut parts: Vec<&str> = cur.split(';').filter(|p| !p.trim().is_empty()).collect();
    let present = parts.iter().any(|p| same_dir(p, dir));
    let changed = if add && !present {
        let d = dir.display().to_string();
        parts.push(Box::leak(d.into_boxed_str()));
        true
    } else if !add && present {
        parts.retain(|p| !same_dir(p, dir));
        true
    } else {
        false
    };
    if changed {
        set_str(k, "Path", &parts.join(";"), if ty == REG_SZ { REG_SZ } else { REG_EXPAND_SZ })?;
        // Tell Explorer (and terminals it starts later) that PATH changed. Without a desktop (SSH)
        // there is nobody to tell; the agent does it when it (re)starts.
        if crate::agent::has_desktop() {
            broadcast_env_change();
        }
    }
    unsafe {
        let _ = RegCloseKey(k);
    }
    Ok(changed)
}

pub fn broadcast_env_change() {
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("Environment").as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            1000,
            None,
        );
    }
}

fn agent_command(exe: &Path) -> String {
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    // conhost --headless: ncmd is a console program; this keeps a console window from flashing at logon
    format!(r#""{sysroot}\System32\conhost.exe" --headless "{}" agent run --logon"#, exe.display())
}

/// Installed by a package manager (Scoop, winget)? Then it owns the exe and PATH; we only add the agent.
pub fn package_manager(exe: &Path) -> Option<&'static str> {
    let p = exe.display().to_string().to_lowercase();
    if p.contains(r"\scoop\") {
        Some("Scoop")
    } else if p.contains(r"\winget\") {
        Some("winget")
    } else {
        None
    }
}

/// Scoop keeps each version in `apps\ncmd\<version>` and points `apps\ncmd\current` at the active
/// one; the logon entry must use `current` or it breaks on the next `scoop update`.
pub fn stable_path(exe: &Path) -> PathBuf {
    if package_manager(exe) == Some("Scoop")
        && let Some(app) = exe.parent().and_then(Path::parent)
    {
        let cur = app.join("current").join(exe.file_name().unwrap_or_default());
        if cur.is_file() {
            return cur;
        }
    }
    exe.to_path_buf()
}

pub fn install(system: bool, no_agent: bool, agent_only: bool) -> Result<()> {
    let src = std::env::current_exe()?;
    if let Some(pm) = package_manager(&src).filter(|_| !agent_only) {
        println!("installed   by {pm} ({}) — setting up the agent only", src.display());
        return setup_agent(system, &stable_path(&src));
    }
    if agent_only {
        return setup_agent(system, &stable_path(&src));
    }
    let s = scope(system)?;
    let dst = s.dir.join("ncmd.exe");
    std::fs::create_dir_all(&s.dir).with_context(|| format!("create {}", s.dir.display()))?;
    if !same_file(&src, &dst) {
        if dst.exists() {
            // normally unlocked (the agent runs from its own copy); older versions ran from here
            let old = s.dir.join("ncmd.old.exe");
            if std::fs::remove_file(&old).is_err() && old.exists() {
                let _ = std::fs::rename(&old, std::env::temp_dir().join(format!("ncmd-old-{}.exe", std::process::id())));
            }
            if std::fs::remove_file(&dst).is_err() {
                std::fs::rename(&dst, &old).context("replace the installed ncmd.exe")?;
            }
        }
        std::fs::copy(&src, &dst).with_context(|| format!("copy to {}", dst.display()))?;
    }
    println!("installed   {}", dst.display());
    if edit_path(&s, &s.dir, true)? {
        println!("PATH        added {} ({} PATH)", s.dir.display(), if system { "system" } else { "user" });
    } else {
        println!("PATH        already contains {}", s.dir.display());
    }
    if no_agent {
        remove_agent_entry(system);
        println!("agent       not installed (--no-agent)");
    } else {
        setup_agent(system, &dst)?;
    }
    if !system {
        println!("\nnote        SSH sessions only see the system PATH; for `ncmd` over SSH run");
        println!("            `ncmd install` from an elevated terminal (or over SSH as an admin).");
    }
    println!("\nOpen a new terminal and type `ncmd` to get started.");
    Ok(())
}

const PREFS: PCWSTR = w!(r"Software\ncmd");

/// `ncmd agent autostart on|off` — per user, so it also works for an all-users install without admin
/// (the logon entry stays; the agent exits at logon if this is off).
pub fn autostart() -> bool {
    open_key(HKEY_CURRENT_USER, PREFS, false)
        .ok()
        .map(|k| {
            let mut v = 1u32;
            let mut size = 4u32;
            let r = unsafe { RegQueryValueExW(k, w!("AgentAutostart"), None, None, Some(&mut v as *mut u32 as *mut u8), Some(&mut size)) };
            unsafe {
                let _ = RegCloseKey(k);
            }
            r.is_err() || v != 0
        })
        .unwrap_or(true)
}

pub fn set_autostart(on: bool) -> Result<()> {
    let k = open_key(HKEY_CURRENT_USER, PREFS, true)?;
    let v = on as u32;
    let r = unsafe { RegSetValueExW(k, w!("AgentAutostart"), None, REG_DWORD, Some(&v.to_le_bytes())) };
    unsafe {
        let _ = RegCloseKey(k);
    }
    r.ok()?;
    // make sure a logon entry exists when turning it on (e.g. installed with --no-agent)
    if on {
        let exists = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].iter().any(|&root| {
            open_key(root, RUN_KEY, false).ok().is_some_and(|k| {
                let v = get_str(k, RUN_VALUE).is_some();
                unsafe {
                    let _ = RegCloseKey(k);
                }
                v
            })
        });
        if !exists {
            let exe = crate::win::update::newest_exe()?;
            let run = open_key(HKEY_CURRENT_USER, RUN_KEY, true)?;
            let r = set_str(run, RUN_VALUE, &agent_command(&stable_path(&exe)), REG_SZ);
            unsafe {
                let _ = RegCloseKey(run);
            }
            r?;
        }
    }
    Ok(())
}

/// Start the agent at logon (Run key of the scope) and now.
fn setup_agent(system: bool, exe: &Path) -> Result<()> {
    let root = if system { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
    let run = open_key(root, RUN_KEY, true)?;
    // an update usually changes nothing here; don't rewrite it then
    let want = agent_command(exe);
    let r = if get_str(run, RUN_VALUE).is_some_and(|(have, _)| have == want) { Ok(()) } else { set_str(run, RUN_VALUE, &want, REG_SZ) };
    unsafe {
        let _ = RegCloseKey(run);
    }
    r?;
    if crate::agent::restart_from(exe) {
        println!("agent       restarted with the new version");
    } else if !autostart() {
        println!("agent       autostart is off (`ncmd agent autostart on`); start it with `ncmd agent start`");
    } else if crate::agent::has_desktop() {
        crate::agent::spawn_detached(exe)?;
        println!("agent       started, and starts at every logon (lets ncmd work over SSH)");
    } else {
        println!("agent       starting in your desktop session…");
        match crate::agent::start_in_desktop(exe) {
            Ok(sess) => println!("agent       started in your desktop session ({sess}), and starts at every logon"),
            Err(e) => println!("agent       starts at next logon ({e:#})"),
        }
    }
    Ok(())
}

/// The agent's private copy (%LOCALAPPDATA%\ncmd\agent); best effort.
pub fn remove_agent_copy() {
    if let Some(d) = std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("ncmd").join("agent")) {
        let _ = remove_dir(&d);
    }
}

/// Remove the logon entry; true if one was removed. HKLM needs elevation (silently skipped).
fn remove_agent_entry(system: bool) -> bool {
    let root = if system { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
    let Ok(run) = open_key(root, RUN_KEY, true) else { return false };
    let r = unsafe { RegDeleteValueW(run, &h(RUN_VALUE)) };
    unsafe {
        let _ = RegCloseKey(run);
    }
    r.is_ok()
}

/// `ncmd uninstall --agent-only` (Scoop's pre_uninstall): stop the agent, drop its logon entries.
pub fn uninstall_agent() -> Result<()> {
    let _ = crate::agent::stop_quiet();
    remove_agent_copy();
    let removed = remove_agent_entry(false) | remove_agent_entry(true);
    println!("agent       {}", if removed { "stopped and removed from logon" } else { "stopped" });
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Remove every install found (per-user and all-users). The all-users one needs elevation.
pub fn uninstall() -> Result<()> {
    let _ = crate::agent::stop_quiet();
    remove_agent_copy();
    let mut found = false;
    for system in [false, true] {
        let s = scope(system)?;
        let run_entry = open_key(s.root, RUN_KEY, false).ok().and_then(|k| {
            let v = get_str(k, RUN_VALUE);
            unsafe {
                let _ = RegCloseKey(k);
            }
            v
        });
        if !s.dir.exists() && run_entry.is_none() {
            continue;
        }
        found = true;
        let label = if system { "all users" } else { "this user" };
        if system && !crate::util::is_elevated() {
            println!("skipped     the all-users install in {} — run `ncmd uninstall` elevated", s.dir.display());
            continue;
        }
        let run = open_key(s.root, RUN_KEY, true)?;
        unsafe {
            let _ = RegDeleteValueW(run, &h(RUN_VALUE));
            let _ = RegCloseKey(run);
        }
        if edit_path(&s, &s.dir, false)? {
            println!("PATH        removed {} ({label})", s.dir.display());
        }
        remove_dir(&s.dir)?;
        println!("removed     {} ({label})", s.dir.display());
    }
    if !found {
        println!("ncmd is not installed");
    }
    Ok(())
}

/// Delete the install directory. Files still in use (the running ncmd.exe, an old copy) can't be
/// deleted on Windows but can be renamed: move them into %TEMP% so the directory itself goes away.
fn remove_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let tmp = std::env::temp_dir();
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        if std::fs::remove_file(&p).is_err() {
            let dst = tmp.join(format!("ncmd-removed-{}-{}", std::process::id(), p.file_name().unwrap_or_default().to_string_lossy()));
            std::fs::rename(&p, &dst).with_context(|| format!("remove {}", p.display()))?;
        }
    }
    std::fs::remove_dir(dir).with_context(|| format!("remove {}", dir.display()))
}

