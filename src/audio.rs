#![allow(non_snake_case)]
use std::ffi::c_void;
use std::ptr::null;

use anyhow::{Result, bail};
use serde::Serialize;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, interface};

use crate::process;
use crate::util::{Toggle, norm_exe};

fn flow(mic: bool) -> EDataFlow {
    if mic { eCapture } else { eRender }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    Ok(unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? })
}

fn dev_name(d: &IMMDevice) -> String {
    unsafe {
        d.OpenPropertyStore(STGM_READ)
            .and_then(|s| s.GetValue(&PKEY_Device_FriendlyName))
            .map(|v| v.to_string())
            .unwrap_or_default()
    }
}

fn dev_id(d: &IMMDevice) -> Result<String> {
    unsafe {
        let p = d.GetId()?;
        let s = p.to_string()?;
        CoTaskMemFree(Some(p.0 as *const c_void));
        Ok(s)
    }
}

fn active_devices(mic: bool) -> Result<Vec<IMMDevice>> {
    let e = enumerator()?;
    unsafe {
        let col = e.EnumAudioEndpoints(flow(mic), DEVICE_STATE_ACTIVE)?;
        let n = col.GetCount()?;
        (0..n).map(|i| Ok(col.Item(i)?)).collect()
    }
}

/// `None` → default device. Otherwise case-insensitive substring of the friendly name, or exact id.
pub fn find_device(mic: bool, name: Option<&str>) -> Result<IMMDevice> {
    match name {
        None => {
            let d = unsafe { enumerator()?.GetDefaultAudioEndpoint(flow(mic), eMultimedia)? };
            debug!("audio: default {} device = '{}' id={}", if mic { "capture" } else { "render" }, dev_name(&d), dev_id(&d).unwrap_or_default());
            Ok(d)
        }
        Some(n) => {
            let n = n.to_lowercase();
            for d in active_devices(mic)? {
                let (name, id) = (dev_name(&d), dev_id(&d)?);
                debug!("audio: candidate '{name}' id={id}");
                if name.to_lowercase().contains(&n) || id.to_lowercase() == n {
                    debug!("audio: matched '{name}' for query '{n}'");
                    return Ok(d);
                }
            }
            bail!("no active {} device matching '{n}'", if mic { "recording" } else { "playback" })
        }
    }
}

fn endpoint(mic: bool, name: Option<&str>) -> Result<IAudioEndpointVolume> {
    Ok(unsafe { find_device(mic, name)?.Activate(CLSCTX_ALL, None)? })
}

#[derive(Serialize)]
pub struct VolState {
    pub device: String,
    pub volume: f32,
    pub muted: bool,
}

pub fn get(mic: bool, name: Option<&str>) -> Result<VolState> {
    let d = find_device(mic, name)?;
    let ep: IAudioEndpointVolume = unsafe { d.Activate(CLSCTX_ALL, None)? };
    unsafe {
        Ok(VolState {
            device: dev_name(&d),
            volume: (ep.GetMasterVolumeLevelScalar()? * 1000.0).round() / 10.0,
            muted: ep.GetMute()?.as_bool(),
        })
    }
}

pub fn set(mic: bool, name: Option<&str>, pct: f32) -> Result<()> {
    let ep = endpoint(mic, name)?;
    unsafe {
        debug!("audio: set volume {:.3} -> {:.3}", ep.GetMasterVolumeLevelScalar().unwrap_or(-1.0), (pct / 100.0).clamp(0.0, 1.0));
        ep.SetMasterVolumeLevelScalar((pct / 100.0).clamp(0.0, 1.0), null())?;
        debug!("audio: volume now {:.3}", ep.GetMasterVolumeLevelScalar().unwrap_or(-1.0));
    }
    Ok(())
}

pub fn change(mic: bool, name: Option<&str>, delta: f32) -> Result<f32> {
    let ep = endpoint(mic, name)?;
    unsafe {
        let old = ep.GetMasterVolumeLevelScalar()?;
        let v = (old + delta / 100.0).clamp(0.0, 1.0);
        debug!("audio: change volume {old:.3} -> {v:.3}");
        ep.SetMasterVolumeLevelScalar(v, null())?;
        Ok(v * 100.0)
    }
}

pub fn mute(mic: bool, name: Option<&str>, t: Toggle) -> Result<bool> {
    let ep = endpoint(mic, name)?;
    unsafe {
        let cur = ep.GetMute()?.as_bool();
        let m = t.apply(cur);
        debug!("audio: mute {cur} -> {m}");
        ep.SetMute(m, null())?;
        Ok(m)
    }
}

#[derive(Serialize)]
pub struct DeviceInfo {
    pub kind: &'static str,
    pub name: String,
    pub id: String,
    pub default: bool,
}

pub fn devices() -> Result<Vec<DeviceInfo>> {
    let mut out = Vec::new();
    for mic in [false, true] {
        let def = find_device(mic, None).ok().and_then(|d| dev_id(&d).ok());
        for d in active_devices(mic)? {
            let id = dev_id(&d)?;
            out.push(DeviceInfo {
                kind: if mic { "recording" } else { "playback" },
                name: dev_name(&d),
                default: def.as_deref() == Some(id.as_str()),
                id,
            });
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- default device (IPolicyConfig)
// Undocumented but stable since Windows 7; this is what the Sound control panel itself uses.

#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn GetMixFormat(&self, a: PCWSTR, b: *mut *mut c_void) -> HRESULT;
    fn GetDeviceFormat(&self, a: PCWSTR, b: i32, c: *mut *mut c_void) -> HRESULT;
    fn ResetDeviceFormat(&self, a: PCWSTR) -> HRESULT;
    fn SetDeviceFormat(&self, a: PCWSTR, b: *mut c_void, c: *mut c_void) -> HRESULT;
    fn GetProcessingPeriod(&self, a: PCWSTR, b: i32, c: *mut i64, d: *mut i64) -> HRESULT;
    fn SetProcessingPeriod(&self, a: PCWSTR, b: *mut i64) -> HRESULT;
    fn GetShareMode(&self, a: PCWSTR, b: *mut c_void) -> HRESULT;
    fn SetShareMode(&self, a: PCWSTR, b: *mut c_void) -> HRESULT;
    fn GetPropertyValue(&self, a: PCWSTR, b: i32, c: *const c_void, d: *mut c_void) -> HRESULT;
    fn SetPropertyValue(&self, a: PCWSTR, b: i32, c: *const c_void, d: *mut c_void) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
}

const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// Sets the default device for every role (console, multimedia, communications) unless `role` given.
pub fn set_default(mic: bool, name: &str, role: Option<ERole>) -> Result<String> {
    let d = find_device(mic, Some(name))?;
    let id = windows::core::HSTRING::from(dev_id(&d)?);
    debug!("audio: set default -> '{}' id={id}", dev_name(&d));
    let pc: IPolicyConfig = unsafe { CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL) }
        .map_err(|e| anyhow::anyhow!("CoCreateInstance(PolicyConfigClient) failed: {e}"))?;
    debug!("audio: IPolicyConfig created");
    let roles = match role {
        Some(r) => vec![r],
        None => vec![eConsole, eMultimedia, eCommunications],
    };
    for r in roles {
        let hr = unsafe { pc.SetDefaultEndpoint(PCWSTR(id.as_ptr()), r) };
        debug!("audio: SetDefaultEndpoint(role {}) -> {hr:?}", r.0);
        hr.ok().map_err(|e| anyhow::anyhow!("SetDefaultEndpoint(role {}) failed: {e}", r.0))?;
    }
    Ok(dev_name(&d))
}

// ---------------------------------------------------------------- per-application sessions

#[derive(Serialize)]
pub struct AppSession {
    pub pid: u32,
    pub process: String,
    pub device: String,
    pub volume: f32,
    pub muted: bool,
    #[serde(skip)]
    ctl: Option<ISimpleAudioVolume>,
}

/// All sessions on all active playback (or recording) devices — NirCmd only looked at the default one.
pub fn sessions(mic: bool) -> Result<Vec<AppSession>> {
    let names = process::name_map();
    let mut out = Vec::new();
    for d in active_devices(mic)? {
        let dname = dev_name(&d);
        let mgr: IAudioSessionManager2 = unsafe { d.Activate(CLSCTX_ALL, None)? };
        let en = unsafe { mgr.GetSessionEnumerator()? };
        for i in 0..unsafe { en.GetCount()? } {
            let Ok(s) = (unsafe { en.GetSession(i) }) else { continue };
            let Ok(s2) = s.cast::<IAudioSessionControl2>() else { continue };
            let pid = unsafe { s2.GetProcessId() }.unwrap_or(0);
            let Ok(vol) = s.cast::<ISimpleAudioVolume>() else { continue };
            let process = if pid == 0 {
                "System Sounds".to_string()
            } else {
                names.get(&pid).cloned().unwrap_or_else(|| format!("pid {pid}"))
            };
            debug!("audio: session pid={pid} process='{process}' device='{dname}'");
            unsafe {
                out.push(AppSession {
                    pid,
                    process,
                    device: dname.clone(),
                    volume: (vol.GetMasterVolume().unwrap_or(0.0) * 1000.0).round() / 10.0,
                    muted: vol.GetMute().map(|b| b.as_bool()).unwrap_or(false),
                    ctl: Some(vol),
                });
            }
        }
    }
    Ok(out)
}

fn matching(mic: bool, target: &str) -> Result<Vec<AppSession>> {
    let pid: Option<u32> = target.parse().ok();
    let want = norm_exe(target);
    let v: Vec<_> = sessions(mic)?
        .into_iter()
        .filter(|s| match pid {
            Some(p) => s.pid == p,
            None => norm_exe(&s.process) == want || (want == "system" && s.pid == 0),
        })
        .collect();
    debug!("audio: '{target}' matched {} session(s): {:?}", v.len(), v.iter().map(|s| (s.pid, &s.process, s.volume)).collect::<Vec<_>>());
    if v.is_empty() {
        bail!("no audio session for '{target}' (is it currently playing / has it opened audio?)");
    }
    Ok(v)
}

pub enum AppOp {
    Set(f32),
    Change(f32),
    Mute(Toggle),
}

pub fn app(mic: bool, target: &str, op: AppOp) -> Result<()> {
    for s in matching(mic, target)? {
        let c = s.ctl.as_ref().unwrap();
        unsafe {
            match op {
                AppOp::Set(p) => c.SetMasterVolume((p / 100.0).clamp(0.0, 1.0), null())?,
                AppOp::Change(d) => {
                    c.SetMasterVolume((c.GetMasterVolume()? + d / 100.0).clamp(0.0, 1.0), null())?
                }
                AppOp::Mute(t) => c.SetMute(t.apply(c.GetMute()?.as_bool()), null())?,
            }
        }
    }
    Ok(())
}
