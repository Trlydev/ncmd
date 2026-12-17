//! Keyboard and mouse on Linux through the kernel's /dev/uinput (works on Wayland, X11 and the
//! console). Key names match Windows (`ctrl+shift+esc`, `win+d`, `volup`, `f13` …).
//! Unicode text goes through `wtype` (Wayland virtual keyboard) when available; exact cursor
//! positions come from the compositor.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;

use anyhow::{Context, Result, bail};

use super::{sys, wm};
use crate::cli::types::Button;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_HWHEEL: u16 = 6;
const REL_WHEEL: u16 = 8;
const REL_WHEEL_HI_RES: u16 = 11;
const REL_HWHEEL_HI_RES: u16 = 12;
const BTN_LEFT: u16 = 0x110;

// ioctl numbers from <linux/uinput.h>
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;

#[repr(C)]
struct UinputSetup {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputEvent {
    time: libc::timeval,
    kind: u16,
    code: u16,
    value: i32,
}

/// A virtual keyboard + mouse that exists while this value lives.
pub struct Device(File);

impl Device {
    pub fn new() -> Result<Device> {
        let f = OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open("/dev/uinput").map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                anyhow::anyhow!(
                    "no permission for /dev/uinput — add a udev rule once:\n  echo 'KERNEL==\"uinput\", GROUP=\"input\", MODE=\"0660\"' | sudo tee /etc/udev/rules.d/60-ncmd-uinput.rules\n  sudo udevadm control --reload && sudo udevadm trigger /dev/uinput\nand make sure you're in the input group (`sudo usermod -aG input $USER`, then log in again)"
                )
            } else if e.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!("/dev/uinput is missing — load the module: sudo modprobe uinput")
            } else {
                anyhow::anyhow!("open /dev/uinput: {e}")
            }
        })?;
        let fd = f.as_raw_fd();
        unsafe {
            for ev in [EV_KEY, EV_REL, EV_SYN] {
                libc::ioctl(fd, UI_SET_EVBIT, ev as libc::c_int);
            }
            for k in 1..=0x2ffu16 {
                if k < 256 || (0x110..=0x117).contains(&k) {
                    libc::ioctl(fd, UI_SET_KEYBIT, k as libc::c_int);
                }
            }
            for r in [REL_X, REL_Y, REL_WHEEL, REL_HWHEEL, REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES] {
                libc::ioctl(fd, UI_SET_RELBIT, r as libc::c_int);
            }
            let mut setup = UinputSetup { bustype: 0x06 /* BUS_VIRTUAL */, vendor: 0x6e63, product: 0x6d64, version: 1, name: [0; 80], ff_effects_max: 0 };
            let n = b"ncmd virtual input";
            setup.name[..n.len()].copy_from_slice(n);
            if libc::ioctl(fd, UI_DEV_SETUP, &setup) != 0 || libc::ioctl(fd, UI_DEV_CREATE) != 0 {
                bail!("creating the virtual input device failed: {}", std::io::Error::last_os_error());
            }
        }
        // the compositor (libinput) needs a moment to notice the new device
        std::thread::sleep(std::time::Duration::from_millis(200));
        Ok(Device(f))
    }

    fn emit(&mut self, kind: u16, code: u16, value: i32) -> Result<()> {
        let ev = InputEvent { time: libc::timeval { tv_sec: 0, tv_usec: 0 }, kind, code, value };
        let bytes = unsafe { std::slice::from_raw_parts(&ev as *const InputEvent as *const u8, size_of::<InputEvent>()) };
        self.0.write_all(bytes)?;
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        self.emit(EV_SYN, 0, 0)?;
        std::thread::sleep(std::time::Duration::from_millis(4));
        Ok(())
    }

    pub fn key(&mut self, code: u16, down: bool) -> Result<()> {
        self.emit(EV_KEY, code, down as i32)?;
        self.sync()
    }

    pub fn rel(&mut self, dx: i32, dy: i32) -> Result<()> {
        if dx != 0 {
            self.emit(EV_REL, REL_X, dx)?;
        }
        if dy != 0 {
            self.emit(EV_REL, REL_Y, dy)?;
        }
        self.sync()
    }

    /// `notches` > 0 = up / right; fractions use the high-resolution wheel (120 per notch).
    pub fn wheel(&mut self, notches: f32, horizontal: bool) -> Result<()> {
        let hi = (notches * 120.0).round() as i32;
        let (lo, hr) = if horizontal { (REL_HWHEEL, REL_HWHEEL_HI_RES) } else { (REL_WHEEL, REL_WHEEL_HI_RES) };
        self.emit(EV_REL, hr, hi)?;
        let whole = notches.trunc() as i32;
        if whole != 0 {
            self.emit(EV_REL, lo, whole)?;
        }
        self.sync()
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // let the last events reach the compositor before the device disappears
        std::thread::sleep(std::time::Duration::from_millis(60));
        unsafe {
            libc::ioctl(self.0.as_raw_fd(), UI_DEV_DESTROY);
        }
    }
}

// ------------------------------------------------------------------ key names

const SHIFT: u16 = 42;

/// Linux key code for a key name (US layout for single characters) and whether shift is needed.
fn key_code(name: &str) -> Option<(u16, bool)> {
    let n = name.to_lowercase();
    let k = match n.as_str() {
        "ctrl" | "control" | "lctrl" => 29,
        "rctrl" => 97,
        "shift" | "lshift" => 42,
        "rshift" => 54,
        "alt" | "menu" | "lalt" => 56,
        "ralt" | "altgr" => 100,
        "win" | "lwin" | "super" | "meta" => 125,
        "rwin" => 126,
        "apps" | "contextmenu" => 127,
        "enter" | "return" => 28,
        "tab" => 15,
        "esc" | "escape" => 1,
        "space" | "spacebar" => 57,
        "backspace" | "bs" | "back" => 14,
        "delete" | "del" => 111,
        "insert" | "ins" => 110,
        "home" => 102,
        "end" => 107,
        "pgup" | "pageup" | "prior" => 104,
        "pgdn" | "pagedown" | "next" => 109,
        "left" => 105,
        "up" => 103,
        "right" => 106,
        "down" => 108,
        "capslock" | "caps" => 58,
        "numlock" => 69,
        "scrolllock" => 70,
        "printscreen" | "prtsc" | "print" | "snapshot" => 99,
        "pause" | "break" => 119,
        "sleep" => 142,
        "volup" | "volumeup" => 115,
        "voldown" | "volumedown" => 114,
        "volmute" | "mute" => 113,
        "nexttrack" | "medianext" => 163,
        "prevtrack" | "mediaprev" => 165,
        "mediastop" | "stop" => 166,
        "playpause" | "play" | "mediaplay" => 164,
        "browserback" => 158,
        "browserforward" => 159,
        "browserrefresh" => 173,
        "browsersearch" => 217,
        "browserhome" => 172,
        "mail" => 155,
        "calculator" | "calc" => 140,
        "multiply" | "num*" => 55,
        "add" | "num+" => 78,
        "subtract" | "num-" => 74,
        "decimal" | "num." => 83,
        "divide" | "num/" => 98,
        "plus" => return Some((13, true)),
        "minus" => 12,
        "comma" => 51,
        "period" | "dot" => 52,
        _ => {
            if let Some(d) = n.strip_prefix("num").and_then(|d| d.parse::<usize>().ok()).filter(|d| *d <= 9) {
                return Some(([82, 79, 80, 81, 75, 76, 77, 71, 72, 73][d], false));
            }
            if let Some(f) = n.strip_prefix('f').and_then(|d| d.parse::<u16>().ok()).filter(|d| (1..=24).contains(d)) {
                return Some((match f {
                    1..=10 => 58 + f,
                    11 => 87,
                    12 => 88,
                    _ => 183 + (f - 13),
                }, false));
            }
            let mut cs = name.chars();
            let (Some(c), None) = (cs.next(), cs.next()) else { return None };
            // a letter in a combo (ctrl+z) means that letter on the user's layout
            if let Some(k) = super::xkb::map().and_then(|m| m.get(&c.to_ascii_lowercase()).or_else(|| m.get(&c))).filter(|k| !k.altgr) {
                return Some((k.code, k.shift || c.is_ascii_uppercase()));
            }
            return char_code(c);
        }
    };
    Some((k, false))
}

/// US-layout key for a printable ASCII character.
fn char_code(c: char) -> Option<(u16, bool)> {
    const ROW1: &str = "1234567890-=";
    const LETTERS: [(char, u16); 26] = [
        ('q', 16), ('w', 17), ('e', 18), ('r', 19), ('t', 20), ('y', 21), ('u', 22), ('i', 23), ('o', 24), ('p', 25),
        ('a', 30), ('s', 31), ('d', 32), ('f', 33), ('g', 34), ('h', 35), ('j', 36), ('k', 37), ('l', 38),
        ('z', 44), ('x', 45), ('c', 46), ('v', 47), ('b', 48), ('n', 49), ('m', 50),
    ];
    if let Some(&(_, k)) = LETTERS.iter().find(|(l, _)| *l == c.to_ascii_lowercase()) {
        return Some((k, c.is_ascii_uppercase()));
    }
    if let Some(i) = ROW1.find(c) {
        return Some((2 + i as u16, false));
    }
    if let Some(i) = "!@#$%^&*()_+".find(c) {
        return Some((2 + i as u16, true));
    }
    Some(match c {
        ' ' => (57, false),
        '\n' => (28, false),
        '\t' => (15, false),
        '[' => (26, false),
        ']' => (27, false),
        '{' => (26, true),
        '}' => (27, true),
        ';' => (39, false),
        ':' => (39, true),
        '\'' => (40, false),
        '"' => (40, true),
        '`' => (41, false),
        '~' => (41, true),
        '\\' => (43, false),
        '|' => (43, true),
        ',' => (51, false),
        '<' => (51, true),
        '.' => (52, false),
        '>' => (52, true),
        '/' => (53, false),
        '?' => (53, true),
        _ => return None,
    })
}

/// "ctrl+shift+esc", "ctrl++" → key codes in press order (shift added for shifted characters).
pub fn parse_combo(combo: &str) -> Result<Vec<u16>> {
    let raw: Vec<&str> = combo.split('+').collect();
    let mut parts: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        if raw[i].is_empty() {
            if raw.get(i + 1).is_some_and(|s| s.is_empty()) {
                parts.push("+");
                i += 1;
            }
        } else {
            parts.push(raw[i]);
        }
        i += 1;
    }
    let mut codes = Vec::new();
    for p in parts {
        let (k, shift) = key_code(p.trim()).with_context(|| format!("unknown key '{p}'"))?;
        if shift && !codes.contains(&SHIFT) {
            codes.push(SHIFT);
        }
        codes.push(k);
    }
    if codes.is_empty() {
        bail!("empty key combo");
    }
    Ok(codes)
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum KeyMode {
    Press,
    Down,
    Up,
}

pub fn key_combo(dev: &mut Device, combo: &str, mode: KeyMode, hold_ms: u64) -> Result<()> {
    let codes = parse_combo(combo)?;
    if mode != KeyMode::Up {
        for &c in &codes {
            dev.key(c, true)?;
        }
    }
    if mode == KeyMode::Press {
        crate::util::sleep_ms(hold_ms);
    }
    if mode != KeyMode::Down {
        for &c in codes.iter().rev() {
            dev.key(c, false)?;
        }
    }
    Ok(())
}

/// Type text: `wtype` (any Unicode, keyboard-layout independent) on Wayland when installed,
/// otherwise the virtual keyboard (ASCII, US layout).
pub fn type_text(text: &str, delay_ms: u64) -> Result<()> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() && sys::have("wtype") {
        let mut a = vec![];
        let d = delay_ms.to_string();
        if delay_ms > 0 {
            a.extend(["-d", d.as_str()]);
        }
        a.extend(["--", text]);
        // wtype decodes its arguments with the locale: make sure that's UTF-8 (SSH / service
        // environments often have plain "C")
        let o = std::process::Command::new("wtype").args(&a).env("LC_ALL", "C.UTF-8").output().context("run wtype")?;
        if !o.status.success() {
            bail!("wtype failed: {}", String::from_utf8_lossy(&o.stderr).trim());
        }
        return Ok(());
    }
    // X11: xdotool types through the active layout, any Unicode
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && sys::have("xdotool") {
        let d = delay_ms.max(1).to_string();
        let o = std::process::Command::new("xdotool").args(["type", "--delay", &d, "--", text]).output().context("run xdotool")?;
        if !o.status.success() {
            bail!("xdotool failed: {}", String::from_utf8_lossy(&o.stderr).trim());
        }
        return Ok(());
    }
    type_keys(text, delay_ms).map_err(|e| anyhow::anyhow!("{e:#} — install wtype (Wayland) for any text"))
}

const ALTGR: u16 = 100;

/// The key for a character on the desktop's layout (US table when the layout is US / unknown).
fn char_key(c: char) -> Option<super::xkb::Key> {
    match c {
        '\n' => return Some(super::xkb::Key { code: 28, shift: false, altgr: false }),
        '\t' => return Some(super::xkb::Key { code: 15, shift: false, altgr: false }),
        _ => {}
    }
    if let Some(m) = super::xkb::map() {
        return m.get(&c).copied();
    }
    char_code(c).map(|(code, shift)| super::xkb::Key { code, shift, altgr: false })
}

/// Type text with the kernel virtual keyboard (reaches everything, lock screens included), using
/// the desktop's keyboard layout.
pub fn type_keys(text: &str, delay_ms: u64) -> Result<()> {
    if let Some(c) = text.chars().find(|c| char_key(*c).is_none() && *c != '\r') {
        bail!("the virtual keyboard can't type '{c}' on this keyboard layout");
    }
    let mut dev = Device::new()?;
    for c in text.chars().filter(|c| *c != '\r') {
        let k = char_key(c).unwrap();
        if k.shift {
            dev.key(SHIFT, true)?;
        }
        if k.altgr {
            dev.key(ALTGR, true)?;
        }
        dev.key(k.code, true)?;
        dev.key(k.code, false)?;
        if k.altgr {
            dev.key(ALTGR, false)?;
        }
        if k.shift {
            dev.key(SHIFT, false)?;
        }
        crate::util::sleep_ms(delay_ms);
    }
    Ok(())
}

// ------------------------------------------------------------------ mouse

fn btn(b: Button) -> u16 {
    BTN_LEFT
        + match b {
            Button::Left => 0,
            Button::Right => 1,
            Button::Middle => 2,
            Button::X1 => 3,
            Button::X2 => 4,
        }
}

pub fn button(dev: &mut Device, b: Button, mode: KeyMode, clicks: u32) -> Result<()> {
    match mode {
        KeyMode::Down => dev.key(btn(b), true),
        KeyMode::Up => dev.key(btn(b), false),
        KeyMode::Press => {
            for i in 0..clicks.max(1) {
                if i > 0 {
                    crate::util::sleep_ms(40);
                }
                dev.key(btn(b), true)?;
                dev.key(btn(b), false)?;
            }
            Ok(())
        }
    }
}

/// Cursor position from the compositor (the kernel doesn't know it).
pub fn pos() -> Result<(i32, i32)> {
    wm::cursor_pos()
}

/// Absolute move via the compositor (exact pixels).
pub fn move_to(x: i32, y: i32) -> Result<()> {
    wm::move_cursor(x, y)
}

/// Relative move: exact through the compositor when it can tell us where the cursor is,
/// else a raw kernel motion (subject to pointer acceleration).
pub fn move_by(dx: i32, dy: i32) -> Result<()> {
    match wm::cursor_pos() {
        Ok((x, y)) => wm::move_cursor(x + dx, y + dy),
        Err(_) => Device::new()?.rel(dx, dy),
    }
}
