//! `ncmd file time …` (replaces setfiletime, clonefiletime, setfilefoldertime).

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Time::*;

use crate::util::h;

/// "now", "2026-12-16", "2026-12-16 15:30", "2026-12-16 15:30:05" (also with T) — local time.
pub fn parse_time(s: &str) -> Result<FILETIME> {
    let s = s.trim();
    let utc = if s.eq_ignore_ascii_case("now") {
        return Ok(unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() });
    } else {
        let bad = || anyhow::anyhow!("'{s}': use a time like 2026-12-16, \"2026-12-16 15:30\" or now");
        let (date, time) = s.split_once([' ', 'T']).unwrap_or((s, "00:00:00"));
        let d: Vec<u16> = date.split('-').map(|x| x.parse().map_err(|_| bad())).collect::<Result<_>>()?;
        let t: Vec<u16> = time.split(':').map(|x| x.parse().map_err(|_| bad())).collect::<Result<_>>()?;
        if d.len() != 3 || t.is_empty() || t.len() > 3 {
            return Err(bad());
        }
        let local = SYSTEMTIME {
            wYear: d[0],
            wMonth: d[1],
            wDay: d[2],
            wHour: t[0],
            wMinute: *t.get(1).unwrap_or(&0),
            wSecond: *t.get(2).unwrap_or(&0),
            ..Default::default()
        };
        let mut utc = SYSTEMTIME::default();
        unsafe { TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).map_err(|_| bad())? };
        utc
    };
    let mut ft = FILETIME::default();
    unsafe { SystemTimeToFileTime(&utc, &mut ft).context("invalid date")? };
    Ok(ft)
}

fn fmt(ft: &FILETIME) -> String {
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return "?".into();
        }
    }
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute, local.wSecond)
}

struct File(HANDLE);
impl Drop for File {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Files and folders (FILE_FLAG_BACKUP_SEMANTICS opens directories).
fn open(p: &Path, write: bool) -> Result<File> {
    let access = if write { FILE_WRITE_ATTRIBUTES.0 } else { FILE_READ_ATTRIBUTES.0 };
    unsafe {
        CreateFileW(
            &h(&p.display().to_string()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .map(File)
        .with_context(|| format!("{}: can't open (missing, or in use / no permission?)", p.display()))
    }
}

#[derive(Serialize)]
pub struct Times {
    pub path: String,
    pub created: String,
    pub modified: String,
    pub accessed: String,
}

fn raw_times(p: &Path) -> Result<[FILETIME; 3]> {
    let f = open(p, false)?;
    let mut t = [FILETIME::default(); 3];
    unsafe {
        let [c, a, m] = &mut t;
        GetFileTime(f.0, Some(c), Some(a), Some(m))?;
    }
    Ok(t) // created, accessed, modified
}

pub fn get(p: &Path) -> Result<Times> {
    let [c, a, m] = raw_times(p)?;
    Ok(Times { path: p.display().to_string(), created: fmt(&c), modified: fmt(&m), accessed: fmt(&a) })
}

pub fn set(p: &Path, created: Option<FILETIME>, modified: Option<FILETIME>, accessed: Option<FILETIME>) -> Result<()> {
    if created.is_none() && modified.is_none() && accessed.is_none() {
        bail!("nothing to set: give --modified, --created, --accessed, --all or --from");
    }
    let f = open(p, true)?;
    unsafe {
        SetFileTime(f.0, created.as_ref().map(|x| x as *const _), accessed.as_ref().map(|x| x as *const _), modified.as_ref().map(|x| x as *const _))
            .with_context(|| format!("set times of {}", p.display()))?;
    }
    Ok(())
}

/// Copy all three times from `from` (clonefiletime).
pub fn copy(from: &Path, to: &Path) -> Result<()> {
    let [c, a, m] = raw_times(from)?;
    set(to, Some(c), Some(m), Some(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert!(parse_time("now").is_ok());
        assert!(parse_time("2026-12-16").is_ok());
        assert!(parse_time("2026-12-16 15:30").is_ok());
        assert!(parse_time("2026-12-16T15:30:05").is_ok());
        assert!(parse_time("2026-13-40").is_err());
        assert!(parse_time("yesterday").is_err());
        let a = parse_time("2026-12-16 15:30").unwrap();
        assert_eq!(fmt(&a), "2026-12-16 15:30:00");
    }
}
