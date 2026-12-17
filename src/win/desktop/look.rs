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

// ------------------------------------------------------------------ do not disturb

/// Windows' Do-not-disturb (Focus) via the QuietHoursSettings service in Explorer — the switch the
/// notification centre uses. Undocumented but stable since Windows 10 (the same profiles exist).
pub fn dnd(state: Option<Toggle>) -> Result<String> {
    use std::ffi::c_void;
    use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoTaskMemFree};
    use windows::core::{GUID, HRESULT, IUnknown, Interface, PWSTR};
    const CLSID: GUID = GUID::from_u128(0xF53321FA_34F8_4B7F_B9A3_361877CB94CF);
    const IID: GUID = GUID::from_u128(0x6BFF4732_81EC_4FFB_AE67_B6C1BC29631F);
    const OFF: &str = "Microsoft.QuietHoursProfile.Unrestricted";
    const ON: &str = "Microsoft.QuietHoursProfile.PriorityOnly";
    unsafe {
        let unk: IUnknown = CoCreateInstance(&CLSID, None, CLSCTX_LOCAL_SERVER).context("the quiet-hours service (Windows 10 / 11 only)")?;
        let mut p: *mut c_void = std::ptr::null_mut();
        unk.query(&IID, &mut p).ok().context("quiet-hours settings interface")?;
        let vt = *(p as *const *const usize);
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vt.add(2));
        let get: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT = std::mem::transmute(*vt.add(3));
        let put: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT = std::mem::transmute(*vt.add(4));
        let r = (|| -> Result<String> {
            let mut cur = PWSTR::null();
            get(p, &mut cur).ok().context("read do-not-disturb")?;
            let profile = cur.to_string().unwrap_or_default();
            CoTaskMemFree(Some(cur.0 as *const c_void));
            let on = !profile.is_empty() && profile != OFF;
            let Some(st) = state else {
                return Ok(format!("do-not-disturb is {}", if on { "on" } else { "off" }));
            };
            let want = st.apply(on);
            let target = crate::util::h(if want { ON } else { OFF });
            put(p, PCWSTR(target.as_ptr())).ok().context("switch do-not-disturb")?;
            Ok(format!("do-not-disturb {}", if want { "on" } else { "off" }))
        })();
        release(p);
        r
    }
}

// ------------------------------------------------------------------ night light

/// A warm colour ramp on every screen (like f.lux). Windows' own Night light has no API and its
/// stored settings differ between builds, so it isn't touched. Windows refuses ramps that are too
/// far from neutral: then the warmest accepted one is used.
pub fn night_light(value: &str) -> Result<String> {
    use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC};
    use windows::Win32::UI::ColorSystem::SetDeviceGammaRamp;
    let kelvin = crate::util::parse_kelvin(value)?;
    let ramp = |k: Option<u32>| -> Vec<u16> {
        let (r, g, b) = k.map_or((1.0, 1.0, 1.0), crate::util::kelvin_rgb);
        let mut v = vec![0u16; 768];
        for i in 0..256 {
            let base = (i * 257) as f64;
            v[i] = (base * r) as u16;
            v[256 + i] = (base * g) as u16;
            v[512 + i] = (base * b) as u16;
        }
        v
    };
    unsafe {
        let dc = GetDC(None);
        let set = |k: Option<u32>| SetDeviceGammaRamp(dc, ramp(k).as_ptr() as *const std::ffi::c_void).as_bool();
        let result = match kelvin {
            None => {
                set(None);
                Ok("night light off".to_string())
            }
            Some(k) if set(Some(k)) => Ok(format!("night light {k} K")),
            Some(k) => {
                // warmest Windows accepts
                let mut best = None;
                let mut t = k;
                while t < 6500 {
                    t += 100;
                    if set(Some(t)) {
                        best = Some(t);
                        break;
                    }
                }
                match best {
                    Some(b) => Ok(format!("night light {b} K (Windows doesn't allow warmer than that; {k} K was asked)")),
                    None => Err(anyhow::anyhow!("this display doesn't accept colour ramps (HDR on, or a remote / basic display?)")),
                }
            }
        };
        ReleaseDC(None, dc);
        result
    }
}
