//! Brightness and input source on Linux: external monitors over DDC/CI through the kernel's
//! /dev/i2c-* (same protocol as on Windows), laptop panels through /sys/class/backlight + logind.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::sys;
use crate::common::monitor_input::{input_name, parse_input};

const I2C_SLAVE: libc::c_ulong = 0x0703;
const DDC_ADDR: libc::c_ulong = 0x37;

/// A connected display: connector name (e.g. "DP-1") and its DDC bus.
struct Display {
    connector: String,
    bus: PathBuf,
}

/// Connected DRM connectors and their /dev/i2c-N (the `ddc` link, or an i2c-N child).
fn displays() -> Vec<Display> {
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir("/sys/class/drm") else { return v };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        // card0-DP-1 (connectors only, not card0 / renderD128)
        let Some((_, conn)) = name.split_once('-') else { continue };
        let p = e.path();
        if std::fs::read_to_string(p.join("status")).map(|s| s.trim() != "connected").unwrap_or(true) {
            continue;
        }
        let i2c = std::fs::read_link(p.join("ddc"))
            .ok()
            .and_then(|l| l.file_name().map(|n| n.to_string_lossy().to_string()))
            .or_else(|| {
                std::fs::read_dir(&p).ok()?.flatten().map(|c| c.file_name().to_string_lossy().to_string()).find(|n| n.starts_with("i2c-"))
            });
        if let Some(bus) = i2c {
            v.push(Display { connector: conn.to_string(), bus: PathBuf::from("/dev").join(bus) });
        }
    }
    v
}

/// Extra hint when the kernel exposes no i2c device nodes at all.
fn i2c_hint() -> &'static str {
    let any = std::fs::read_dir("/dev").map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("i2c-"))).unwrap_or(false);
    if any { "" } else { " — no /dev/i2c-* devices: load the i2c-dev module (sudo modprobe i2c-dev)" }
}

fn open_bus(d: &Display) -> Result<File> {
    let f = OpenOptions::new().read(true).write(true).open(&d.bus).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => anyhow::anyhow!("no permission for {} — add yourself to the i2c group (`sudo usermod -aG i2c $USER`, log in again)", d.bus.display()),
        std::io::ErrorKind::NotFound => anyhow::anyhow!("{} is missing — load the i2c-dev module: sudo modprobe i2c-dev", d.bus.display()),
        _ => anyhow::anyhow!("open {}: {e}", d.bus.display()),
    })?;
    if unsafe { libc::ioctl(f.as_raw_fd(), I2C_SLAVE, DDC_ADDR) } != 0 {
        bail!("{}: can't address the monitor", d.bus.display());
    }
    Ok(f)
}

fn checksum(first: u8, bytes: &[u8]) -> u8 {
    bytes.iter().fold(first, |a, b| a ^ b)
}

/// DDC/CI "get VCP feature" → (current, max).
fn get_vcp(f: &mut File, code: u8) -> Result<(u16, u16)> {
    let mut msg = vec![0x51, 0x82, 0x01, code];
    msg.push(checksum(0x6e, &msg));
    f.write_all(&msg)?;
    std::thread::sleep(std::time::Duration::from_millis(50)); // DDC/CI minimum reply delay
    let mut r = [0u8; 11];
    f.read_exact(&mut r).context("no DDC/CI reply (DDC/CI disabled in the monitor's menu?)")?;
    if r[2] != 0x02 || r[4] != code {
        bail!("unexpected DDC/CI reply");
    }
    if r[3] != 0 {
        bail!("the monitor doesn't support this setting (VCP 0x{code:02x})");
    }
    if checksum(0x50, &r[..10]) != r[10] {
        bail!("DDC/CI reply checksum mismatch");
    }
    Ok((u16::from_be_bytes([r[8], r[9]]), u16::from_be_bytes([r[6], r[7]])))
}

fn set_vcp(f: &mut File, code: u8, value: u16) -> Result<()> {
    let [hi, lo] = value.to_be_bytes();
    let mut msg = vec![0x51, 0x84, 0x03, code, hi, lo];
    msg.push(checksum(0x6e, &msg));
    f.write_all(&msg)?;
    std::thread::sleep(std::time::Duration::from_millis(50));
    Ok(())
}

// ------------------------------------------------------------------ brightness

#[derive(Serialize)]
pub struct Brightness {
    pub source: String,
    pub percent: u32,
}

fn backlights() -> Vec<(String, u32, u32)> {
    let Ok(rd) = std::fs::read_dir("/sys/class/backlight") else { return vec![] };
    rd.flatten()
        .filter_map(|e| {
            let p = e.path();
            let cur = std::fs::read_to_string(p.join("brightness")).ok()?.trim().parse().ok()?;
            let max = std::fs::read_to_string(p.join("max_brightness")).ok()?.trim().parse().ok()?;
            Some((e.file_name().to_string_lossy().to_string(), cur, max))
        })
        .collect()
}

pub fn get_brightness(index: Option<usize>) -> Result<Vec<Brightness>> {
    let mut out = Vec::new();
    if index.is_none() {
        for (name, cur, max) in backlights() {
            out.push(Brightness { source: format!("internal ({name})"), percent: cur * 100 / max.max(1) });
        }
    }
    let mut errs = Vec::new();
    for (i, d) in displays().iter().enumerate() {
        if index.is_some_and(|x| x != i) {
            continue;
        }
        match open_bus(d).and_then(|mut f| get_vcp(&mut f, 0x10)) {
            Ok((cur, max)) => out.push(Brightness { source: format!("monitor {i} (DDC/CI) {}", d.connector), percent: cur as u32 * 100 / (max.max(1) as u32) }),
            Err(e) => errs.push(format!("{}: {e:#}", d.connector)),
        }
    }
    if out.is_empty() {
        bail!(
            "no brightness-controllable display (laptop panel or monitor with DDC/CI enabled){}",
            if errs.is_empty() { i2c_hint().to_string() } else { format!(" — {}", errs.join("; ")) }
        );
    }
    Ok(out)
}

/// Returns how many displays were changed.
pub fn set_brightness(index: Option<usize>, pct: i32, relative: bool) -> Result<usize> {
    let mut n = 0;
    let mut errs: Vec<String> = Vec::new();
    if index.is_none() {
        for (name, cur, max) in backlights() {
            let now = (cur * 100 / max.max(1)) as i32;
            let t = if relative { now + pct } else { pct }.clamp(0, 100) as u32;
            let raw = (t * max / 100).to_string();
            // logind lets the logged-in user set it without root
            match sys::run("busctl", &["call", "org.freedesktop.login1", "/org/freedesktop/login1/session/auto", "org.freedesktop.login1.Session", "SetBrightness", "ssu", "backlight", &name, &raw]) {
                Ok(_) => n += 1,
                Err(e) => warn!("brightness: {name}: {e:#}"),
            }
        }
    }
    for (i, d) in displays().iter().enumerate() {
        if index.is_some_and(|x| x != i) {
            continue;
        }
        let r = open_bus(d).and_then(|mut f| {
            let (cur, max) = get_vcp(&mut f, 0x10)?;
            let now = cur as i32 * 100 / max.max(1) as i32;
            let t = if relative { now + pct } else { pct }.clamp(0, 100);
            let raw = (t as u32 * max as u32 / 100) as u16;
            set_vcp(&mut f, 0x10, raw)?;
            // some monitors acknowledge and ignore it (brightness locked by a picture mode)
            if raw != cur && get_vcp(&mut f, 0x10).is_ok_and(|(c, _)| c == cur) {
                bail!("accepted the brightness command but didn't change — probably locked by the picture mode (HDR, dynamic contrast, eco)");
            }
            Ok(())
        });
        match r {
            Ok(()) => n += 1,
            Err(e) => {
                debug!("ddc: {}: {e:#}", d.connector);
                errs.push(format!("{}: {e:#}", d.connector));
            }
        }
    }
    if n == 0 {
        if let Some(e) = errs.iter().find(|e| e.contains("didn't change")) {
            bail!("{e}");
        }
        bail!("no brightness-controllable display found{}", i2c_hint());
    }
    Ok(n)
}

// ------------------------------------------------------------------ input source

#[derive(Serialize)]
pub struct InputInfo {
    pub monitor: usize,
    pub name: String,
    pub current: String,
    pub current_code: u32,
    pub supported: Vec<String>,
}

pub fn get_inputs(index: Option<usize>) -> Result<Vec<InputInfo>> {
    let mut out = Vec::new();
    for (i, d) in displays().iter().enumerate() {
        if index.is_some_and(|x| x != i) {
            continue;
        }
        if let Ok((cur, _)) = open_bus(d).and_then(|mut f| get_vcp(&mut f, 0x60)) {
            let c = cur as u32 & 0xff;
            out.push(InputInfo { monitor: i, name: d.connector.clone(), current: input_name(c), current_code: c, supported: vec![] });
        }
    }
    if out.is_empty() {
        bail!("no monitor answers DDC/CI input queries (enable DDC/CI in the monitor's on-screen menu; laptop panels and TVs usually can't){}", i2c_hint());
    }
    Ok(out)
}

pub fn set_input(index: Option<usize>, spec: &str) -> Result<String> {
    let code = parse_input(spec)?;
    let cands: Vec<(usize, Display)> = displays()
        .into_iter()
        .enumerate()
        .filter(|(i, _)| index.is_none_or(|x| x == *i))
        .filter(|(_, d)| open_bus(d).and_then(|mut f| get_vcp(&mut f, 0x60)).is_ok())
        .collect();
    match cands.as_slice() {
        [] => bail!("no monitor answers DDC/CI (enable DDC/CI in the monitor's on-screen menu){}", i2c_hint()),
        [(i, d)] => {
            set_vcp(&mut open_bus(d)?, 0x60, code as u16)?;
            Ok(format!("monitor {i} ({}) -> {}", d.connector, input_name(code)))
        }
        many => bail!(
            "{} monitors support input switching; pick one with -m: {}",
            many.len(),
            many.iter().map(|(i, d)| format!("{i} = {}", d.connector)).collect::<Vec<_>>().join(", ")
        ),
    }
}
