//! Virtual desktops (`ncmd workspace`, `ncmd win pin`). Listing uses the documented
//! IVirtualDesktopManager; switching, moving windows and pinning use Explorer's internal
//! interfaces (the ones PowerToys and MScholtes/VirtualDesktop use). Those change between
//! Windows releases, so they are only used on the layout we know: Windows 11 24H2 (build 26100)
//! and newer; older builds get a clear message instead of a wrong call.

use std::ffi::c_void;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_LOCAL_SERVER, CoCreateInstance, IServiceProvider};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::core::{GUID, HRESULT, HSTRING, Interface};

const CLSID_IMMERSIVE_SHELL: GUID = GUID::from_u128(0xC2F03A33_21F5_47FA_B4BB_156362A2F239);
const CLSID_VDM_INTERNAL: GUID = GUID::from_u128(0xC5E0CDCA_7B6E_41B2_9FC4_D93975CC467B);
const CLSID_PINNED_APPS: GUID = GUID::from_u128(0xB5A399E7_1C87_46B8_88E9_FC5747B171BD);
const IID_VDM_INTERNAL: GUID = GUID::from_u128(0x53F5CA0B_158F_4124_900C_057158060B27);
const IID_VIEW_COLLECTION: GUID = GUID::from_u128(0x1841C6D7_4F9D_42C0_AF41_8747538F10E5);
const IID_PINNED_APPS: GUID = GUID::from_u128(0x4CE81583_1E4C_4632_A621_07A53543148F);
const IID_VIRTUAL_DESKTOP: GUID = GUID::from_u128(0x3F07F4BE_B107_441A_AF0F_39D82529072C);
const MIN_BUILD: u32 = 26100;

fn build() -> u32 {
    crate::reg::get(r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuild").ok().and_then(|v| v.data.as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
}

/// A raw COM pointer whose methods are called by vtable slot.
struct Raw(*mut c_void);

impl Raw {
    /// The function in vtable slot `i`.
    unsafe fn slot<F: Copy>(&self, i: usize) -> F {
        unsafe {
            let vtbl = *(self.0 as *const *const usize);
            let f = *vtbl.add(i);
            std::mem::transmute_copy(&f)
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let release: unsafe extern "system" fn(*mut c_void) -> u32 = self.slot(2);
                release(self.0);
            }
        }
    }
}

fn check(hr: HRESULT, what: &str) -> Result<()> {
    if hr.is_err() {
        bail!("virtual desktops: {what} failed ({})", windows::core::Error::from(hr).message());
    }
    Ok(())
}

/// IServiceProvider::QueryService for an interface the windows crate doesn't know.
fn query(sp: &IServiceProvider, service: &GUID, iid: &GUID) -> windows::core::Result<Raw> {
    unsafe {
        let raw = sp.as_raw();
        let vtbl = *(raw as *const *const usize);
        let f: unsafe extern "system" fn(*mut c_void, *const GUID, *const GUID, *mut *mut c_void) -> HRESULT = std::mem::transmute(*vtbl.add(3));
        let mut p: *mut c_void = std::ptr::null_mut();
        f(raw, service, iid, &mut p).ok()?;
        Ok(Raw(p))
    }
}

struct Shell {
    vdm: Raw,
    views: Raw,
}

fn shell() -> Result<Shell> {
    let b = build();
    if b < MIN_BUILD {
        bail!("switching / moving virtual desktops needs Windows 11 24H2 or newer (this is build {b}); listing works");
    }
    unsafe {
        let sp: IServiceProvider = CoCreateInstance(&CLSID_IMMERSIVE_SHELL, None, CLSCTX_LOCAL_SERVER).context("Explorer's shell service (is Explorer running?)")?;
        let vdm = query(&sp, &CLSID_VDM_INTERNAL, &IID_VDM_INTERNAL).map_err(|e| anyhow::anyhow!("this Windows build's virtual desktop interface isn't supported yet ({})", e.message()))?;
        let views = query(&sp, &IID_VIEW_COLLECTION, &IID_VIEW_COLLECTION).context("application view collection")?;
        Ok(Shell { vdm, views })
    }
}

impl Shell {
    fn desktops(&self) -> Result<Vec<Raw>> {
        unsafe {
            let get_desktops: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT = self.vdm.slot(7);
            let mut arr: *mut c_void = std::ptr::null_mut();
            check(get_desktops(self.vdm.0, &mut arr), "list desktops")?;
            let arr = Raw(arr);
            // IObjectArray: GetCount (3), GetAt (4)
            let count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT = arr.slot(3);
            let get_at: unsafe extern "system" fn(*mut c_void, u32, *const GUID, *mut *mut c_void) -> HRESULT = arr.slot(4);
            let mut n = 0u32;
            check(count(arr.0, &mut n), "count desktops")?;
            let mut v = Vec::new();
            for i in 0..n {
                let mut d: *mut c_void = std::ptr::null_mut();
                check(get_at(arr.0, i, &IID_VIRTUAL_DESKTOP, &mut d), "get desktop")?;
                v.push(Raw(d));
            }
            Ok(v)
        }
    }

    fn current(&self) -> Result<Raw> {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT = self.vdm.slot(6);
            let mut d: *mut c_void = std::ptr::null_mut();
            check(f(self.vdm.0, &mut d), "current desktop")?;
            Ok(Raw(d))
        }
    }

    fn view(&self, w: HWND) -> Result<Raw> {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, HWND, *mut *mut c_void) -> HRESULT = self.views.slot(6);
            let mut v: *mut c_void = std::ptr::null_mut();
            check(f(self.views.0, w, &mut v), "find the window's view (a window on the taskbar?)")?;
            Ok(Raw(v))
        }
    }
}

fn desktop_id(d: &Raw) -> Result<GUID> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut GUID) -> HRESULT = d.slot(4);
        let mut g = GUID::zeroed();
        check(f(d.0, &mut g), "desktop id")?;
        Ok(g)
    }
}

fn desktop_name(d: &Raw) -> String {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT = d.slot(5);
        let mut h: *mut c_void = std::ptr::null_mut();
        if f(d.0, &mut h).is_err() || h.is_null() {
            return String::new();
        }
        let s: HSTRING = std::mem::transmute(h);
        s.to_string()
    }
}

#[derive(Serialize)]
pub struct Workspace {
    pub name: String,
    pub monitor: String,
    pub windows: usize,
    pub active: bool,
}

/// Desktop GUIDs and names from the registry (works on every Windows 10/11 build).
fn registry_desktops() -> (Vec<GUID>, Option<GUID>) {
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops";
    let guids = |v: &serde_json::Value| -> Vec<GUID> {
        let hex = v.as_str().unwrap_or_default().replace(' ', "");
        let bytes: Vec<u8> = (0..hex.len() / 2).filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()).collect();
        bytes.chunks_exact(16).map(|c| GUID::from_values(u32::from_le_bytes([c[0], c[1], c[2], c[3]]), u16::from_le_bytes([c[4], c[5]]), u16::from_le_bytes([c[6], c[7]]), c[8..16].try_into().unwrap())).collect()
    };
    let ids = crate::reg::get(key, "VirtualDesktopIDs").map(|v| guids(&v.data)).unwrap_or_default();
    let cur = crate::reg::get(key, "CurrentVirtualDesktop").ok().and_then(|v| guids(&v.data).first().copied());
    (ids, cur)
}

fn registry_name(g: &GUID) -> String {
    let key = format!(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops\Desktops\{{{g:?}}}");
    crate::reg::get(&key, "Name").ok().and_then(|v| v.data.as_str().map(str::to_string)).unwrap_or_default()
}

pub fn list() -> Result<Vec<Workspace>> {
    // with the internal interface when available (exact), else the registry
    let (ids, current, names): (Vec<GUID>, Option<GUID>, Vec<String>) = match shell() {
        Ok(sh) => {
            let ds = sh.desktops()?;
            let cur = desktop_id(&sh.current()?).ok();
            (ds.iter().map(desktop_id).collect::<Result<_>>()?, cur, ds.iter().map(desktop_name).collect())
        }
        Err(_) => {
            let (ids, cur) = registry_desktops();
            let names = ids.iter().map(registry_name).collect();
            (ids, cur, names)
        }
    };
    if ids.is_empty() {
        return Ok(vec![Workspace { name: "1".into(), monitor: String::new(), windows: crate::window::list(false).len(), active: true }]);
    }
    // windows per desktop: the documented manager knows each window's desktop
    let mgr: Option<IVirtualDesktopManager> = unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok() };
    let mut counts = vec![0usize; ids.len()];
    if let Some(m) = &mgr {
        for w in crate::window::list(false) {
            let Some(raw) = w.hwnd.strip_prefix("0x").and_then(|x| usize::from_str_radix(x, 16).ok()) else { continue };
            let h = HWND(raw as *mut c_void);
            if let Ok(g) = unsafe { m.GetWindowDesktopId(h) }
                && let Some(i) = ids.iter().position(|x| *x == g)
            {
                counts[i] += 1;
            }
        }
    }
    Ok(ids
        .iter()
        .enumerate()
        .map(|(i, g)| Workspace {
            name: if names[i].is_empty() { (i + 1).to_string() } else { format!("{} ({})", i + 1, names[i]) },
            monitor: String::new(),
            windows: counts[i],
            active: Some(*g) == current,
        })
        .collect())
}

/// "2" (1-based) or a desktop's name.
fn pick(sh: &Shell, name: &str) -> Result<Raw> {
    let ds = sh.desktops()?;
    let n = ds.len();
    if let Ok(i) = name.parse::<usize>() {
        if i == 0 || i > n {
            bail!("there {} {n} virtual desktop{} (Win+Ctrl+D makes another)", if n == 1 { "is" } else { "are" }, if n == 1 { "" } else { "s" });
        }
        return Ok(ds.into_iter().nth(i - 1).unwrap());
    }
    ds.into_iter().find(|d| desktop_name(d).eq_ignore_ascii_case(name)).with_context(|| format!("no virtual desktop named '{name}'"))
}

pub fn switch(name: &str) -> Result<()> {
    let sh = shell()?;
    let d = pick(&sh, name)?;
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT = sh.vdm.slot(9);
        check(f(sh.vdm.0, d.0), "switch desktop")
    }
}

pub fn move_window(w: HWND, name: &str, follow: bool) -> Result<()> {
    let sh = shell()?;
    let d = pick(&sh, name)?;
    let v = sh.view(w)?;
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT = sh.vdm.slot(4);
        check(f(sh.vdm.0, v.0, d.0), "move the window")?;
        if follow {
            let s: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT = sh.vdm.slot(9);
            check(s(sh.vdm.0, d.0), "switch desktop")?;
        }
    }
    Ok(())
}

/// Show a window on every virtual desktop. Returns the new state.
pub fn pin(w: HWND, t: crate::util::Toggle) -> Result<bool> {
    let sh = shell()?;
    let v = sh.view(w)?;
    unsafe {
        let sp: IServiceProvider = CoCreateInstance(&CLSID_IMMERSIVE_SHELL, None, CLSCTX_LOCAL_SERVER)?;
        let pins = query(&sp, &CLSID_PINNED_APPS, &IID_PINNED_APPS).context("pinned apps service")?;
        let is: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i32) -> HRESULT = pins.slot(6);
        let mut cur = 0i32;
        check(is(pins.0, v.0, &mut cur), "pin state")?;
        let want = t.apply(cur != 0);
        if want != (cur != 0) {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT = pins.slot(if want { 7 } else { 8 });
            check(f(pins.0, v.0), "pin the window")?;
        }
        Ok(want)
    }
}
