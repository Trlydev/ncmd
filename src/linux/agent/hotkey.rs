//! Global hotkeys on Linux: `ncmd hotkey add ctrl+alt+m vol mute`. Same hotkeys.json as on
//! Windows (~/.config/ncmd/hotkeys.json). The agent registers them where the desktop allows it:
//! - Hyprland / sway: real compositor key binds (exclusive, like Windows' RegisterHotKey), made
//!   over IPC by key code, so they don't depend on key names; removed again when the agent stops.
//! - niri, X11 and other desktops: the agent watches the keyboards (evdev) and runs the command;
//!   that needs membership in the `input` group, and the key also reaches the focused app.

use std::collections::HashSet;
use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::linux::wm::{self, Wm};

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
    Ok(ncmd_client::config_dir()?.join("hotkeys.json"))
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

const CTRL: u8 = 1;
const ALT: u8 = 2;
const SHIFT: u8 = 4;
const SUPER: u8 = 8;

fn modifier(code: u16) -> Option<u8> {
    match code {
        29 | 97 => Some(CTRL),
        56 | 100 => Some(ALT),
        42 | 54 => Some(SHIFT),
        125 | 126 => Some(SUPER),
        _ => None,
    }
}

/// "ctrl+alt+m" -> (modifiers, evdev key code, normalized spelling).
pub fn parse_keys(keys: &str) -> Result<(u8, u16, String)> {
    let mut mods = 0u8;
    let mut key = None;
    for code in crate::linux::input::parse_combo(keys)? {
        match modifier(code) {
            Some(m) => mods |= m,
            None if key.is_none() => key = Some(code),
            None => bail!("'{keys}': a hotkey is modifiers plus ONE key, e.g. ctrl+alt+m"),
        }
    }
    let code = key.with_context(|| format!("'{keys}' has no key besides modifiers"))?;
    // F-keys, media / volume keys, Print, Pause, Scroll Lock may stand alone
    let alone_ok = matches!(code, 59..=68 | 87 | 88 | 183..=194 | 113..=115 | 163..=166 | 99 | 119 | 70 | 142 | 140 | 155 | 158 | 159 | 172 | 173 | 217);
    if mods == 0 && !alone_ok {
        bail!("'{keys}' needs a modifier (ctrl / alt / shift / super) — only F-keys and media keys work alone");
    }
    let mut norm: Vec<String> = [(CTRL, "ctrl"), (ALT, "alt"), (SHIFT, "shift"), (SUPER, "super")].iter().filter(|(m, _)| mods & m != 0).map(|(_, n)| n.to_string()).collect();
    norm.push(keys.rsplit('+').next().unwrap_or(keys).trim().to_lowercase());
    Ok((mods, code, norm.join("+")))
}

/// Quote args so `util::split_line` gives them back unchanged.
fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|a| if a.is_empty() || a.contains([' ', '"', '\'']) { format!("\"{}\"", a.replace('"', "\\\"")) } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

fn same_keys(a: &str, b: &str) -> bool {
    match (parse_keys(a), parse_keys(b)) {
        (Ok(x), Ok(y)) => (x.0, x.1) == (y.0, y.1),
        _ => a.eq_ignore_ascii_case(b),
    }
}

pub fn add(keys: &str, command: &[String]) -> Result<String> {
    let (_, _, norm) = parse_keys(keys)?;
    let args: Vec<String> = match command {
        [one] if one.contains(' ') => crate::util::split_line(one), // `hotkey add x "vol mute"`
        many => many.to_vec(),
    };
    let args: Vec<String> = match args.first().map(|a| a.to_lowercase()) {
        Some(f) if f == "ncmd" => args[1..].to_vec(),
        _ => args,
    };
    if args.is_empty() {
        bail!("give the ncmd command to run, e.g. `ncmd hotkey add {norm} vol mute`");
    }
    crate::check_args(&args).with_context(|| format!("`ncmd {}` is not a valid command", args.join(" ")))?;
    let mut c = load()?;
    c.hotkeys.retain(|h| !same_keys(&h.keys, &norm));
    c.hotkeys.push(Hotkey { keys: norm.clone(), command: join_args(&args) });
    save(&c)?;
    Ok(norm)
}

pub fn remove(keys: &str) -> Result<bool> {
    parse_keys(keys)?;
    let mut c = load()?;
    let before = c.hotkeys.len();
    c.hotkeys.retain(|h| !same_keys(&h.keys, keys));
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

/// A registered hotkey: modifiers, evdev code, command line, and how it was registered.
#[derive(Clone)]
struct Bind {
    mods: u8,
    code: u16,
    command: String,
    via: Via,
}

#[derive(Clone, Copy, PartialEq)]
enum Via {
    HyprLua,
    HyprClassic,
    Sway,
    Evdev,
}

static ACTIVE: Mutex<Vec<Bind>> = Mutex::new(Vec::new());

fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+=:,@%".contains(c)) { s.to_string() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

/// The shell line a compositor runs for a hotkey.
fn shell_line(command: &str) -> String {
    let exe = super::agent_exe();
    std::iter::once(exe.display().to_string()).chain(crate::util::split_line(command)).map(|a| sh_quote(&a)).collect::<Vec<_>>().join(" ")
}

fn hypr_mods(m: u8) -> Vec<&'static str> {
    [(CTRL, "CTRL"), (ALT, "ALT"), (SHIFT, "SHIFT"), (SUPER, "SUPER")].iter().filter(|(b, _)| m & b != 0).map(|(_, n)| *n).collect()
}

fn hyprctl(args: &[&str]) -> Result<()> {
    let o = crate::linux::sys::run("hyprctl", args)?;
    let o = o.trim();
    if o != "ok" && !o.is_empty() {
        bail!("Hyprland: {o}");
    }
    Ok(())
}

fn lua_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"))
}

/// Hyprland Lua bind spec: "CTRL + ALT + code:58" (xkb key code = evdev + 8).
fn hypr_lua_keys(b: &Bind) -> String {
    let mut p = hypr_mods(b.mods);
    let k = format!("code:{}", b.code + 8);
    p.push(&k);
    p.join(" + ")
}

fn sway_keys(b: &Bind) -> String {
    let mut p: Vec<String> = [(CTRL, "Ctrl"), (ALT, "Mod1"), (SHIFT, "Shift"), (SUPER, "Mod4")].iter().filter(|(m, _)| b.mods & m != 0).map(|(_, n)| n.to_string()).collect();
    p.push((b.code + 8).to_string());
    p.join("+")
}

fn unbind(b: &Bind) -> Result<()> {
    match b.via {
        Via::HyprLua => hyprctl(&["eval", &format!("hl.unbind({})", lua_str(&hypr_lua_keys(b)))]),
        Via::HyprClassic => hyprctl(&["keyword", "unbind", &format!("{},code:{}", hypr_mods(b.mods).join(" "), b.code + 8)]),
        Via::Sway => crate::linux::sys::run("swaymsg", &["--", "unbindcode", &sway_keys(b)]).map(|_| ()),
        Via::Evdev => Ok(()),
    }
}

fn bind(b: &Bind) -> Result<()> {
    let _ = unbind(b); // a leftover from an agent that was killed would fire twice
    match b.via {
        Via::HyprLua => hyprctl(&["eval", &format!("hl.bind({}, hl.dsp.exec_cmd({}))", lua_str(&hypr_lua_keys(b)), lua_str(&shell_line(&b.command)))]),
        Via::HyprClassic => hyprctl(&["keyword", "bind", &format!("{},code:{},exec,{}", hypr_mods(b.mods).join(" "), b.code + 8, shell_line(&b.command))]),
        Via::Sway => {
            let o = crate::linux::sys::run("swaymsg", &["--", "bindcode", "--no-warn", &sway_keys(b), "exec", &shell_line(&b.command)])?;
            if o.contains("\"success\": false") || o.contains("Error") {
                bail!("sway: {}", o.trim());
            }
            Ok(())
        }
        Via::Evdev => evdev_start(),
    }
}

fn backend() -> Via {
    match wm::detect() {
        Wm::Hyprland => {
            if crate::linux::sys::run("hyprctl", &["dispatch", "hl.dsp.no_op()"]).is_ok_and(|o| o.trim() == "ok") {
                Via::HyprLua
            } else {
                Via::HyprClassic
            }
        }
        Wm::Sway => Via::Sway,
        _ => Via::Evdev,
    }
}

/// (Re)register every hotkey from the config. Returns a report, one line per hotkey.
fn register_all() -> String {
    let mut active = ACTIVE.lock().unwrap();
    for b in active.drain(..) {
        let _ = unbind(&b);
    }
    let cfg = match load() {
        Ok(c) => c,
        Err(e) => return format!("could not read hotkeys: {e:#}"),
    };
    if cfg.hotkeys.is_empty() {
        return "no hotkeys configured".into();
    }
    let via = backend();
    let how = match via {
        Via::HyprLua | Via::HyprClassic => "Hyprland bind",
        Via::Sway => "sway bind",
        Via::Evdev => "keyboard watch",
    };
    let mut lines = Vec::new();
    for h in cfg.hotkeys {
        let line = match parse_keys(&h.keys) {
            Err(e) => format!("{:<18} invalid: {e}", h.keys),
            Ok((mods, code, _)) => {
                let b = Bind { mods, code, command: h.command.clone(), via };
                // evdev binds must be in the list before its reader looks them up
                active.push(b.clone());
                match bind(&b) {
                    Ok(()) => format!("{:<18} ok      ncmd {}   ({how})", h.keys, h.command),
                    Err(e) => {
                        active.pop();
                        format!("{:<18} FAILED  {e:#}", h.keys)
                    }
                }
            }
        };
        lines.push(line);
    }
    lines.join("\n")
}

/// Agent start: register the hotkeys.
pub fn start() {
    let r = register_all();
    info!("hotkeys: {}", r.replace('\n', "; "));
}

pub fn reload_and_report() -> String {
    let r = register_all();
    info!("hotkeys reloaded: {}", r.replace('\n', "; "));
    r
}

/// Agent exit: remove the compositor binds again.
pub fn shutdown() {
    for b in ACTIVE.lock().unwrap().drain(..) {
        let _ = unbind(&b);
    }
}

fn run(command: &str) {
    let args = crate::util::split_line(command);
    let exe = super::agent_exe();
    match std::process::Command::new(&exe)
        .args(&args)
        .env(crate::common::agentio::RELAYED_ENV, "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        // reap it so it doesn't linger as a zombie
        Ok(mut c) => drop(std::thread::spawn(move || c.wait())),
        Err(e) => error!("hotkey: ncmd {command}: {e}"),
    }
}

// ------------------------------------------------------------------ evdev

static EVDEV: Mutex<bool> = Mutex::new(false);

/// EVIOCGBIT(EV_KEY, len): which keys a device has.
fn has_keys(f: &std::fs::File) -> bool {
    let mut bits = [0u8; 96];
    let req = (2u64 << 30) | ((bits.len() as u64) << 16) | (0x45 << 8) | 0x21;
    if unsafe { libc::ioctl(f.as_raw_fd(), req as _, bits.as_mut_ptr()) } < 0 {
        return false;
    }
    let has = |k: usize| bits[k / 8] & (1 << (k % 8)) != 0;
    has(30) || has(164) || has(59) // KEY_A, KEY_PLAYPAUSE, KEY_F1
}

fn evdev_start() -> Result<()> {
    let mut started = EVDEV.lock().unwrap();
    if *started {
        return Ok(());
    }
    let mut readable = false;
    let mut denied = false;
    for e in std::fs::read_dir("/dev/input").context("read /dev/input")?.flatten() {
        if e.file_name().to_string_lossy().starts_with("event") {
            match std::fs::File::open(e.path()) {
                Ok(_) => readable = true,
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => denied = true,
                Err(_) => {}
            }
        }
    }
    if !readable {
        if denied {
            bail!("this desktop has no hotkey IPC, so ncmd watches the keyboard — that needs the input group: sudo usermod -aG input $USER (then log in again)");
        }
        bail!("no keyboards found in /dev/input");
    }
    *started = true;
    // watch new keyboards as they appear (USB / Bluetooth plugged in later)
    std::thread::spawn(|| {
        let mut watching: HashSet<PathBuf> = HashSet::new();
        let live = std::sync::Arc::new(Mutex::new(HashSet::<PathBuf>::new()));
        // new keyboards (USB, Bluetooth, virtual) are noticed at once: inotify on /dev/input
        // (IN_ATTRIB too: udev sets the group a moment after the node appears)
        let ino = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if ino >= 0 {
            let dir = std::ffi::CString::new("/dev/input").unwrap();
            unsafe { libc::inotify_add_watch(ino, dir.as_ptr(), libc::IN_CREATE | libc::IN_ATTRIB) };
        }
        loop {
            if let Ok(rd) = std::fs::read_dir("/dev/input") {
                for e in rd.flatten() {
                    let p = e.path();
                    if !e.file_name().to_string_lossy().starts_with("event") || watching.contains(&p) || live.lock().unwrap().contains(&p) {
                        continue;
                    }
                    let Ok(f) = std::fs::File::open(&p) else { continue };
                    if !has_keys(&f) {
                        watching.insert(p);
                        continue;
                    }
                    live.lock().unwrap().insert(p.clone());
                    let live = live.clone();
                    std::thread::spawn(move || {
                        debug!("hotkey: watching {}", p.display());
                        read_keyboard(f);
                        live.lock().unwrap().remove(&p);
                    });
                }
            }
            if ino < 0 {
                std::thread::sleep(std::time::Duration::from_secs(3));
                continue;
            }
            // wait for a change (or rescan every 30 s anyway)
            let mut p = libc::pollfd { fd: ino, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut p, 1, 30_000) } > 0 {
                let mut buf = [0u8; 4096];
                unsafe { libc::read(ino, buf.as_mut_ptr() as *mut _, buf.len()) };
                // a node that reappears may now be a keyboard
                watching.clear();
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        }
    });
    Ok(())
}

/// Read one keyboard's events until it goes away; run matching hotkeys.
fn read_keyboard(mut f: std::fs::File) {
    let mut held = [false; 768];
    let mut ev = [0u8; 24]; // struct input_event on 64-bit: timeval(16) type(2) code(2) value(4)
    while f.read_exact(&mut ev).is_ok() {
        let typ = u16::from_ne_bytes([ev[16], ev[17]]);
        let code = u16::from_ne_bytes([ev[18], ev[19]]);
        let value = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
        if typ != 1 || code as usize >= held.len() {
            continue;
        }
        held[code as usize] = value != 0;
        if value != 1 || modifier(code).is_some() {
            continue;
        }
        let mods = held.iter().enumerate().filter(|(_, d)| **d).filter_map(|(c, _)| modifier(c as u16)).fold(0, |a, m| a | m);
        let hit = ACTIVE.lock().unwrap().iter().find(|b| b.via == Via::Evdev && b.code == code && b.mods == mods).map(|b| b.command.clone());
        if let Some(cmd) = hit {
            info!("hotkey -> ncmd {cmd}");
            run(&cmd);
        }
    }
}
