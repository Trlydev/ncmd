use std::ffi::c_void;
use std::mem::size_of;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::Speech::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Diagnostics::Debug::{Beep, MessageBeep};
use windows::Win32::System::Memory::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::util::{copy_to_wide, h, sleep_ms};

// ---------------------------------------------------------------- clipboard

const CF_UNICODETEXT: u32 = 13;
const CF_DIB: u32 = 8;

/// The clipboard is a global lock; NirCmd fails silently if another app holds it. Retry instead.
struct Clip;
impl Clip {
    fn open() -> Result<Clip> {
        for i in 0..40 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                if i > 0 {
                    debug!("clip: opened after {i} retries");
                }
                return Ok(Clip);
            }
            sleep_ms(25);
        }
        let owner = unsafe { GetOpenClipboardWindow() }.unwrap_or_default();
        debug!("clip: still locked, holder hwnd=0x{:x} pid={}", owner.0 as usize, crate::window::pid(owner));
        bail!("clipboard is locked by another application")
    }
}
impl Drop for Clip {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn set_clip_bytes(format: u32, bytes: &[u8]) -> Result<()> {
    let _c = Clip::open()?;
    unsafe {
        EmptyClipboard()?;
        let hg = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let p = GlobalLock(hg) as *mut u8;
        if p.is_null() {
            bail!("GlobalLock failed");
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(hg);
        SetClipboardData(format, Some(HANDLE(hg.0)))?; // ownership passes to the system
        debug!("clip: set format {format}, {} bytes", bytes.len());
    }
    Ok(())
}

pub fn clip_set(text: &str) -> Result<()> {
    let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2) };
    set_clip_bytes(CF_UNICODETEXT, bytes)
}

pub fn clip_get() -> Result<String> {
    let _c = Clip::open()?;
    unsafe {
        let Ok(hd) = GetClipboardData(CF_UNICODETEXT) else { return Ok(String::new()) };
        let hg = HGLOBAL(hd.0);
        let p = GlobalLock(hg) as *const u16;
        if p.is_null() {
            return Ok(String::new());
        }
        let max = GlobalSize(hg) / 2;
        let s = std::slice::from_raw_parts(p, max);
        let out = crate::util::from_wide(s);
        let _ = GlobalUnlock(hg);
        Ok(out)
    }
}

pub fn clip_clear() -> Result<()> {
    let _c = Clip::open()?;
    unsafe { EmptyClipboard()? };
    Ok(())
}

// ---------------------------------------------------------------- speech (SAPI 5)

pub fn speak(text: &str, rate: i32, volume: u16, xml: bool) -> Result<()> {
    unsafe {
        let v: ISpVoice = CoCreateInstance(&SpVoice, None, CLSCTX_ALL)?;
        v.SetRate(rate.clamp(-10, 10))?;
        v.SetVolume(volume.min(100))?;
        let flags = if xml { SPF_IS_XML.0 } else { SPF_IS_NOT_XML.0 } as u32;
        debug!("speak: rate={rate} volume={volume} xml={xml} chars={}", text.chars().count());
        v.Speak(&h(text), flags, None)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- dialogs

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum Icon {
    None,
    #[value(alias = "information", alias = "asterisk")]
    Info,
    #[value(alias = "warn", alias = "exclamation")]
    Warning,
    #[value(alias = "hand", alias = "critical", alias = "stop")]
    Error,
    Question,
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum Buttons {
    Ok,
    #[value(alias = "okcancel")]
    OkCancel,
    #[value(alias = "yesno")]
    YesNo,
    #[value(alias = "yesnocancel")]
    YesNoCancel,
    #[value(alias = "retrycancel")]
    RetryCancel,
    #[value(alias = "abortretryignore")]
    AbortRetryIgnore,
}

/// Returns the clicked button as (name, exit code). Codes are the Win32 IDOK.. values.
pub fn msgbox(text: &str, title: &str, icon: Icon, buttons: Buttons, topmost: bool) -> (&'static str, i32) {
    let mut style = match buttons {
        Buttons::Ok => MB_OK,
        Buttons::OkCancel => MB_OKCANCEL,
        Buttons::YesNo => MB_YESNO,
        Buttons::YesNoCancel => MB_YESNOCANCEL,
        Buttons::RetryCancel => MB_RETRYCANCEL,
        Buttons::AbortRetryIgnore => MB_ABORTRETRYIGNORE,
    } | match icon {
        Icon::None => MESSAGEBOX_STYLE(0),
        Icon::Info => MB_ICONINFORMATION,
        Icon::Warning => MB_ICONWARNING,
        Icon::Error => MB_ICONERROR,
        Icon::Question => MB_ICONQUESTION,
    } | MB_SETFOREGROUND;
    if topmost {
        style |= MB_TOPMOST;
    }
    let r = unsafe { MessageBoxW(None, &h(text), &h(title), style) };
    let name = match r {
        IDOK => "ok",
        IDCANCEL => "cancel",
        IDABORT => "abort",
        IDRETRY => "retry",
        IDIGNORE => "ignore",
        IDYES => "yes",
        IDNO => "no",
        _ => "unknown",
    };
    (name, r.0)
}

/// Tray balloon — shown as a native toast on Windows 10/11.
pub fn notify(title: &str, text: &str, icon: Icon, timeout_ms: u64) -> Result<()> {
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("ncmd"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )?;
        let (ico, flag) = match icon {
            Icon::Warning => (IDI_WARNING, NIIF_WARNING),
            Icon::Error => (IDI_ERROR, NIIF_ERROR),
            Icon::None => (IDI_APPLICATION, NIIF_NONE),
            _ => (IDI_INFORMATION, NIIF_INFO),
        };
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_INFO,
            hIcon: LoadIconW(None, ico)?,
            dwInfoFlags: flag,
            ..Default::default()
        };
        copy_to_wide(&mut nid.szTip, "ncmd");
        copy_to_wide(&mut nid.szInfoTitle, title);
        copy_to_wide(&mut nid.szInfo, text);
        debug!("notify: hwnd=0x{:x} cbSize={} title='{title}'", hwnd.0 as usize, nid.cbSize);
        if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            debug!("notify: Shell_NotifyIcon(NIM_ADD) failed: {}", windows::core::Error::from_win32());
            let _ = DestroyWindow(hwnd);
            bail!("Shell_NotifyIcon failed");
        }
        debug!("notify: icon added, waiting {timeout_ms} ms");
        sleep_ms(timeout_ms);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}

// ---------------------------------------------------------------- sound

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum SysSound {
    #[value(alias = "beep")]
    Default,
    #[value(alias = "asterisk", alias = "information")]
    Info,
    #[value(alias = "exclamation", alias = "warn")]
    Warning,
    #[value(alias = "hand", alias = "critical", alias = "stop")]
    Error,
    Question,
}

pub fn beep(freq: u32, ms: u32) -> Result<()> {
    unsafe { Beep(freq, ms)? };
    Ok(())
}

pub fn sys_sound(s: SysSound) -> Result<()> {
    let t = match s {
        SysSound::Default => MB_OK,
        SysSound::Info => MB_ICONINFORMATION,
        SysSound::Warning => MB_ICONWARNING,
        SysSound::Error => MB_ICONERROR,
        SysSound::Question => MB_ICONQUESTION,
    };
    unsafe { MessageBeep(t)? };
    sleep_ms(400); // let the async sound start before the process exits
    Ok(())
}

// ---------------------------------------------------------------- screen capture

pub struct Shot {
    pub w: i32,
    pub h: i32,
    pub bgra: Vec<u8>,
}

/// Capture a rectangle of the virtual desktop in physical pixels (all monitors, any DPI).
pub fn capture(x: i32, y: i32, w: i32, hgt: i32) -> Result<Shot> {
    if w <= 0 || hgt <= 0 {
        bail!("empty capture region");
    }
    debug!("screenshot: rect x={x} y={y} w={w} h={hgt}");
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, hgt);
        let old = SelectObject(mem, bmp.into());
        let r = BitBlt(mem, 0, 0, w, hgt, Some(screen), x, y, SRCCOPY | CAPTUREBLT);
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -hgt, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * hgt * 4) as usize];
        let lines = GetDIBits(mem, bmp, 0, hgt as u32, Some(buf.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        r.context("BitBlt failed")?;
        if lines == 0 {
            bail!("GetDIBits failed");
        }
        Ok(Shot { w, h: hgt, bgra: buf })
    }
}

pub fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

pub fn save_png(s: &Shot, path: &str) -> Result<()> {
    let mut rgba = s.bgra.clone();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    let f = std::fs::File::create(path).with_context(|| format!("create {path}"))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), s.w as u32, s.h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.write_header()?.write_image_data(&rgba)?;
    Ok(())
}

pub fn shot_to_clipboard(s: &Shot) -> Result<()> {
    // CF_DIB: BITMAPINFOHEADER + bottom-up pixels
    let hdr = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: s.w,
        biHeight: s.h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: (s.w * s.h * 4) as u32,
        ..Default::default()
    };
    let mut bytes = Vec::with_capacity(size_of::<BITMAPINFOHEADER>() + s.bgra.len());
    bytes.extend_from_slice(unsafe {
        std::slice::from_raw_parts(&hdr as *const _ as *const u8, size_of::<BITMAPINFOHEADER>())
    });
    let stride = (s.w * 4) as usize;
    for row in s.bgra.chunks_exact(stride).rev() {
        bytes.extend_from_slice(row);
    }
    set_clip_bytes(CF_DIB, &bytes)
}

pub fn get_pixel(x: i32, y: i32) -> Result<(u8, u8, u8)> {
    let s = capture(x, y, 1, 1)?;
    Ok((s.bgra[2], s.bgra[1], s.bgra[0]))
}

// ---------------------------------------------------------------- misc shell

pub fn empty_recycle_bin(drive: Option<&str>) -> Result<()> {
    let d = drive.map(h);
    let r = unsafe {
        SHEmptyRecycleBinW(
            None,
            d.as_ref().map(|d| PCWSTR(d.as_ptr())).unwrap_or(PCWSTR::null()),
            SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
        )
    };
    match r {
        Ok(()) => Ok(()),
        Err(e) if e.code() == E_UNEXPECTED => Ok(()), // already empty
        Err(e) => Err(e.into()),
    }
}
