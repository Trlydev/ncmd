//! `ncmd cdrom open|close [drive]` (replaces NirCmd cdrom).

use anyhow::{Result, bail};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};

use crate::util::h;

const DRIVE_CDROM: u32 = 5;

pub fn drives() -> Vec<char> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| (b'A' + i) as char)
        .filter(|c| unsafe { GetDriveTypeW(&h(&format!("{c}:\\"))) } == DRIVE_CDROM)
        .collect()
}

/// Open (eject) or close the tray. `drive`: "D", "D:", or None = first optical drive.
pub fn door(drive: Option<&str>, open: bool) -> Result<char> {
    let all = drives();
    let d = match drive.and_then(|d| d.chars().next()).map(|c| c.to_ascii_uppercase()) {
        Some(c) if all.contains(&c) => c,
        Some(c) => bail!("{c}: is not an optical drive (found: {})", if all.is_empty() { "none".into() } else { all.iter().map(|c| format!("{c}:")).collect::<Vec<_>>().join(" ") }),
        None => *all.first().ok_or_else(|| anyhow::anyhow!("this PC has no CD/DVD drive"))?,
    };
    crate::shell::mci(&format!("open {d}: type cdaudio alias ncmdcd shareable"))?;
    let r = crate::shell::mci(&format!("set ncmdcd door {}", if open { "open" } else { "closed" }));
    let _ = crate::shell::mci("close ncmdcd");
    r?;
    Ok(d)
}
