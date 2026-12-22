//! The devices that are in the PC right now, with their hardware ids and installed driver version
//! (a removed graphics card stays in the registry but isn't listed here).

use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::core::PCWSTR;

#[derive(Debug, Clone, Default)]
pub struct Device {
    pub name: String,
    /// "Display", "Net", "Bluetooth", "System" …
    pub class: String,
    /// "PCI\VEN_10DE&DEV_2F04&SUBSYS_…", upper case, most specific first
    pub ids: Vec<String>,
    pub version: String,
}

impl Device {
    pub fn has_vendor(&self, ven: &str) -> bool {
        self.ids.iter().any(|i| i.contains(ven))
    }
}

/// Every present device that has a driver.
pub fn present() -> Vec<Device> {
    let mut out = Vec::new();
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_ALLCLASSES) else { return out };
        let mut i = 0;
        loop {
            let mut d = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInfo(set, i, &mut d).is_err() {
                break;
            }
            i += 1;
            let prop = |p: SETUP_DI_REGISTRY_PROPERTY| -> Vec<String> {
                let mut buf = vec![0u8; 8192];
                if SetupDiGetDeviceRegistryPropertyW(set, &d, p, None, Some(&mut buf), None).is_err() {
                    return vec![];
                }
                let w: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                // REG_SZ or REG_MULTI_SZ: an empty string ends the list
                w.split(|c| *c == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
            };
            let ids: Vec<String> = prop(SPDRP_HARDWAREID).into_iter().map(|s| s.to_uppercase()).collect();
            let Some(driver) = prop(SPDRP_DRIVER).into_iter().next().filter(|_| !ids.is_empty()) else { continue };
            let version = crate::reg::get(&format!(r"HKLM\SYSTEM\CurrentControlSet\Control\Class\{driver}"), "DriverVersion").ok().and_then(|v| v.data.as_str().map(str::to_string)).unwrap_or_default();
            out.push(Device { name: prop(SPDRP_DEVICEDESC).into_iter().next().unwrap_or_default(), class: prop(SPDRP_CLASS).into_iter().next().unwrap_or_default(), ids, version });
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    out
}

/// Runs on a battery at times = a laptop (its GPU can need the maker's notebook driver).
pub fn laptop() -> bool {
    let mut s = windows::Win32::System::Power::SYSTEM_POWER_STATUS::default();
    // 128 = no battery, 255 = unknown
    unsafe { windows::Win32::System::Power::GetSystemPowerStatus(&mut s) }.is_ok() && !matches!(s.BatteryFlag, 128..=255)
}
