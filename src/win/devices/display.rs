use std::mem::size_of;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::*;
use windows::Win32::System::Wmi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, BSTR, PCWSTR, w};

use crate::util::{from_wide, sleep_ms};

// ---------------------------------------------------------------- monitor power

pub enum MonPower {
    Off,
    Low,
    On,
}

/// PostMessage (not SendMessage) to HWND_BROADCAST: NirCmd's synchronous broadcast can hang on a
/// non-responsive window or get undone instantly by the trailing key-up of the command that ran it.
pub fn monitor_power(state: MonPower, delay_ms: u64) -> Result<()> {
    sleep_ms(delay_ms);
    let lp = match state {
        MonPower::Off => 2,
        MonPower::Low => 1,
        MonPower::On => {
            // -1 alone is ignored on modern Windows; a zero-distance mouse input wakes the display.
            let mi = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0 },
                },
            };
            unsafe { SendInput(&[mi], size_of::<INPUT>() as i32) };
            -1
        }
    };
    debug!("display: PostMessage(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER, {lp}) after {delay_ms} ms delay");
    unsafe {
        PostMessageW(Some(HWND_BROADCAST), WM_SYSCOMMAND, WPARAM(SC_MONITORPOWER as usize), LPARAM(lp))?;
    }
    Ok(())
}

// ---------------------------------------------------------------- monitor enumeration

#[derive(Serialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub device: String,
    pub primary: bool,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub refresh_hz: u32,
    pub bits: u32,
    #[serde(skip)]
    pub hmon: isize,
}

fn hmonitors() -> Vec<HMONITOR> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
        unsafe { (*(l.0 as *mut Vec<HMONITOR>)).push(m) };
        BOOL(1)
    }
    let mut v: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn current_mode(device: &[u16]) -> DEVMODEW {
    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe {
        let _ = EnumDisplaySettingsW(PCWSTR(device.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm);
    }
    dm
}

pub fn monitors() -> Vec<MonitorInfo> {
    hmonitors()
        .into_iter()
        .enumerate()
        .map(|(i, m)| {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            unsafe {
                let _ = GetMonitorInfoW(m, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO);
            }
            let r = mi.monitorInfo.rcMonitor;
            let dm = current_mode(&mi.szDevice);
            MonitorInfo {
                index: i,
                device: from_wide(&mi.szDevice),
                primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                x: r.left,
                y: r.top,
                width: r.right - r.left,
                height: r.bottom - r.top,
                refresh_hz: dm.dmDisplayFrequency,
                bits: dm.dmBitsPerPel,
                hmon: m.0 as isize,
            }
        })
        .collect()
}

fn monitor(index: Option<usize>) -> Result<MonitorInfo> {
    let mut all = monitors();
    match index {
        None => all.into_iter().find(|m| m.primary).context("no primary monitor"),
        Some(i) if i < all.len() => Ok(all.swap_remove(i)),
        Some(i) => bail!("monitor {i} does not exist ({} found)", all.len()),
    }
}

// ---------------------------------------------------------------- resolution / refresh

#[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub bits: u32,
}

pub fn modes(index: Option<usize>) -> Result<Vec<Mode>> {
    let m = monitor(index)?;
    let dev = crate::util::h(&m.device);
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !unsafe { EnumDisplaySettingsW(PCWSTR(dev.as_ptr()), ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }.as_bool() {
            break;
        }
        out.push(Mode { width: dm.dmPelsWidth, height: dm.dmPelsHeight, refresh_hz: dm.dmDisplayFrequency, bits: dm.dmBitsPerPel });
        i += 1;
    }
    out.sort();
    out.dedup();
    out.reverse();
    Ok(out)
}

pub struct SetDisplay {
    pub monitor: Option<usize>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub hz: Option<u32>,
    pub bits: Option<u32>,
    pub temporary: bool,
}

pub fn set_display(s: &SetDisplay) -> Result<()> {
    let m = monitor(s.monitor)?;
    let dev = crate::util::h(&m.device);
    let mut dm = current_mode(&dev);
    let mut fields = DEVMODE_FIELD_FLAGS(0);
    if let (Some(wd), Some(ht)) = (s.width, s.height) {
        dm.dmPelsWidth = wd;
        dm.dmPelsHeight = ht;
        fields |= DM_PELSWIDTH | DM_PELSHEIGHT;
    }
    if let Some(hz) = s.hz {
        dm.dmDisplayFrequency = hz;
        fields |= DM_DISPLAYFREQUENCY;
    }
    if let Some(b) = s.bits {
        dm.dmBitsPerPel = b;
        fields |= DM_BITSPERPEL;
    }
    if fields.0 == 0 {
        bail!("nothing to change");
    }
    dm.dmFields = fields;
    let flags = if s.temporary { CDS_TYPE(0) } else { CDS_UPDATEREGISTRY };
    let r = unsafe {
        debug!(
            "display: {} request {}x{} @{}Hz {}bpp fields=0x{:x} temp={}",
            m.device, dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency, dm.dmBitsPerPel, dm.dmFields.0, s.temporary
        );
        let t = ChangeDisplaySettingsExW(PCWSTR(dev.as_ptr()), Some(&dm), None, flags | CDS_TEST, None);
        debug!("display: CDS_TEST -> {}", t.0);
        if t != DISP_CHANGE_SUCCESSFUL {
            bail!("mode not supported by {} (code {})", m.device, t.0);
        }
        ChangeDisplaySettingsExW(PCWSTR(dev.as_ptr()), Some(&dm), None, flags, None)
    };
    match r {
        DISP_CHANGE_SUCCESSFUL => Ok(()),
        DISP_CHANGE_RESTART => {
            eprintln!("note: a restart is required for this change");
            Ok(())
        }
        e => bail!("ChangeDisplaySettingsEx failed (code {})", e.0),
    }
}

// ---------------------------------------------------------------- brightness
// Laptop panels: WMI WmiMonitorBrightnessMethods. External monitors: DDC/CI via dxva2.
// NirCmd only does the WMI path, so `setbrightness` does nothing on desktop monitors.

fn wmi() -> Result<IWbemServices> {
    unsafe {
        let _ = CoInitializeSecurity(
            None,
            -1,
            None,
            None,
            RPC_C_AUTHN_LEVEL_DEFAULT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
            None,
        );
        let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| anyhow::anyhow!("WMI: CoCreateInstance(WbemLocator): {e}"))?;
        let svc = loc
            .ConnectServer(&BSTR::from("ROOT\\WMI"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)
            .map_err(|e| anyhow::anyhow!("WMI: ConnectServer(ROOT\\WMI): {e}"))?;
        debug!("wmi: connected to ROOT\\WMI");
        Ok(svc)
    }
}

fn wmi_query(svc: &IWbemServices, q: &str) -> Result<Vec<IWbemClassObject>> {
    let mut out = Vec::new();
    unsafe {
        let en = svc.ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from(q),
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )
        .map_err(|e| anyhow::anyhow!("WMI query '{q}': {e}"))?;
        loop {
            let mut row = [None; 1];
            let mut n = 0u32;
            let _ = en.Next(WBEM_INFINITE, &mut row, &mut n);
            match (n, row[0].take()) {
                (1, Some(o)) => out.push(o),
                _ => break,
            }
        }
    }
    debug!("wmi: '{q}' -> {} row(s)", out.len());
    Ok(out)
}

fn var_i32(x: i32) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        (*v.Anonymous.Anonymous).vt = VT_I4;
        (*v.Anonymous.Anonymous).Anonymous.lVal = x;
    }
    v
}

fn var_u8(x: u8) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        (*v.Anonymous.Anonymous).vt = VT_UI1;
        (*v.Anonymous.Anonymous).Anonymous.bVal = x;
    }
    v
}

fn wmi_get_brightness() -> Option<u32> {
    let r = (|| -> Result<Option<u32>> {
        let svc = wmi()?;
        let rows = wmi_query(&svc, "SELECT CurrentBrightness FROM WmiMonitorBrightness")?;
        let Some(o) = rows.first() else { return Ok(None) };
        let mut v = VARIANT::default();
        unsafe {
            o.Get(w!("CurrentBrightness"), 0, &mut v, None, None)
                .map_err(|e| anyhow::anyhow!("Get(CurrentBrightness): {e}"))?;
            let vt = (*v.Anonymous.Anonymous).vt;
            let r = VariantToInt32(&v).map_err(|e| anyhow::anyhow!("VariantToInt32 (vt={}): {e}", vt.0));
            let _ = VariantClear(&mut v);
            Ok(Some(r? as u32))
        }
    })();
    match r {
        Ok(v) => {
            debug!("wmi: CurrentBrightness = {v:?}");
            v
        }
        Err(e) => {
            debug!("wmi: brightness read failed: {e:#}");
            None
        }
    }
}

fn wmi_set_brightness(pct: u32) -> Result<usize> {
    let svc = wmi()?;
    let rows = wmi_query(&svc, "SELECT * FROM WmiMonitorBrightnessMethods")?;
    if rows.is_empty() {
        return Ok(0);
    }
    unsafe {
        let mut cls = None;
        svc.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut cls), None)?;
        let cls = cls.context("WmiMonitorBrightnessMethods class")?;
        let mut in_sig = None;
        cls.GetMethod(w!("WmiSetBrightness"), 0, &mut in_sig, std::ptr::null_mut())?;
        let in_sig = in_sig.context("WmiSetBrightness signature")?;
        let mut n = 0;
        for inst in rows {
            let mut path = VARIANT::default();
            inst.Get(w!("__PATH"), 0, &mut path, None, None)?;
            if (*path.Anonymous.Anonymous).vt != VT_BSTR {
                bail!("WMI returned no __PATH");
            }
            let p = (*(*path.Anonymous.Anonymous).Anonymous.bstrVal).clone();
            let _ = VariantClear(&mut path);
            let path = p;
            let args = in_sig.SpawnInstance(0)?;
            args.Put(w!("Timeout"), 0, &var_i32(1), 0)?;
            args.Put(w!("Brightness"), 0, &var_u8(pct.min(100) as u8), 0)?;
            debug!("wmi: ExecMethod WmiSetBrightness({pct}) on {path}");
            svc.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &args, None, None)
                .map_err(|e| anyhow::anyhow!("WMI ExecMethod(WmiSetBrightness): {e}"))?;
            n += 1;
        }
        Ok(n)
    }
}

struct Physical(Vec<PHYSICAL_MONITOR>);
impl Drop for Physical {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            unsafe {
                let _ = DestroyPhysicalMonitors(&self.0);
            }
        }
    }
}

fn physical(hmon: HMONITOR) -> Physical {
    unsafe {
        let mut n = 0u32;
        if let Err(e) = GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut n) {
            debug!("ddc: GetNumberOfPhysicalMonitorsFromHMONITOR(0x{:x}) failed: {e}", hmon.0 as usize);
            return Physical(vec![]);
        }
        let mut v = vec![PHYSICAL_MONITOR::default(); n as usize];
        if n == 0 || GetPhysicalMonitorsFromHMONITOR(hmon, &mut v).is_err() {
            debug!("ddc: no physical monitors for hmon 0x{:x} (n={n})", hmon.0 as usize);
            return Physical(vec![]);
        }
        for pm in &v {
            debug!("ddc: physical monitor '{}'", from_wide(&{ pm.szPhysicalMonitorDescription }));
        }
        Physical(v)
    }
}

fn ddc_targets(index: Option<usize>) -> Result<Vec<HMONITOR>> {
    let all = monitors();
    Ok(match index {
        None => all.iter().map(|m| HMONITOR(m.hmon as *mut _)).collect(),
        Some(i) => vec![HMONITOR(monitor(Some(i))?.hmon as *mut _)],
    })
}

#[derive(Serialize)]
pub struct Brightness {
    pub source: String,
    pub percent: u32,
}

/// DDC/CI brightness (VCP 0x10) as (current, max); the standard command most monitors obey.
/// Falls back to the high-level API (which some drivers implement differently).
fn ddc_brightness(h: HANDLE) -> Option<(u32, u32, bool)> {
    unsafe {
        let (mut cur, mut max) = (0u32, 0u32);
        if GetVCPFeatureAndVCPFeatureReply(h, 0x10, None, &mut cur, Some(&mut max)) != 0 && max > 0 {
            debug!("ddc: VCP 0x10 -> cur={cur} max={max}");
            return Some((cur, max, true));
        }
        let (mut lo, mut c, mut hi) = (0u32, 0u32, 0u32);
        if GetMonitorBrightness(h, &mut lo, &mut c, &mut hi) != 0 && hi > lo {
            debug!("ddc: GetMonitorBrightness -> min={lo} cur={c} max={hi}");
            return Some((c - lo, hi - lo, false));
        }
        debug!("ddc: monitor does not answer DDC/CI brightness: {}", windows::core::Error::from_win32());
        None
    }
}

pub fn get_brightness(index: Option<usize>) -> Result<Vec<Brightness>> {
    let mut out = Vec::new();
    if index.is_none()
        && let Some(b) = wmi_get_brightness()
    {
        out.push(Brightness { source: "internal (WMI)".into(), percent: b });
    }
    for (i, hm) in ddc_targets(index)?.into_iter().enumerate() {
        for pm in &physical(hm).0 {
            if let Some((cur, max, _)) = ddc_brightness(pm.hPhysicalMonitor) {
                out.push(Brightness {
                    source: format!("monitor {} (DDC/CI) {}", index.unwrap_or(i), from_wide(&{ pm.szPhysicalMonitorDescription })),
                    percent: (cur * 100 + max / 2) / max,
                });
            }
        }
    }
    if out.is_empty() {
        bail!("no brightness-controllable display (laptop panel via WMI or monitor with DDC/CI enabled)");
    }
    Ok(out)
}

/// `relative`: pct is a delta. Returns number of displays changed.
pub fn set_brightness(index: Option<usize>, pct: i32, relative: bool) -> Result<usize> {
    let mut n = 0;
    let mut ignored = Vec::new();
    if index.is_none() {
        let target = if relative { wmi_get_brightness().map(|c| c as i32 + pct) } else { Some(pct) };
        if let Some(t) = target {
            match wmi_set_brightness(t.clamp(0, 100) as u32) {
                Ok(k) => {
                    debug!("brightness: WMI set {t}% on {k} panel(s)");
                    n += k
                }
                Err(e) => warn!("brightness: WMI set failed: {e:#}"),
            }
        }
    }
    for hm in ddc_targets(index)? {
        for pm in &physical(hm).0 {
            let h = pm.hPhysicalMonitor;
            let Some((cur, max, vcp)) = ddc_brightness(h) else { continue };
            let cur_pct = ((cur * 100 + max / 2) / max) as i32;
            let t = if relative { cur_pct + pct } else { pct }.clamp(0, 100) as u32;
            let raw = (t * max + 50) / 100;
            if raw == cur {
                n += 1;
                continue;
            }
            let ok = unsafe { SetVCPFeature(h, 0x10, raw) };
            debug!("ddc: SetVCPFeature(0x10, {raw}) {cur_pct}% -> {t}% ok={ok}");
            // verify: some monitors acknowledge and ignore; then try the high-level API once
            crate::util::sleep_ms(80);
            let landed = |want: u32| ddc_brightness(h).is_some_and(|(c, m, _)| c * 100 / m.max(1) == want * 100 / max || c == want);
            if ok != 0 && landed(raw) {
                n += 1;
                continue;
            }
            if vcp {
                let (mut lo, mut c, mut hi) = (0u32, 0u32, 0u32);
                unsafe {
                    if GetMonitorBrightness(h, &mut lo, &mut c, &mut hi) != 0 && hi > lo {
                        let r = lo + t * (hi - lo) / 100;
                        let ok2 = SetMonitorBrightness(h, r);
                        debug!("ddc: SetMonitorBrightness({r}) ok={ok2}");
                        crate::util::sleep_ms(80);
                    }
                }
            }
            if landed(raw) {
                n += 1;
            } else {
                ignored.push(from_wide(&{ pm.szPhysicalMonitorDescription }));
            }
        }
    }
    if n == 0 {
        if !ignored.is_empty() {
            bail!(
                "{} accepted the brightness command but didn't change — its brightness is probably locked by the \
                 current picture mode (HDR, dynamic contrast, eco / auto brightness); change that in the monitor's menu",
                ignored.join(", ")
            );
        }
        bail!("no brightness-controllable display found");
    }
    Ok(n)
}

// ---------------------------------------------------------------- input source (DDC/CI VCP 0x60)

use crate::common::monitor_input::{input_name, parse_input};

/// Input codes listed in the monitor's capability string: "... vcp(... 60(0F 11 12) ...)".
fn caps_inputs(h: HANDLE) -> Vec<u32> {
    unsafe {
        let mut len = 0u32;
        if GetCapabilitiesStringLength(h, &mut len) == 0 || len == 0 {
            return vec![];
        }
        let mut buf = vec![0u8; len as usize];
        if CapabilitiesRequestAndCapabilitiesReply(h, &mut buf) == 0 {
            return vec![];
        }
        let caps = String::from_utf8_lossy(&buf).to_uppercase();
        debug!("ddc: capabilities {caps}");
        let Some(vcp) = caps.find("VCP(") else { return vec![] };
        let rest = &caps[vcp + 4..];
        // find " 60(" / "(60(" at nesting depth 1 of the vcp list
        let bytes = rest.as_bytes();
        let mut depth = 0;
        for i in 0..bytes.len() {
            match bytes[i] {
                b'(' => depth += 1,
                b')' => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                _ if depth == 0 && rest[i..].starts_with("60(") && (i == 0 || bytes[i - 1] == b' ') => {
                    let list = &rest[i + 3..];
                    let end = list.find(')').unwrap_or(0);
                    return list[..end].split_whitespace().filter_map(|x| u32::from_str_radix(x, 16).ok()).collect();
                }
                _ => {}
            }
        }
        vec![]
    }
}

#[derive(Serialize)]
pub struct InputInfo {
    pub monitor: usize,
    pub name: String,
    pub current: String,
    pub current_code: u32,
    pub supported: Vec<String>,
}

/// DDC/CI monitors that answer the input-source query: (index, handle owner, physical monitor).
fn input_monitors(index: Option<usize>) -> Result<Vec<(usize, Physical)>> {
    let all = monitors();
    let mut out = Vec::new();
    for (i, m) in all.iter().enumerate() {
        if index.is_some_and(|x| x != i) {
            continue;
        }
        out.push((i, physical(HMONITOR(m.hmon as *mut _))));
    }
    if let Some(i) = index
        && out.is_empty()
    {
        bail!("no monitor {i} (see `ncmd monitor list`)");
    }
    Ok(out)
}

pub fn get_inputs(index: Option<usize>) -> Result<Vec<InputInfo>> {
    let mut out = Vec::new();
    for (i, phys) in input_monitors(index)? {
        for pm in &phys.0 {
            let mut cur = 0u32;
            let ok = unsafe { GetVCPFeatureAndVCPFeatureReply(pm.hPhysicalMonitor, 0x60, None, &mut cur, None) };
            debug!("ddc: monitor {i} input (VCP 0x60) ok={ok} value=0x{cur:02X}");
            if ok == 0 {
                continue;
            }
            let cur = cur & 0xFF; // some monitors put garbage in the high byte
            out.push(InputInfo {
                monitor: i,
                name: from_wide(&{ pm.szPhysicalMonitorDescription }),
                current: input_name(cur),
                current_code: cur,
                supported: caps_inputs(pm.hPhysicalMonitor).into_iter().map(input_name).collect(),
            });
        }
    }
    if out.is_empty() {
        bail!("no monitor answers DDC/CI input queries (enable DDC/CI in the monitor's on-screen menu; laptop panels and TVs usually can't)");
    }
    Ok(out)
}

/// Switch input. With several DDC/CI monitors, `index` is required.
pub fn set_input(index: Option<usize>, spec: &str) -> Result<String> {
    let code = parse_input(spec)?;
    let mons = input_monitors(index)?; // owns the handles until the end of this function
    let mut candidates = Vec::new();
    for (i, phys) in &mons {
        for pm in &phys.0 {
            let mut cur = 0u32;
            if unsafe { GetVCPFeatureAndVCPFeatureReply(pm.hPhysicalMonitor, 0x60, None, &mut cur, None) } != 0 {
                candidates.push((*i, pm.hPhysicalMonitor, from_wide(&{ pm.szPhysicalMonitorDescription })));
            }
        }
    }
    match candidates.as_slice() {
        [] => Err(anyhow::anyhow!("no monitor answers DDC/CI (enable DDC/CI in the monitor's on-screen menu)")),
        [(i, h, name)] => {
            let ok = unsafe { SetVCPFeature(*h, 0x60, code) };
            debug!("ddc: monitor {i} SetVCPFeature(0x60, 0x{code:02X}) ok={ok}");
            if ok == 0 {
                Err(anyhow::anyhow!("monitor {i} ({name}) refused input {}: {}", input_name(code), windows::core::Error::from_win32()))
            } else {
                Ok(format!("monitor {i} ({name}) -> {}", input_name(code)))
            }
        }
        many => Err(anyhow::anyhow!(
            "{} monitors support input switching; pick one with -m: {}",
            many.len(),
            many.iter().map(|(i, _, n)| format!("{i} = {n}")).collect::<Vec<_>>().join(", ")
        )),
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn input_names() {
        assert_eq!(parse_input("HDMI").unwrap(), 0x11);
        assert_eq!(parse_input("hdmi2").unwrap(), 0x12);
        assert_eq!(parse_input("DisplayPort").unwrap(), 0x0F);
        assert_eq!(parse_input("usb-c").unwrap(), 0x1B);
        assert_eq!(parse_input("0x0f").unwrap(), 0x0F);
        assert_eq!(parse_input("17").unwrap(), 0x11);
        assert!(parse_input("toaster").is_err());
        assert_eq!(input_name(0x11), "hdmi1");
        assert_eq!(input_name(0x99), "0x99");
    }
}
