//! Shortcuts (.lnk / .url), recycle bin, shell/environment refresh, audio file playback.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

use crate::util::h;

// ------------------------------------------------------------------ shortcuts

fn known_folder(id: &windows::core::GUID) -> Result<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None)?;
        let s = p.to_string()?;
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(PathBuf::from(s))
    }
}

/// `desktop`, `startmenu`, `startup`, a folder, or a full `….lnk` / `….url` path.
fn place(where_: &str) -> Result<(PathBuf, Option<String>)> {
    let folder = match where_.to_lowercase().as_str() {
        "desktop" => Some(known_folder(&FOLDERID_Desktop)?),
        "startmenu" | "start" | "programs" => Some(known_folder(&FOLDERID_Programs)?),
        "startup" | "autostart" => Some(known_folder(&FOLDERID_Startup)?),
        "quicklaunch" | "taskbar" => bail!("Windows doesn't let programs pin to the taskbar; use startmenu"),
        _ => None,
    };
    if let Some(f) = folder {
        return Ok((f, None));
    }
    let p = std::path::absolute(where_)?;
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase());
    if matches!(ext.as_deref(), Some("lnk") | Some("url")) {
        let name = p.file_stem().map(|s| s.to_string_lossy().to_string());
        return Ok((p.parent().map(Path::to_path_buf).unwrap_or_default(), name));
    }
    Ok((p, None))
}

pub struct Shortcut<'a> {
    pub target: &'a str,
    pub args: Option<&'a str>,
    pub where_: &'a str,
    pub name: Option<&'a str>,
    pub icon: Option<&'a str>,
    pub workdir: Option<&'a str>,
    pub hotkey: Option<&'a str>,
    pub show: crate::process::Show,
    pub description: Option<&'a str>,
}

fn is_url(s: &str) -> bool {
    let l = s.to_lowercase();
    ["http://", "https://", "ftp://", "mailto:", "steam://", "ms-settings:"].iter().any(|p| l.starts_with(p))
}

/// Hotkey for IShellLink: low byte = virtual key, high byte = HOTKEYF_* modifiers.
fn shell_hotkey(combo: &str) -> Result<u16> {
    let vks = crate::input::parse_combo(combo)?;
    let mut mods = 0u16;
    let mut key = None;
    for vk in vks {
        match vk {
            0x10 | 0xA0 | 0xA1 => mods |= 0x01, // HOTKEYF_SHIFT
            0x11 | 0xA2 | 0xA3 => mods |= 0x02, // HOTKEYF_CONTROL
            0x12 | 0xA4 | 0xA5 => mods |= 0x04, // HOTKEYF_ALT
            0x5B | 0x5C => bail!("shortcut hotkeys can't use the Windows key"),
            k => key = Some(k),
        }
    }
    let key = key.context("hotkey needs a key besides modifiers, e.g. ctrl+alt+m")?;
    if mods & 0x06 == 0 {
        bail!("shortcut hotkeys need ctrl and/or alt (Windows only accepts Ctrl+Alt+…, Ctrl+Shift+… etc.)");
    }
    Ok(key | (mods << 8))
}

/// Create the shortcut; returns its path.
pub fn shortcut(s: &Shortcut) -> Result<PathBuf> {
    let (dir, name_from_path) = place(s.where_)?;
    std::fs::create_dir_all(&dir).ok();
    let default_name = || -> String {
        if is_url(s.target) {
            s.target.split("://").nth(1).unwrap_or(s.target).split(['/', '?']).next().unwrap_or("link").to_string()
        } else {
            Path::new(s.target).file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "shortcut".into())
        }
    };
    let name = s.name.map(str::to_string).or(name_from_path).unwrap_or_else(default_name);
    let name: String = name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();

    if is_url(s.target) {
        let path = dir.join(format!("{name}.url"));
        let mut body = format!("[InternetShortcut]\r\nURL={}\r\n", s.target);
        if let Some(icon) = s.icon {
            let (file, idx) = icon.rsplit_once(',').filter(|(_, i)| i.trim().parse::<i32>().is_ok()).unwrap_or((icon, "0"));
            body.push_str(&format!("IconFile={}\r\nIconIndex={}\r\n", std::path::absolute(file)?.display(), idx.trim()));
        }
        std::fs::write(&path, body).with_context(|| format!("write {}", path.display()))?;
        return Ok(path);
    }

    let target_path = if Path::new(s.target).exists() {
        std::path::absolute(s.target)?.display().to_string()
    } else {
        s.target.to_string() // e.g. "notepad.exe": the shell resolves it via PATH
    };
    let path = dir.join(format!("{name}.lnk"));
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&h(&target_path))?;
        if let Some(a) = s.args {
            link.SetArguments(&h(a))?;
        }
        let wd = match s.workdir {
            Some(d) => Some(std::path::absolute(d)?.display().to_string()),
            None => Path::new(&target_path).parent().filter(|p| p.is_dir()).map(|p| p.display().to_string()),
        };
        if let Some(d) = wd {
            link.SetWorkingDirectory(&h(&d))?;
        }
        if let Some(icon) = s.icon {
            let (file, idx) = icon.rsplit_once(',').filter(|(_, i)| i.trim().parse::<i32>().is_ok()).unwrap_or((icon, "0"));
            link.SetIconLocation(&h(&std::path::absolute(file)?.display().to_string()), idx.trim().parse().unwrap_or(0))?;
        }
        if let Some(d) = s.description {
            link.SetDescription(&h(d))?;
        }
        if let Some(hk) = s.hotkey {
            link.SetHotkey(shell_hotkey(hk)?)?;
        }
        link.SetShowCmd(match s.show {
            crate::process::Show::Normal => SW_SHOWNORMAL,
            crate::process::Show::Hidden | crate::process::Show::Min => SW_SHOWMINNOACTIVE,
            crate::process::Show::Max => SW_SHOWMAXIMIZED,
        })?;
        let pf: IPersistFile = link.cast()?;
        pf.Save(&h(&path.display().to_string()), true).with_context(|| format!("save {}", path.display()))?;
    }
    Ok(path)
}

/// Target + arguments for a shortcut that runs an ncmd command without flashing a console.
pub fn ncmd_command_target(cmd: &str) -> Result<(String, String)> {
    let exe = crate::install::installed_exe().map_or_else(std::env::current_exe, Ok)?;
    let exe = crate::install::stable_path(&exe);
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    Ok((format!(r"{sysroot}\System32\conhost.exe"), format!(r#"--headless "{}" {cmd}"#, exe.display())))
}

// ------------------------------------------------------------------ recycle bin

/// Move files/folders to the recycle bin. Refuses drives without one (that would delete for good).
pub fn recycle(paths: &[String]) -> Result<usize> {
    let mut list: Vec<u16> = Vec::new();
    let mut n = 0;
    for p in paths {
        let abs = std::path::absolute(p)?;
        if !abs.exists() {
            bail!("{}: no such file or folder", abs.display());
        }
        let root: PathBuf = abs.ancestors().last().map(Path::to_path_buf).unwrap_or_default();
        let mut info = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
        if unsafe { SHQueryRecycleBinW(&h(&root.display().to_string()), &mut info) }.is_err() {
            bail!("{} has no recycle bin (network or removable drive?) — not deleting {}", root.display(), abs.display());
        }
        list.extend(abs.display().to_string().encode_utf16());
        list.push(0);
        n += 1;
    }
    list.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(list.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 || op.fAnyOperationsAborted.as_bool() {
        bail!("moving to the recycle bin failed (code {r:#x}; is a file open in another program?)");
    }
    Ok(n)
}

// ------------------------------------------------------------------ refresh

#[derive(Copy, Clone, PartialEq, Eq, clap::ValueEnum)]
pub enum Refresh {
    /// Environment variables (new PATH etc.) for programs started from Explorer
    Env,
    /// Group policy
    Policy,
    /// Regional settings
    Intl,
    /// Icons and file associations
    #[value(alias = "icons")]
    Shell,
    All,
}

fn broadcast(what: PCWSTR) {
    unsafe {
        SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(what.as_ptr() as isize), SMTO_ABORTIFHUNG, 1000, None);
    }
}

pub fn refresh(r: Refresh) {
    if matches!(r, Refresh::Env | Refresh::All) {
        broadcast(w!("Environment"));
    }
    if matches!(r, Refresh::Policy | Refresh::All) {
        broadcast(w!("Policy"));
    }
    if matches!(r, Refresh::Intl | Refresh::All) {
        broadcast(w!("intl"));
    }
    if matches!(r, Refresh::Shell | Refresh::All) {
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
}

// ------------------------------------------------------------------ audio files

pub fn mci(cmd: &str) -> Result<String> {
    use windows::Win32::Media::Multimedia::{mciGetErrorStringW, mciSendStringW};
    let mut buf = [0u16; 256];
    let r = unsafe { mciSendStringW(&h(cmd), Some(&mut buf), None) };
    debug!("mci: {cmd} -> {r}");
    if r != 0 {
        let mut e = [0u16; 256];
        unsafe {
            let _ = mciGetErrorStringW(r, &mut e);
        }
        bail!("{}", crate::util::from_wide(&e));
    }
    Ok(crate::util::from_wide(&buf))
}

pub struct Play<'a> {
    pub file: &'a str,
    pub volume: Option<u32>,
    pub for_ms: Option<u64>,
    pub repeat: bool,
}

/// Play an audio file (wav, mp3, wma, m4a/aac, mid …) until it ends, `for_ms` passes, or forever with `repeat`.
pub fn play(p: &Play) -> Result<()> {
    let path = std::path::absolute(p.file)?;
    if !path.is_file() {
        bail!("{}: no such file", path.display());
    }
    let midi = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mid") || e.eq_ignore_ascii_case("midi"));
    let ty = if midi { "sequencer" } else { "mpegvideo" };
    mci(&format!(r#"open "{}" type {ty} alias ncmdplay"#, path.display())).with_context(|| format!("can't play {}", path.display()))?;
    let r = (|| -> Result<()> {
        if let Some(v) = p.volume {
            if midi {
                warn!("play: --volume is not supported for MIDI files");
            } else {
                mci(&format!("setaudio ncmdplay volume to {}", v.min(100) * 10))?;
            }
        }
        let start = std::time::Instant::now();
        loop {
            mci("play ncmdplay from 0")?;
            loop {
                crate::util::sleep_ms(50);
                if p.for_ms.is_some_and(|ms| start.elapsed().as_millis() as u64 >= ms) {
                    return Ok(());
                }
                if mci("status ncmdplay mode")? != "playing" {
                    break;
                }
            }
            if !p.repeat {
                return Ok(());
            }
        }
    })();
    let _ = mci("close ncmdplay");
    r
}
