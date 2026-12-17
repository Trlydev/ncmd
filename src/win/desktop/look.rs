//! Dark mode, wallpaper and the Bluetooth radio.

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{DESKTOP_WALLPAPER_POSITION, DWPOS_CENTER, DWPOS_FILL, DWPOS_FIT, DWPOS_SPAN, DWPOS_STRETCH, DWPOS_TILE, DesktopWallpaper, IDesktopWallpaper};
use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
use windows::core::{HSTRING, PCWSTR, w};

use crate::cli::types::{Fit, RegType};
use crate::util::Toggle;

const PERSONALIZE: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

fn light(name: &str) -> bool {
    crate::reg::get(PERSONALIZE, name).ok().and_then(|v| v.data.as_u64()).is_none_or(|d| d != 0)
}

/// Dark mode for apps and Windows itself. None = show.
pub fn dark_mode(state: Option<Toggle>) -> Result<String> {
    let dark = !light("AppsUseLightTheme");
    let Some(st) = state else {
        return Ok(format!("dark mode is {}", if dark { "on" } else { "off" }));
    };
    let want = st.apply(dark);
    let v = if want { "0" } else { "1" }.to_string();
    for name in ["AppsUseLightTheme", "SystemUsesLightTheme"] {
        crate::reg::set(PERSONALIZE, name, std::slice::from_ref(&v), RegType::Dword)?;
    }
    // apps and the taskbar repaint on this broadcast
    unsafe {
        SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(w!("ImmersiveColorSet").as_ptr() as isize), SMTO_ABORTIFHUNG, 1000, None);
    }
    Ok(format!("dark mode {}", if want { "on" } else { "off" }))
}

fn wallpaper_api() -> Result<IDesktopWallpaper> {
    unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).context("desktop wallpaper service") }
}

/// Monitor ids in display order.
fn monitor_ids(dw: &IDesktopWallpaper) -> Result<Vec<HSTRING>> {
    unsafe {
        let n = dw.GetMonitorDevicePathCount()?;
        (0..n).map(|i| dw.GetMonitorDevicePathAt(i).map(|p| HSTRING::from(p.to_string().unwrap_or_default()))).collect::<windows::core::Result<_>>().map_err(Into::into)
    }
}

/// Set the wallpaper (all monitors, or one). None = show the current one(s).
pub fn wallpaper(image: Option<&str>, fit: Fit, monitor: Option<usize>) -> Result<String> {
    let dw = wallpaper_api()?;
    let ids = monitor_ids(&dw)?;
    let Some(img) = image else {
        let mut out = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            let p = unsafe { dw.GetWallpaper(PCWSTR(id.as_ptr())) }.ok().and_then(|p| unsafe { p.to_string() }.ok()).unwrap_or_default();
            out.push(format!("monitor {i}: {}", if p.is_empty() { "(solid colour / slideshow)" } else { &p }));
        }
        return Ok(out.join("\n"));
    };
    let path = std::path::absolute(img)?;
    if !path.is_file() {
        bail!("{}: no such image", path.display());
    }
    let pos: DESKTOP_WALLPAPER_POSITION = match fit {
        Fit::Fill => DWPOS_FILL,
        Fit::Fit => DWPOS_FIT,
        Fit::Stretch => DWPOS_STRETCH,
        Fit::Center => DWPOS_CENTER,
        Fit::Tile => DWPOS_TILE,
        Fit::Span => DWPOS_SPAN,
    };
    let p = HSTRING::from(path.as_os_str());
    unsafe {
        dw.SetPosition(pos)?;
        match monitor {
            None => dw.SetWallpaper(PCWSTR::null(), &p)?,
            Some(i) => {
                let id = ids.get(i).with_context(|| format!("no monitor {i} (see `ncmd monitor list`)"))?;
                dw.SetWallpaper(PCWSTR(id.as_ptr()), &p)?
            }
        }
    }
    Ok(format!("wallpaper set{}", monitor.map(|i| format!(" on monitor {i}")).unwrap_or_default()))
}

/// The Bluetooth radio, like the toggle in Settings. None = show.
pub fn bluetooth(state: Option<Toggle>) -> Result<String> {
    use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
    let access = Radio::RequestAccessAsync()?.get()?;
    if access != RadioAccessStatus::Allowed {
        bail!("Windows doesn't let ncmd switch radios (radio access: {access:?})");
    }
    let radios = Radio::GetRadiosAsync()?.get()?;
    let bt: Vec<Radio> = radios.into_iter().filter(|r| r.Kind().is_ok_and(|k| k == RadioKind::Bluetooth)).collect();
    let Some(r) = bt.first() else { bail!("this PC has no Bluetooth radio (or it's turned off in Device Manager)") };
    let on = r.State()? == RadioState::On;
    let Some(st) = state else {
        return Ok(format!("bluetooth is {}", if on { "on" } else { "off" }));
    };
    let want = st.apply(on);
    let res = r.SetStateAsync(if want { RadioState::On } else { RadioState::Off })?.get()?;
    if res != windows::Devices::Radios::RadioAccessStatus::Allowed {
        bail!("Windows refused to switch Bluetooth ({res:?}) — airplane mode on?");
    }
    Ok(format!("bluetooth {}", if want { "on" } else { "off" }))
}
