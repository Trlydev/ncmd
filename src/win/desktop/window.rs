use std::ffi::c_void;
use std::mem::size_of;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

use crate::process;
use crate::util::{Toggle, h, norm_exe};

/// Window selector syntax:
///   active | cursor | title:<substr> | exact:<title> | class:<name> | process:<exe> | pid:<n> | hwnd:<0x..>
///   anything else = case-insensitive title substring
#[derive(Debug, Clone)]
pub enum Sel {
    Active,
    Cursor,
    Title(String),
    Exact(String),
    Class(String),
    Process(String),
    Pid(u32),
    Hwnd(isize),
}

pub fn parse_sel(s: &str) -> Result<Sel> {
    match s.to_lowercase().as_str() {
        "active" | "foreground" | "fg" => return Ok(Sel::Active),
        "cursor" | "mouse" | "under-cursor" => return Ok(Sel::Cursor),
        _ => {}
    }
    if let Some((k, v)) = s.split_once(':') {
        let sel = match k.to_lowercase().as_str() {
            "title" | "t" => Sel::Title(v.to_lowercase()),
            "exact" | "ititle" => Sel::Exact(v.to_string()),
            "class" | "c" => Sel::Class(v.to_string()),
            "process" | "proc" | "exe" | "p" => Sel::Process(norm_exe(v)),
            "pid" => Sel::Pid(v.parse()?),
            "hwnd" | "handle" => {
                let v = v.trim();
                Sel::Hwnd(match v.strip_prefix("0x").or(v.strip_prefix("0X")) {
                    Some(hex) => isize::from_str_radix(hex, 16)?,
                    None => v.parse()?,
                })
            }
            _ => Sel::Title(s.to_lowercase()),
        };
        return Ok(sel);
    }
    Ok(Sel::Title(s.to_lowercase()))
}

pub fn title(w: HWND) -> String {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetWindowTextW(w, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn class(w: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(w, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn pid(w: HWND) -> u32 {
    let mut p = 0;
    unsafe { GetWindowThreadProcessId(w, Some(&mut p)) };
    p
}

/// Hidden by DWM (UWP "ghost" frames …). A window that is only cloaked because it's on another
/// virtual desktop counts as a real window.
fn cloaked(w: HWND) -> bool {
    let mut c: u32 = 0;
    let is = unsafe { DwmGetWindowAttribute(w, DWMWA_CLOAKED, &mut c as *mut u32 as *mut c_void, 4).is_ok() && c != 0 };
    if !is || c != 2 {
        return is; // 2 = DWM_CLOAKED_SHELL, which is what other virtual desktops use
    }
    thread_local! {
        static VDM: Option<windows::Win32::UI::Shell::IVirtualDesktopManager> =
            unsafe { windows::Win32::System::Com::CoCreateInstance(&windows::Win32::UI::Shell::VirtualDesktopManager, None, windows::Win32::System::Com::CLSCTX_ALL).ok() };
    }
    let elsewhere = VDM.with(|m| {
        m.as_ref().is_some_and(|m| unsafe {
            m.GetWindowDesktopId(w).is_ok_and(|g| g != windows::core::GUID::zeroed()) && m.IsWindowOnCurrentVirtualDesktop(w).is_ok_and(|b| !b.as_bool())
        })
    });
    !elsewhere
}

/// Real visible bounds (excludes the invisible resize borders Windows 10/11 add).
pub fn frame_rect(w: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        if DwmGetWindowAttribute(
            w,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(w, &mut r);
        }
    }
    r
}

fn all_toplevel() -> Vec<HWND> {
    unsafe extern "system" fn cb(w: HWND, l: LPARAM) -> BOOL {
        unsafe { (*(l.0 as *mut Vec<HWND>)).push(w) };
        BOOL(1)
    }
    let mut v: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn is_user_window(w: HWND) -> bool {
    unsafe { IsWindowVisible(w).as_bool() && !cloaked(w) && !title(w).is_empty() }
}

/// Resolve a selector to windows in Z-order (topmost first). `hidden` includes invisible windows.
pub fn resolve(sel: &Sel, hidden: bool) -> Result<Vec<HWND>> {
    let one = |w: HWND| -> Result<Vec<HWND>> {
        if w.is_invalid() || !unsafe { IsWindow(Some(w)) }.as_bool() {
            bail!("no such window");
        }
        debug!("win: {sel:?} -> hwnd=0x{:x} pid={} class='{}' title='{}'", w.0 as usize, pid(w), class(w), title(w));
        Ok(vec![w])
    };
    match sel {
        Sel::Active => {
            let w = unsafe { GetForegroundWindow() };
            if w.is_invalid() {
                bail!("no window is active right now (nothing has focus)");
            }
            return one(w);
        }
        Sel::Cursor => unsafe {
            let mut p = POINT::default();
            GetCursorPos(&mut p)?;
            return one(GetAncestor(WindowFromPoint(p), GA_ROOT));
        },
        Sel::Hwnd(v) => return one(HWND(*v as *mut c_void)),
        _ => {}
    }
    let names = match sel {
        Sel::Process(_) => process::name_map(),
        _ => Default::default(),
    };
    let mut v: Vec<HWND> = all_toplevel()
        .into_iter()
        .filter(|&w| match sel {
            Sel::Class(_) => hidden || unsafe { IsWindowVisible(w).as_bool() },
            _ => {
                if hidden {
                    !title(w).is_empty()
                } else {
                    is_user_window(w)
                }
            }
        })
        .filter(|&w| match sel {
            Sel::Title(t) => title(w).to_lowercase().contains(t.as_str()),
            Sel::Exact(t) => title(w) == *t,
            Sel::Class(c) => class(w).eq_ignore_ascii_case(c),
            Sel::Pid(p) => pid(w) == *p,
            Sel::Process(n) => names.get(&pid(w)).is_some_and(|x| norm_exe(x) == *n),
            _ => false,
        })
        .collect();
    // With hidden windows included, still prefer real visible windows over helper windows
    // ("Default IME", ".NET-BroadcastEventWindow" …) that every GUI process owns. Stable sort keeps Z-order.
    v.sort_by_key(|&w| !unsafe { IsWindowVisible(w).as_bool() });
    debug!("win: {sel:?} (hidden={hidden}) matched {} window(s)", v.len());
    for &w in v.iter().take(5) {
        debug!("win:   hwnd=0x{:x} pid={} class='{}' title='{}'", w.0 as usize, pid(w), class(w), title(w));
    }
    if v.is_empty() {
        bail!("no window matches {sel:?}");
    }
    Ok(v)
}

/// Start menu, Search, Action/notification center, Widgets: immersive shell windows.
fn is_shell_flyout(w: HWND) -> bool {
    if class(w) != "Windows.UI.Core.CoreWindow" {
        return false;
    }
    let names = process::name_map();
    names.get(&pid(w)).is_some_and(|n| {
        matches!(
            norm_exe(n).as_str(),
            "searchhost" | "searchapp" | "startmenuexperiencehost" | "shellexperiencehost" | "widgets"
        )
    })
}

fn is_fg(w: HWND) -> bool {
    // the foreground may briefly be an owned popup of `w`; compare root windows
    unsafe { GetAncestor(GetForegroundWindow(), GA_ROOTOWNER) == GetAncestor(w, GA_ROOTOWNER) }
}

fn wait_fg(w: HWND) -> bool {
    for _ in 0..10 {
        if is_fg(w) {
            return true;
        }
        crate::util::sleep_ms(15);
    }
    false
}

/// Windows only lets the foreground process (or one that just got input) change the foreground
/// window; NirCmd's `win activate` often just flashes the taskbar. Try progressively stronger
/// workarounds until the window really is in front. Returns which method worked.
pub fn force_foreground(w: HWND) -> Result<&'static str> {
    unsafe {
        if IsIconic(w).as_bool() {
            let _ = ShowWindow(w, SW_RESTORE);
        }
        let prev = GetForegroundWindow();
        if prev == w {
            return Ok("already active");
        }
        let me = GetCurrentThreadId();
        // Test hook (VM suite): NCMD_TEST_ACTIVATE=click|alt jumps straight to that fallback.
        match std::env::var("NCMD_TEST_ACTIVATE").as_deref() {
            Ok("click") => {
                return if click_caption(w) && wait_fg(w) { Ok("title-bar click") } else { bail!("title-bar click failed") };
            }
            Ok("alt") => {
                let k = |up: bool| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT { wVk: VK_MENU, wScan: 0, dwFlags: KEYEVENTF_EXTENDEDKEY | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 },
                    },
                };
                SendInput(&[k(false)], size_of::<INPUT>() as i32);
                let _ = SetForegroundWindow(w);
                SendInput(&[k(true)], size_of::<INPUT>() as i32);
                return if wait_fg(w) { Ok("held Alt") } else { bail!("held Alt failed") };
            }
            _ => {}
        }

        // 1. synthetic ALT (counts as "last input" for us) + attach to the foreground thread's input queue
        let alt = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_MENU, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        };
        SendInput(&[alt(KEYBD_EVENT_FLAGS(0)), alt(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
        let fg_thread = GetWindowThreadProcessId(prev, None);
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(w);
        let sf = SetForegroundWindow(w).as_bool();
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        debug!("win: activate 0x{:x}: prev fg=0x{:x} ({}) attached={attached} SetForegroundWindow={sf}", w.0 as usize, prev.0 as usize, class(prev));
        if wait_fg(w) {
            return Ok("alt+attach");
        }

        // 2. A shell flyout (Start, Search, notification center …) keeps the foreground and refuses
        //    every API; it only lets go when dismissed. Press Esc on it (as a user would), then retry.
        let fg = GetForegroundWindow();
        if is_shell_flyout(fg) {
            debug!("win: activate: foreground is a shell flyout ({}) -> sending Esc", title(fg));
            let esc = |flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_ESCAPE, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
            };
            SendInput(&[esc(KEYBD_EVENT_FLAGS(0)), esc(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
            for _ in 0..20 {
                if GetForegroundWindow() != fg {
                    break;
                }
                crate::util::sleep_ms(15);
            }
            let fg_thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
            let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
            let _ = BringWindowToTop(w);
            let sf = SetForegroundWindow(w).as_bool();
            if attached {
                let _ = AttachThreadInput(me, fg_thread, false);
            }
            debug!("win: activate: after dismissing flyout attached={attached} SetForegroundWindow={sf}");
            if wait_fg(w) {
                return Ok("dismiss flyout + attach");
            }
        }

        // 3. SwitchToThisWindow: what Alt+Tab uses; works when the shell's own flyouts
        //    (Start, Search, Action Center) are in front and refuse the attach.
        SwitchToThisWindow(w, true);
        debug!("win: activate: SwitchToThisWindow -> fg=0x{:x}", GetForegroundWindow().0 as usize);
        if wait_fg(w) {
            return Ok("SwitchToThisWindow");
        }

        // 4. minimize + restore: the restore animation activates the window via the shell
        let _ = ShowWindow(w, SW_MINIMIZE);
        let _ = ShowWindow(w, SW_RESTORE);
        let _ = SetForegroundWindow(w);
        debug!("win: activate: minimize/restore -> fg=0x{:x}", GetForegroundWindow().0 as usize);
        if wait_fg(w) {
            return Ok("minimize/restore");
        }
        // 5. Alt held DOWN during the switch (not just tapped before): Windows treats this like
        //    the user pressing Alt+Tab.
        let alt_key = |up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU,
                    wScan: 0,
                    dwFlags: KEYEVENTF_EXTENDEDKEY | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        SendInput(&[alt_key(false)], size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(w);
        SendInput(&[alt_key(true)], size_of::<INPUT>() as i32);
        debug!("win: activate: held Alt -> fg=0x{:x}", GetForegroundWindow().0 as usize);
        if wait_fg(w) {
            return Ok("held Alt");
        }

        // 6. Last resort: click the title bar like a person would (real input always wins),
        //    then put the mouse back.
        if click_caption(w) && wait_fg(w) {
            return Ok("title-bar click");
        }

        let now = GetForegroundWindow();
        bail!(
            "Windows refused to bring '{}' to the front (foreground is '{}' [{}])",
            title(w),
            title(now),
            class(now)
        )
    }
}

/// Click the middle of the window's title bar (top strip of its visible frame) and restore the
/// cursor. Raises the window first so the click lands on it, not on something covering it.
fn click_caption(w: HWND) -> bool {
    unsafe {
        let _ = SetWindowPos(w, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = SetWindowPos(w, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let r = frame_rect(w);
        if r.right - r.left < 40 || r.bottom - r.top < 10 {
            return false;
        }
        // a third in from the left: clear of the icon and of the min/max/close buttons
        let (x, y) = (r.left + (r.right - r.left) / 3, r.top + 8);
        let probe = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
        if probe != w {
            debug!("win: activate: title bar point is covered by 0x{:x}; not clicking", probe.0 as usize);
            return false;
        }
        let mut orig = POINT::default();
        let _ = GetCursorPos(&mut orig);
        let _ = SetCursorPos(x, y);
        let b = |f| INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: f, time: 0, dwExtraInfo: 0 } } };
        SendInput(&[b(MOUSEEVENTF_LEFTDOWN), b(MOUSEEVENTF_LEFTUP)], size_of::<INPUT>() as i32);
        crate::util::sleep_ms(30);
        let _ = SetCursorPos(orig.x, orig.y);
        debug!("win: activate: clicked title bar at {x},{y} -> fg=0x{:x}", GetForegroundWindow().0 as usize);
        true
    }
}

/// Place the *visible frame* at (x, y, w, h) — compensates for invisible borders.
pub fn set_frame(w: HWND, x: Option<i32>, y: Option<i32>, cw: Option<i32>, ch: Option<i32>) -> Result<()> {
    unsafe {
        if IsZoomed(w).as_bool() || IsIconic(w).as_bool() {
            let _ = ShowWindow(w, SW_RESTORE);
        }
        let mut wr = RECT::default();
        GetWindowRect(w, &mut wr)?;
        let fr = frame_rect(w);
        let (dl, dt) = (fr.left - wr.left, fr.top - wr.top);
        let (dr, db) = (wr.right - fr.right, wr.bottom - fr.bottom);
        let nx = x.unwrap_or(fr.left) - dl;
        let ny = y.unwrap_or(fr.top) - dt;
        let nw = cw.unwrap_or(fr.right - fr.left) + dl + dr;
        let nh = ch.unwrap_or(fr.bottom - fr.top) + dt + db;
        debug!(
            "win: set_frame window={:?} frame={:?} borders l{dl} t{dt} r{dr} b{db} -> SetWindowPos({nx},{ny},{nw},{nh})",
            (wr.left, wr.top, wr.right, wr.bottom), (fr.left, fr.top, fr.right, fr.bottom)
        );
        SetWindowPos(w, None, nx, ny, nw, nh, SWP_NOZORDER | SWP_NOACTIVATE)?;
        let after = frame_rect(w);
        debug!("win: frame after = {:?}", (after.left, after.top, after.right - after.left, after.bottom - after.top));
    }
    Ok(())
}

pub fn center(w: HWND) -> Result<()> {
    unsafe {
        let mon = MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let fr = frame_rect(w);
        let (fw, fh) = (fr.right - fr.left, fr.bottom - fr.top);
        set_frame(w, Some(wa.left + (wa.right - wa.left - fw) / 2), Some(wa.top + (wa.bottom - wa.top - fh) / 2), None, None)
    }
}

pub fn set_topmost(w: HWND, t: Toggle) -> Result<bool> {
    unsafe {
        let cur = (GetWindowLongPtrW(w, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0;
        let on = t.apply(cur);
        debug!("win: topmost {cur} -> {on}");
        SetWindowPos(
            w,
            Some(if on { HWND_TOPMOST } else { HWND_NOTOPMOST }),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )?;
        Ok(on)
    }
}

pub fn set_opacity(w: HWND, pct: u8) -> Result<()> {
    unsafe {
        let ex = GetWindowLongPtrW(w, GWL_EXSTYLE);
        if pct >= 100 {
            SetWindowLongPtrW(w, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
        } else {
            SetWindowLongPtrW(w, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
            let a = ((pct.max(1) as u32 * 255) / 100) as u8;
            debug!("win: opacity {pct}% -> alpha {a}");
            SetLayeredWindowAttributes(w, COLORREF(0), a, LWA_ALPHA)?;
        }
    }
    Ok(())
}

pub fn flash(w: HWND, count: u32) -> Result<()> {
    let fi = FLASHWINFO {
        cbSize: size_of::<FLASHWINFO>() as u32,
        hwnd: w,
        dwFlags: if count == 0 { FLASHW_ALL | FLASHW_TIMERNOFG } else { FLASHW_ALL },
        uCount: count,
        dwTimeout: 0,
    };
    unsafe {
        let _ = FlashWindowEx(&fi);
    }
    Ok(())
}

pub fn set_title(w: HWND, t: &str) -> Result<()> {
    unsafe { SetWindowTextW(w, &h(t))? };
    Ok(())
}

pub fn show(w: HWND, cmd: SHOW_WINDOW_CMD) -> Result<()> {
    unsafe {
        let _ = ShowWindow(w, cmd);
    }
    Ok(())
}

pub fn close(w: HWND) -> Result<()> {
    unsafe { PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0))? };
    Ok(())
}

#[derive(Serialize)]
pub struct WinInfo {
    pub hwnd: String,
    pub pid: u32,
    pub process: String,
    pub class: String,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub visible: bool,
    pub minimized: bool,
    pub maximized: bool,
    pub topmost: bool,
}

pub fn info(w: HWND, names: &std::collections::HashMap<u32, String>) -> WinInfo {
    let r = frame_rect(w);
    let p = pid(w);
    unsafe {
        WinInfo {
            hwnd: format!("0x{:x}", w.0 as usize),
            pid: p,
            process: names.get(&p).cloned().unwrap_or_default(),
            class: class(w),
            title: title(w),
            x: r.left,
            y: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
            visible: IsWindowVisible(w).as_bool(),
            minimized: IsIconic(w).as_bool(),
            maximized: IsZoomed(w).as_bool(),
            topmost: (GetWindowLongPtrW(w, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0,
        }
    }
}

pub fn list(hidden: bool) -> Vec<WinInfo> {
    let names = process::name_map();
    all_toplevel()
        .into_iter()
        .filter(|&w| if hidden { !title(w).is_empty() } else { is_user_window(w) })
        .map(|w| info(w, &names))
        .collect()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors() {
        assert!(matches!(parse_sel("active").unwrap(), Sel::Active));
        assert!(matches!(parse_sel("Cursor").unwrap(), Sel::Cursor));
        assert!(matches!(parse_sel("Notepad").unwrap(), Sel::Title(t) if t == "notepad"));
        assert!(matches!(parse_sel("class:Notepad").unwrap(), Sel::Class(c) if c == "Notepad"));
        assert!(matches!(parse_sel("process:Chrome.exe").unwrap(), Sel::Process(p) if p == "chrome"));
        assert!(matches!(parse_sel("pid:42").unwrap(), Sel::Pid(42)));
        assert!(matches!(parse_sel("hwnd:0x1A").unwrap(), Sel::Hwnd(26)));
        assert!(matches!(parse_sel("hwnd:26").unwrap(), Sel::Hwnd(26)));
        // unknown prefix: whole string is a title substring (e.g. "C:\path")
        assert!(matches!(parse_sel("Re: hello").unwrap(), Sel::Title(t) if t == "re: hello"));
        assert!(parse_sel("pid:abc").is_err());
    }
}

// ------------------------------------------------------------------ dialogs & messages

fn children(w: HWND) -> Vec<HWND> {
    unsafe extern "system" fn cb(c: HWND, l: LPARAM) -> BOOL {
        unsafe { (*(l.0 as *mut Vec<HWND>)).push(c) };
        BOOL(1)
    }
    let mut v: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(w), Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// "&Yes" -> "yes"
fn plain(s: &str) -> String {
    s.replace('&', "").trim().to_lowercase()
}

/// Press a button in a classic dialog by its text (replaces NirCmd dlg / dlgany). Uses WM_COMMAND
/// to the dialog, like a real click, so the dialog doesn't need to be in front.
pub fn click_button(w: HWND, text: &str) -> Result<String> {
    let want = plain(text);
    let buttons: Vec<(HWND, String)> = children(w)
        .into_iter()
        .filter(|&c| class(c).eq_ignore_ascii_case("Button") && unsafe { IsWindowVisible(c).as_bool() })
        .map(|c| (c, title(c)))
        .collect();
    let pick = buttons
        .iter()
        .find(|(_, t)| plain(t) == want)
        .or_else(|| buttons.iter().find(|(_, t)| plain(t).starts_with(&want)));
    let Some((b, t)) = pick else {
        let names: Vec<String> = buttons.iter().map(|(_, t)| plain(t)).filter(|t| !t.is_empty()).collect();
        if names.is_empty() {
            bail!("'{}' has no classic buttons (modern / custom-drawn dialogs can't be clicked this way; try `ncmd key`)", title(w));
        }
        bail!("no button '{text}' in '{}' (buttons: {})", title(w), names.join(", "));
    };
    unsafe {
        let id = GetDlgCtrlID(*b);
        debug!("win: click button '{t}' id={id} in 0x{:x}", w.0 as usize);
        // BN_CLICKED = 0 in the high word
        PostMessageW(Some(w), WM_COMMAND, WPARAM(id as u16 as usize), LPARAM(b.0 as isize))?;
    }
    Ok(t.replace('&', ""))
}

pub fn toggle_hide(w: HWND) -> Result<bool> {
    let visible = unsafe { IsWindowVisible(w).as_bool() };
    show(w, if visible { SW_HIDE } else { SW_SHOW })?;
    Ok(!visible)
}

/// Resize so the *client area* (inside borders / title bar / menu) is exactly cw x ch.
pub fn set_client_size(w: HWND, cw: i32, ch: i32) -> Result<()> {
    unsafe {
        if IsZoomed(w).as_bool() || IsIconic(w).as_bool() {
            let _ = ShowWindow(w, SW_RESTORE);
        }
        let (mut wr, mut cr) = (RECT::default(), RECT::default());
        GetWindowRect(w, &mut wr)?;
        GetClientRect(w, &mut cr)?;
        let nw = (wr.right - wr.left) - (cr.right - cr.left) + cw;
        let nh = (wr.bottom - wr.top) - (cr.bottom - cr.top) + ch;
        SetWindowPos(w, None, 0, 0, nw, nh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE)?;
    }
    Ok(())
}

/// Message by number (0x10) or a few well-known names.
pub fn parse_msg(s: &str) -> Result<u32> {
    let n = match s.to_lowercase().trim_start_matches("wm_") {
        "close" => WM_CLOSE,
        "quit" => WM_QUIT,
        "destroy" => WM_DESTROY,
        "settext" => WM_SETTEXT,
        "syscommand" => WM_SYSCOMMAND,
        "command" => WM_COMMAND,
        "keydown" => WM_KEYDOWN,
        "keyup" => WM_KEYUP,
        "char" => WM_CHAR,
        "lbuttondown" => WM_LBUTTONDOWN,
        "lbuttonup" => WM_LBUTTONUP,
        "user" => WM_USER,
        "app" => WM_APP,
        other => return parse_num(other).map(|v| v as u32).with_context(|| format!("unknown message '{s}' (use a number like 0x10)")),
    };
    Ok(n)
}

pub fn parse_num(s: &str) -> Result<isize> {
    let t = s.trim();
    let (neg, t) = t.strip_prefix('-').map_or((false, t), |r| (true, r));
    let v = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) => isize::from_str_radix(h, 16)?,
        None => t.parse()?,
    };
    Ok(if neg { -v } else { v })
}

/// SendMessage (returns the result) or PostMessage (returns 0).
pub fn send_msg(w: HWND, msg: u32, wp: usize, lp: isize, post: bool) -> Result<isize> {
    unsafe {
        if post {
            PostMessageW(Some(w), msg, WPARAM(wp), LPARAM(lp))?;
            Ok(0)
        } else {
            let mut r = 0usize;
            let ok = SendMessageTimeoutW(w, msg, WPARAM(wp), LPARAM(lp), SMTO_ABORTIFHUNG, 5000, Some(&mut r));
            if ok.0 == 0 {
                bail!("the window didn't answer within 5 s (hung?)");
            }
            Ok(r as isize)
        }
    }
}
