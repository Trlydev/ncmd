//! `ncmd drive` on Windows: USB / removable volumes. Eject = "Safely remove hardware" (flushes and
//! dismounts every volume on the device, then asks Plug and Play to remove it). Mount / unmount
//! give / take the drive letter (needs an elevated terminal, like Disk Management).

use std::ffi::c_void;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::*;
use windows::core::PCWSTR;

use crate::util::{from_wide, h};

#[derive(Serialize, Clone)]
pub struct Drive {
    pub device: String,
    pub label: String,
    pub size: String,
    pub fstype: String,
    pub mountpoint: String,
    /// \\?\Volume{…}\
    #[serde(skip)]
    volume: String,
    #[serde(skip)]
    disk: u32,
}

fn size_str(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.1}G", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{}M", b >> 20),
        b => format!("{}K", b >> 10),
    }
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open_dev(path: &str, access: u32) -> Result<Handle> {
    let hd = unsafe { CreateFileW(&h(path), access, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) }.with_context(|| format!("open {path}"))?;
    Ok(Handle(hd))
}

/// (USB or removable?, disk number) for a volume.
fn volume_info(vol: &str) -> Option<(bool, u32)> {
    let dev = open_dev(vol.trim_end_matches('\\'), 0).ok()?;
    unsafe {
        let q = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, ..Default::default() };
        let mut buf = [0u8; 1024];
        let mut n = 0u32;
        DeviceIoControl(dev.0, IOCTL_STORAGE_QUERY_PROPERTY, Some(&q as *const _ as *const c_void), size_of::<STORAGE_PROPERTY_QUERY>() as u32, Some(buf.as_mut_ptr() as *mut c_void), buf.len() as u32, Some(&mut n), None).ok()?;
        let d = &*(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR);
        let usb = d.BusType == BusTypeUsb || d.RemovableMedia;
        let mut num = STORAGE_DEVICE_NUMBER::default();
        DeviceIoControl(dev.0, IOCTL_STORAGE_GET_DEVICE_NUMBER, None, 0, Some(&mut num as *mut _ as *mut c_void), size_of::<STORAGE_DEVICE_NUMBER>() as u32, Some(&mut n), None).ok()?;
        Some((usb, num.DeviceNumber))
    }
}

pub fn drives() -> Result<Vec<Drive>> {
    let mut out = Vec::new();
    unsafe {
        let mut name = [0u16; 64];
        let Ok(fh) = FindFirstVolumeW(&mut name) else { return Ok(out) };
        loop {
            let vol = from_wide(&name);
            // optical drives have `ncmd cdrom`
            let cd = GetDriveTypeW(&h(&vol)) == 5; // DRIVE_CDROM
            if !cd && let Some((true, disk)) = volume_info(&vol) {
                let mut paths = [0u16; 512];
                let mut n = 0u32;
                let _ = GetVolumePathNamesForVolumeNameW(&h(&vol), Some(&mut paths), &mut n);
                let mount = from_wide(&paths);
                let (mut label, mut fs) = ([0u16; 261], [0u16; 64]);
                let _ = GetVolumeInformationW(&h(&vol), Some(&mut label), None, None, None, Some(&mut fs));
                let mut total = 0u64;
                let _ = GetDiskFreeSpaceExW(&h(&vol), None, Some(&mut total), None);
                out.push(Drive {
                    device: if mount.is_empty() { vol.clone() } else { mount.trim_end_matches('\\').to_string() },
                    label: from_wide(&label),
                    size: if total > 0 { size_str(total) } else { "-".into() },
                    fstype: from_wide(&fs),
                    mountpoint: mount,
                    volume: vol,
                    disk,
                });
            }
            if FindNextVolumeW(fh, &mut name).is_err() {
                break;
            }
        }
        let _ = FindVolumeClose(fh);
    }
    Ok(out)
}

fn pick(name: Option<&str>) -> Result<Drive> {
    let all = drives()?;
    if all.is_empty() {
        bail!("no USB / removable drive found");
    }
    let hits: Vec<Drive> = match name {
        None => all,
        Some(n) => {
            let n = n.trim_end_matches(['\\', ':']).to_lowercase();
            all.into_iter().filter(|d| d.device.trim_end_matches(':').to_lowercase() == n || d.label.to_lowercase() == n).collect()
        }
    };
    match hits.len() {
        1 => Ok(hits.into_iter().next().unwrap()),
        0 => bail!("no drive '{}' — `ncmd drive list` shows them", name.unwrap_or_default()),
        _ => bail!("several drives: say which ({})", hits.iter().map(|d| if d.label.is_empty() { d.device.clone() } else { d.label.clone() }).collect::<Vec<_>>().join(", ")),
    }
}

/// Flush, lock and dismount a volume so nothing is cached or open on it.
fn dismount(vol: &str) -> Result<()> {
    let dev = open_dev(vol.trim_end_matches('\\'), (GENERIC_READ | GENERIC_WRITE).0)?;
    unsafe {
        let _ = FlushFileBuffers(dev.0);
        let mut n = 0u32;
        let mut locked = false;
        for _ in 0..20 {
            if DeviceIoControl(dev.0, FSCTL_LOCK_VOLUME, None, 0, None, 0, Some(&mut n), None).is_ok() {
                locked = true;
                break;
            }
            crate::util::sleep_ms(100);
        }
        if !locked {
            bail!("a program still has files open on it — close it and try again");
        }
        DeviceIoControl(dev.0, FSCTL_DISMOUNT_VOLUME, None, 0, None, 0, Some(&mut n), None).context("dismount")?;
    }
    Ok(())
}

pub fn unmount(name: Option<&str>) -> Result<String> {
    let d = pick(name)?;
    if d.mountpoint.is_empty() {
        return Ok(format!("{} has no drive letter", d.device));
    }
    if !crate::util::is_elevated() {
        bail!("removing a drive letter needs an elevated terminal (or `ncmd drive eject` to remove the drive)");
    }
    dismount(&d.volume)?;
    unsafe { DeleteVolumeMountPointW(&h(&d.mountpoint)) }.context("remove the drive letter")?;
    Ok(format!("unmounted {}", d.device))
}

pub fn mount(name: Option<&str>) -> Result<String> {
    let d = pick(name)?;
    if !d.mountpoint.is_empty() {
        return Ok(format!("{} is already mounted at {}", d.label, d.mountpoint));
    }
    if !crate::util::is_elevated() {
        bail!("giving a drive a letter needs an elevated terminal");
    }
    let used = unsafe { GetLogicalDrives() };
    let letter = (b'D'..=b'Z').find(|c| used & (1 << (c - b'A')) == 0).context("no free drive letter")? as char;
    let mp = format!("{letter}:\\");
    unsafe { SetVolumeMountPointW(&h(&mp), &h(&d.volume)) }.context("assign the drive letter")?;
    Ok(format!("Mounted {} at {letter}:", if d.label.is_empty() { "the drive".into() } else { d.label }))
}

/// The Plug-and-Play device for disk number `disk`.
fn disk_devinst(disk: u32) -> Result<u32> {
    unsafe {
        let set = SetupDiGetClassDevsW(Some(&GUID_DEVINTERFACE_DISK), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE)?;
        let mut i = 0;
        let mut found = None;
        loop {
            let mut ifd = SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInterfaces(set, None, &GUID_DEVINTERFACE_DISK, i, &mut ifd).is_err() {
                break;
            }
            i += 1;
            let mut need = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(set, &ifd, None, 0, Some(&mut need), None);
            let mut buf = vec![0u8; need as usize + 8];
            let det = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*det).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let mut dev = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiGetDeviceInterfaceDetailW(set, &ifd, Some(det), need, None, Some(&mut dev)).is_err() {
                continue;
            }
            let path = PCWSTR((*det).DevicePath.as_ptr()).to_string().unwrap_or_default();
            let Ok(hd) = open_dev(&path, 0) else { continue };
            let mut num = STORAGE_DEVICE_NUMBER::default();
            let mut n = 0u32;
            if DeviceIoControl(hd.0, IOCTL_STORAGE_GET_DEVICE_NUMBER, None, 0, Some(&mut num as *mut _ as *mut c_void), size_of::<STORAGE_DEVICE_NUMBER>() as u32, Some(&mut n), None).is_ok() && num.DeviceNumber == disk {
                found = Some(dev.DevInst);
                break;
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        found.context("couldn't find the drive's device")
    }
}

pub fn eject(name: Option<&str>) -> Result<String> {
    let d = pick(name)?;
    // every volume on the same device
    for v in drives()?.into_iter().filter(|v| v.disk == d.disk) {
        dismount(&v.volume).with_context(|| format!("{}", v.device))?;
    }
    let inst = disk_devinst(d.disk)?;
    unsafe {
        let mut veto = PNP_VETO_TYPE::default();
        let mut vname = [0u16; 260];
        // the disk itself, else its parent (the USB device)
        let mut r = CM_Request_Device_EjectW(inst, Some(&mut veto), Some(&mut vname), 0);
        if r != CR_SUCCESS {
            let mut parent = 0u32;
            if CM_Get_Parent(&mut parent, inst, 0) == CR_SUCCESS {
                r = CM_Request_Device_EjectW(parent, Some(&mut veto), Some(&mut vname), 0);
            }
        }
        if r != CR_SUCCESS || veto != PNP_VetoTypeUnknown {
            bail!("Windows refused to remove it ({}) — a program may be using it", if veto != PNP_VetoTypeUnknown { from_wide(&vname) } else { format!("code {}", r.0) });
        }
    }
    Ok(format!("{} can be removed now", if d.label.is_empty() { d.device } else { d.label }))
}
