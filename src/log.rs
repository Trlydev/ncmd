//! File logging for field-testing.
//!
//! * Always: one INFO line per invocation (args, result, duration) + every error, appended to
//!   `%LOCALAPPDATA%\ncmd\ncmd.log` (override with NCMD_LOG_FILE, disable with NCMD_NO_LOG=1).
//! * `-v` / `--verbose` or NCMD_VERBOSE=1: DEBUG trace of every Windows API step, also echoed to stderr.
//! * Rotates to `ncmd.log.1` past 1 MiB.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::{PCWSTR, w};

static FILE: Mutex<Option<File>> = Mutex::new(None);
static VERBOSE: AtomicBool = AtomicBool::new(false);
const MAX_SIZE: u64 = 1024 * 1024;

pub fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

pub fn path() -> PathBuf {
    if let Some(p) = std::env::var_os("NCMD_LOG_FILE") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("ncmd").join("ncmd.log")
}

fn env_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty() && v != "0")
}

pub fn init(verbose_flag: bool) {
    VERBOSE.store(verbose_flag || env_on("NCMD_VERBOSE"), Ordering::Relaxed);
    if env_on("NCMD_NO_LOG") {
        return;
    }
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > MAX_SIZE) {
        let _ = std::fs::rename(&p, p.with_extension("log.1"));
    }
    if let Ok(f) = OpenOptions::new().create(true).append(true).open(&p) {
        *FILE.lock().unwrap() = Some(f);
    }
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("PANIC: {info}");
        write("ERROR", &msg);
        eprintln!("ncmd: {msg}\nlog: {}", path().display());
    }));
}

fn timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

pub fn write(level: &str, msg: &str) {
    let debug = level == "DEBUG";
    if debug && !verbose() {
        return;
    }
    if debug {
        eprintln!("[debug] {msg}");
    }
    if let Some(f) = FILE.lock().unwrap().as_mut() {
        let _ = writeln!(f, "{} {:5} [{}] {}", timestamp(), level, std::process::id(), msg);
    }
}

#[macro_export]
macro_rules! debug {
    ($($t:tt)*) => { if $crate::log::verbose() { $crate::log::write("DEBUG", &format!($($t)*)) } };
}
#[macro_export]
macro_rules! info {
    ($($t:tt)*) => { $crate::log::write("INFO", &format!($($t)*)) };
}
#[macro_export]
macro_rules! warn {
    ($($t:tt)*) => { $crate::log::write("WARN", &format!($($t)*)) };
}
#[macro_export]
macro_rules! error {
    ($($t:tt)*) => { $crate::log::write("ERROR", &format!($($t)*)) };
}

fn reg_str(name: PCWSTR) -> String {
    let mut buf = [0u16; 128];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if r.is_ok() { crate::util::from_wide(&buf) } else { "?".into() }
}

pub fn os_version() -> String {
    format!(
        "{} {} build {}",
        reg_str(w!("ProductName")),
        reg_str(w!("DisplayVersion")),
        reg_str(w!("CurrentBuild"))
    )
}

/// `ncmd log show` — last `n` lines.
pub fn tail(n: usize) -> std::io::Result<String> {
    let s = std::fs::read_to_string(path())?;
    let lines: Vec<&str> = s.lines().collect();
    Ok(lines[lines.len().saturating_sub(n)..].join("\n"))
}

pub fn clear() -> std::io::Result<()> {
    *FILE.lock().unwrap() = None;
    std::fs::write(path(), "")?;
    let _ = std::fs::remove_file(path().with_extension("log.1"));
    Ok(())
}
