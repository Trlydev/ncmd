//! Global hotkeys: `ncmd hotkey add ctrl+alt+m vol mute`. Stored in %APPDATA%\ncmd\hotkeys.json,
//! registered by the desktop agent (RegisterHotKey on its hotkey thread), which runs the ncmd
//! command when the key is pressed.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::Sender;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Serialize, Deserialize, Clone)]
pub struct Hotkey {
    pub keys: String,
    pub command: String,
}

#[derive(Serialize, Deserialize, Default)]
struct Config {
    hotkeys: Vec<Hotkey>,
}

fn path() -> Result<PathBuf> {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).context("%APPDATA% not set")?;
    Ok(base.join("ncmd").join("hotkeys.json"))
}

fn load() -> Result<Config> {
    let p = path()?;
    match std::fs::read_to_string(&p) {
        Ok(s) => serde_json::from_str(&s).with_context(|| format!("{} is not valid", p.display())),
        Err(_) => Ok(Config::default()),
    }
}

fn save(c: &Config) -> Result<()> {
    let p = path()?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(&p, serde_json::to_string_pretty(c)?).with_context(|| format!("write {}", p.display()))
}

/// "ctrl+alt+m" -> (modifiers, vk), plus the normalized spelling.
pub fn parse_keys(keys: &str) -> Result<(HOT_KEY_MODIFIERS, u32, String)> {
    let vks = crate::input::parse_combo(keys)?;
    let mut mods = MOD_NOREPEAT;
    let mut key = None;
    for vk in vks {
        match vk {
            0x10 | 0xA0 | 0xA1 => mods |= MOD_SHIFT,
            0x11 | 0xA2 | 0xA3 => mods |= MOD_CONTROL,
            0x12 | 0xA4 | 0xA5 => mods |= MOD_ALT,
            0x5B | 0x5C => mods |= MOD_WIN,
            k if key.is_none() => key = Some(k),
            _ => bail!("'{keys}': a hotkey is modifiers plus ONE key, e.g. ctrl+alt+m"),
        }
    }
    let vk = key.with_context(|| format!("'{keys}' has no key besides modifiers"))?;
    let is_media_or_f = matches!(vk, 0x70..=0x87 | 0xA6..=0xB7 | 0x2C | 0x13 | 0x91);
    if mods == MOD_NOREPEAT && !is_media_or_f {
        bail!("'{keys}' needs a modifier (ctrl / alt / shift / win) — only F-keys and media keys work alone");
    }
    let mut norm = Vec::new();
    for (m, n) in [(MOD_CONTROL, "ctrl"), (MOD_ALT, "alt"), (MOD_SHIFT, "shift"), (MOD_WIN, "win")] {
        if mods.contains(m) {
            norm.push(n.to_string());
        }
    }
    norm.push(keys.rsplit('+').next().unwrap_or(keys).trim().to_lowercase());
    Ok((mods, vk as u32, norm.join("+")))
}

/// Quote args so `util::split_line` gives them back unchanged.
fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|a| if a.is_empty() || a.contains([' ', '"', '\'']) { format!("\"{}\"", a.replace('"', "\\\"")) } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Add or replace. Validates the keys and that the command parses. Returns the normalized keys.
pub fn add(keys: &str, command: &[String]) -> Result<String> {
    let (_, _, norm) = parse_keys(keys)?;
    let args: Vec<String> = match command {
        [one] if one.contains(' ') => crate::util::split_line(one), // `hotkey add x "vol mute"`
        many => many.to_vec(),
    };
    let args: Vec<String> = match args.first().map(|a| a.to_lowercase()) {
        Some(f) if f == "ncmd" || f == "ncmd.exe" => args[1..].to_vec(),
        _ => args,
    };
    if args.is_empty() {
        bail!("give the ncmd command to run, e.g. `ncmd hotkey add {norm} vol mute`");
    }
    crate::check_args(&args).with_context(|| format!("`ncmd {}` is not a valid command", args.join(" ")))?;
    let mut c = load()?;
    c.hotkeys.retain(|h| parse_keys(&h.keys).map(|x| x.2).unwrap_or_default() != norm);
    c.hotkeys.push(Hotkey { keys: norm.clone(), command: join_args(&args) });
    save(&c)?;
    Ok(norm)
}

pub fn remove(keys: &str) -> Result<bool> {
    let (_, _, norm) = parse_keys(keys)?;
    let mut c = load()?;
    let before = c.hotkeys.len();
    c.hotkeys.retain(|h| parse_keys(&h.keys).map(|x| x.2).unwrap_or_default() != norm);
    save(&c)?;
    Ok(c.hotkeys.len() != before)
}

pub fn list() -> Result<Vec<Hotkey>> {
    Ok(load()?.hotkeys)
}

pub fn config_path() -> String {
    path().map(|p| p.display().to_string()).unwrap_or_default()
}

// ------------------------------------------------------------------ agent side

const WM_RELOAD: u32 = WM_APP + 1;
static THREAD: Mutex<u32> = Mutex::new(0);
static REPLY: Mutex<Option<Sender<String>>> = Mutex::new(None);

/// Start the hotkey thread (agent only).
pub fn start_thread() {
    std::thread::spawn(|| unsafe {
        *THREAD.lock().unwrap() = windows::Win32::System::Threading::GetCurrentThreadId();
        let mut active: Vec<Hotkey> = Vec::new();
        let report = register_all(&mut active);
        info!("hotkeys: {}", report.replace('\n', "; "));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                WM_HOTKEY => {
                    if let Some(h) = active.get(msg.wParam.0) {
                        info!("hotkey {} -> ncmd {}", h.keys, h.command);
                        if let Err(e) = run(&h.command) {
                            error!("hotkey {}: {e:#}", h.keys);
                        }
                    }
                }
                WM_RELOAD => {
                    let r = register_all(&mut active);
                    info!("hotkeys reloaded: {}", r.replace('\n', "; "));
                    if let Some(tx) = REPLY.lock().unwrap().take() {
                        let _ = tx.send(r);
                    }
                }
                _ => {}
            }
        }
    });
}

/// (Re)register every hotkey from the config. Returns a human-readable report, one line each.
fn register_all(active: &mut Vec<Hotkey>) -> String {
    unsafe {
        for i in 0..active.len() {
            let _ = UnregisterHotKey(None, i as i32);
        }
    }
    active.clear();
    let cfg = match load() {
        Ok(c) => c,
        Err(e) => return format!("could not read hotkeys: {e:#}"),
    };
    if cfg.hotkeys.is_empty() {
        return "no hotkeys configured".into();
    }
    let mut lines = Vec::new();
    for h in cfg.hotkeys {
        let line = match parse_keys(&h.keys) {
            Err(e) => format!("{:<18} invalid: {e}", h.keys),
            Ok((mods, vk, _)) => match unsafe { RegisterHotKey(None, active.len() as i32, mods, vk) } {
                Ok(()) => {
                    let l = format!("{:<18} ok      ncmd {}", h.keys, h.command);
                    active.push(h);
                    l
                }
                Err(_) => format!("{:<18} FAILED  already used by another program or by Windows", h.keys),
            },
        };
        lines.push(line);
    }
    lines.join("\n")
}

fn run(command: &str) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let args = crate::util::split_line(command);
    crate::util::stdio_not_inheritable();
    std::process::Command::new(std::env::current_exe()?)
        .args(&args)
        .env("NCMD_RELAYED", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()?;
    Ok(())
}

/// Called by the agent's pipe handler: reload on the hotkey thread and wait for its report.
pub fn reload_and_report() -> String {
    let tid = *THREAD.lock().unwrap();
    if tid == 0 {
        return "hotkey thread not running".into();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    *REPLY.lock().unwrap() = Some(tx);
    unsafe {
        let _ = PostThreadMessageW(tid, WM_RELOAD, WPARAM(0), LPARAM(0));
    }
    rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_else(|_| "hotkey thread did not answer".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let (m, vk, n) = parse_keys("Ctrl+Alt+M").unwrap();
        assert!(m.contains(MOD_CONTROL) && m.contains(MOD_ALT) && vk == b'M' as u32 && n == "ctrl+alt+m");
        assert_eq!(parse_keys("alt+ctrl+m").unwrap().2, "ctrl+alt+m");
        assert!(parse_keys("f13").is_ok());
        assert!(parse_keys("playpause").is_ok());
        assert!(parse_keys("m").is_err());
        assert!(parse_keys("ctrl+a+b").is_err());
        assert!(parse_keys("ctrl+alt").is_err());
    }

    #[test]
    fn quoting_roundtrip() {
        let a = vec!["msgbox".to_string(), "hello world".to_string(), "--title".to_string(), "x".to_string()];
        assert_eq!(crate::util::split_line(&join_args(&a)), a);
    }
}
