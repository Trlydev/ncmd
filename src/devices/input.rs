use std::mem::size_of;

use anyhow::{Result, bail};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::sleep_ms;

fn send(inputs: &[INPUT]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let n = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    debug!("input: SendInput {} event(s) -> {n} accepted", inputs.len());
    if n as usize != inputs.len() {
        debug!("input: SendInput error: {}", windows::core::Error::from_win32());
        bail!("SendInput was blocked (UIPI: target window is elevated? run ncmd as admin)");
    }
    Ok(())
}

// ---------------------------------------------------------------- keyboard

fn named_vk(name: &str) -> Option<u16> {
    let n = name.to_lowercase();
    Some(match n.as_str() {
        "ctrl" | "control" => 0x11,
        "lctrl" => 0xA2,
        "rctrl" => 0xA3,
        "shift" => 0x10,
        "lshift" => 0xA0,
        "rshift" => 0xA1,
        "alt" | "menu" => 0x12,
        "lalt" => 0xA4,
        "ralt" | "altgr" => 0xA5,
        "win" | "lwin" | "super" | "meta" => 0x5B,
        "rwin" => 0x5C,
        "apps" | "contextmenu" => 0x5D,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "esc" | "escape" => 0x1B,
        "space" | "spacebar" => 0x20,
        "backspace" | "bs" | "back" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pgup" | "pageup" | "prior" => 0x21,
        "pgdn" | "pagedown" | "next" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "capslock" | "caps" => 0x14,
        "numlock" => 0x90,
        "scrolllock" => 0x91,
        "printscreen" | "prtsc" | "print" | "snapshot" => 0x2C,
        "pause" | "break" => 0x13,
        "sleep" => 0x5F,
        "volup" | "volumeup" => 0xAF,
        "voldown" | "volumedown" => 0xAE,
        "volmute" | "mute" => 0xAD,
        "nexttrack" | "medianext" => 0xB0,
        "prevtrack" | "mediaprev" => 0xB1,
        "mediastop" | "stop" => 0xB2,
        "playpause" | "play" | "mediaplay" => 0xB3,
        "browserback" => 0xA6,
        "browserforward" => 0xA7,
        "browserrefresh" => 0xA8,
        "browsersearch" => 0xAA,
        "browserhome" => 0xAC,
        "mail" => 0xB4,
        "calculator" | "calc" => 0xB7,
        "multiply" | "num*" => 0x6A,
        "add" | "num+" => 0x6B,
        "subtract" | "num-" => 0x6D,
        "decimal" | "num." => 0x6E,
        "divide" | "num/" => 0x6F,
        "plus" => 0xBB,
        "minus" => 0xBD,
        "comma" => 0xBC,
        "period" | "dot" => 0xBE,
        _ => {
            if let Some(d) = n.strip_prefix("num").and_then(|d| d.parse::<u16>().ok()).filter(|d| *d <= 9) {
                0x60 + d
            } else if let Some(f) = n.strip_prefix('f').and_then(|d| d.parse::<u16>().ok()).filter(|d| (1..=24).contains(d)) {
                0x70 + f - 1
            } else {
                u16::from_str_radix(n.strip_prefix("0x")?, 16).ok()?
            }
        }
    })
}

/// Returns (vk, needs_shift). Single characters are mapped through the current keyboard layout.
fn key_vk(name: &str) -> Result<(u16, bool)> {
    if let Some(vk) = named_vk(name) {
        return Ok((vk, false));
    }
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_alphanumeric() {
            return Ok((c.to_ascii_uppercase() as u16, false));
        }
        let mut buf = [0u16; 2];
        let r = unsafe { VkKeyScanW(c.encode_utf16(&mut buf)[0]) };
        if r != -1 {
            return Ok(((r & 0xFF) as u16, (r >> 8) & 1 != 0));
        }
    }
    bail!("unknown key '{name}'")
}

fn is_extended(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2C | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5 | 0xA6..=0xB7)
}

fn kbd(vk: u16, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

pub fn parse_combo(combo: &str) -> Result<Vec<u16>> {
    // "ctrl+shift+esc", "ctrl++" (plus key), "win+d"
    // Splitting on '+' turns a literal plus key into two empty pieces.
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
    let mut vks = Vec::new();
    for p in parts {
        let (vk, shift) = key_vk(p.trim())?;
        if shift && !vks.contains(&0x10) {
            vks.push(0x10);
        }
        vks.push(vk);
    }
    if vks.is_empty() {
        bail!("empty key combo");
    }
    debug!("input: combo '{combo}' -> vk {:02X?}", vks);
    Ok(vks)
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum KeyMode {
    Press,
    Down,
    Up,
}

pub fn key_combo(combo: &str, mode: KeyMode, hold_ms: u64) -> Result<()> {
    let vks = parse_combo(combo)?;
    let down: Vec<INPUT> = vks.iter().map(|&v| kbd(v, false)).collect();
    let up: Vec<INPUT> = vks.iter().rev().map(|&v| kbd(v, true)).collect();
    match mode {
        KeyMode::Down => send(&down),
        KeyMode::Up => send(&up),
        KeyMode::Press if hold_ms == 0 => send(&[down, up].concat()),
        KeyMode::Press => {
            send(&down)?;
            sleep_ms(hold_ms);
            send(&up)
        }
    }
}

/// Types arbitrary Unicode text (emoji, CJK…) independent of the keyboard layout.
pub fn type_text(text: &str, delay_ms: u64) -> Result<()> {
    let mut batch = Vec::new();
    for c in text.chars() {
        let mut ins: Vec<INPUT> = match c {
            '\n' => vec![kbd(0x0D, false), kbd(0x0D, true)],
            '\r' => continue,
            '\t' => vec![kbd(0x09, false), kbd(0x09, true)],
            _ => {
                let mut buf = [0u16; 2];
                let mut v = Vec::new();
                for &u in c.encode_utf16(&mut buf).iter() {
                    for up in [false, true] {
                        let flags = KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
                        v.push(INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: u, dwFlags: flags, time: 0, dwExtraInfo: 0 },
                            },
                        });
                    }
                }
                v
            }
        };
        if delay_ms > 0 {
            send(&ins)?;
            sleep_ms(delay_ms);
        } else {
            batch.append(&mut ins);
        }
    }
    send(&batch)
}

// ---------------------------------------------------------------- mouse

#[derive(Copy, Clone, PartialEq, Eq, clap::ValueEnum)]
pub enum Button {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

fn mouse(flags: MOUSE_EVENT_FLAGS, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn btn(b: Button, up: bool) -> INPUT {
    let (d, u, data) = match b {
        Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        Button::X1 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
        Button::X2 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
    };
    mouse(if up { u } else { d }, data)
}

pub fn pos() -> Result<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p)? };
    Ok((p.x, p.y))
}

/// Physical pixels across the whole virtual desktop (process is per-monitor DPI aware).
pub fn move_to(x: i32, y: i32) -> Result<()> {
    unsafe { SetCursorPos(x, y)? };
    if crate::log::verbose() {
        let (ax, ay) = pos()?;
        debug!("input: SetCursorPos({x},{y}) -> cursor now ({ax},{ay}){}", if (ax, ay) != (x, y) { " MISMATCH (DPI or clipped)" } else { "" });
    }
    Ok(())
}

pub fn move_by(dx: i32, dy: i32) -> Result<()> {
    let (x, y) = pos()?;
    move_to(x + dx, y + dy)
}

pub fn button(b: Button, mode: KeyMode, clicks: u32) -> Result<()> {
    match mode {
        KeyMode::Down => send(&[btn(b, false)]),
        KeyMode::Up => send(&[btn(b, true)]),
        KeyMode::Press => {
            let mut v = Vec::new();
            for _ in 0..clicks.max(1) {
                v.push(btn(b, false));
                v.push(btn(b, true));
            }
            send(&v)
        }
    }
}

/// `notches` > 0 scrolls up / right. Fractional notches are supported for smooth-scroll apps.
pub fn scroll(notches: f32, horizontal: bool) -> Result<()> {
    let delta = (notches * WHEEL_DELTA as f32).round() as i32;
    send(&[mouse(if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL }, delta)])
}

pub fn drag(from: (i32, i32), to: (i32, i32), b: Button, duration_ms: u64) -> Result<()> {
    move_to(from.0, from.1)?;
    sleep_ms(30);
    send(&[btn(b, false)])?;
    let steps = (duration_ms / 10).max(2) as i32;
    for i in 1..=steps {
        let x = from.0 + (to.0 - from.0) * i / steps;
        let y = from.1 + (to.1 - from.1) * i / steps;
        move_to(x, y)?;
        sleep_ms(10);
    }
    send(&[btn(b, true)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        assert_eq!(parse_combo("ctrl+shift+esc").unwrap(), [0x11, 0x10, 0x1B]);
        assert_eq!(parse_combo("win+d").unwrap(), [0x5B, b'D' as u16]);
        assert_eq!(parse_combo("F12").unwrap(), [0x7B]);
        assert_eq!(parse_combo("f24").unwrap(), [0x87]);
        assert_eq!(parse_combo("num7").unwrap(), [0x67]);
        assert_eq!(parse_combo("0xAF").unwrap(), [0xAF]);
        assert_eq!(parse_combo("alt+f4").unwrap(), [0x12, 0x73]);
        assert!(parse_combo("ctrl+nosuchkey").is_err());
        assert!(parse_combo("").is_err());
    }
}
