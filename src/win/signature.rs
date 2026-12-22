//! Authenticode check with Windows' own verifier (WinVerifyTrust): is a downloaded installer
//! intact, trusted, and signed by the company we expect? No PowerShell, so it doesn't depend on
//! module paths, execution policy or console encoding.

use std::ffi::c_void;
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Security::Cryptography::{CERT_NAME_ATTR_TYPE, CertGetNameStringW, szOID_ORGANIZATION_NAME};
use windows::Win32::Security::WinTrust::*;
use windows::core::PCWSTR;

/// A file whose signature was checked; while this lives nobody can change or replace the file.
pub struct Verified {
    _lock: File,
}

/// Company names compared without case, spaces and punctuation ("Advanced Micro Devices, Inc.").
fn same_company(signer: &str, expected: &str) -> bool {
    let n = |s: &str| {
        let s: String = s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
        ["incorporated", "corporation", "inc", "corp"].iter().find_map(|x| s.strip_suffix(x).map(str::to_string)).unwrap_or(s)
    };
    !expected.is_empty() && n(signer) == n(expected)
}

/// WinVerifyTrust on the open file: the status, and the signer's organization.
fn check(file: &File, path: &Path, revocation: bool) -> (u32, String) {
    let wide = crate::util::h(&path.display().to_string());
    let mut info = WINTRUST_FILE_INFO { cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32, pcwszFilePath: PCWSTR(wide.as_ptr()), hFile: HANDLE(file.as_raw_handle()), ..Default::default() };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: if revocation { WTD_REVOKE_WHOLECHAIN } else { WTD_REVOKE_NONE },
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    unsafe {
        let status = WinVerifyTrust(HWND::default(), &mut action, &mut data as *mut _ as *mut c_void) as u32;
        let mut org = String::new();
        let prov = WTHelperProvDataFromStateData(data.hWVTStateData);
        if !prov.is_null() {
            let signer = WTHelperGetProvSignerFromChain(prov, 0, false, 0);
            let cert = if signer.is_null() { std::ptr::null_mut() } else { WTHelperGetProvCertFromChain(signer, 0) };
            if !cert.is_null() && !(*cert).pCert.is_null() {
                let mut buf = [0u16; 512];
                CertGetNameStringW((*cert).pCert, CERT_NAME_ATTR_TYPE, 0, Some(szOID_ORGANIZATION_NAME.0 as *const c_void), Some(&mut buf));
                org = crate::util::from_wide(&buf);
            }
        }
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(HWND::default(), &mut action, &mut data as *mut _ as *mut c_void);
        (status, org)
    }
}

/// Ok only if the file is intact, its signature is trusted and the signer is `who`.
pub fn verify(path: &Path, who: &str) -> Result<Verified> {
    // readers only from here on: what we check is what runs
    let file = std::fs::OpenOptions::new().read(true).share_mode(1 /* FILE_SHARE_READ */).open(path).with_context(|| format!("open {} to check its signature", path.display()))?;
    let (mut status, mut org) = check(&file, path, true);
    // revocation servers unreachable: the signature itself still has to be good
    if matches!(status, 0x8009_2012 | 0x8009_2013 | 0x800B_010E) {
        warn!("signature: couldn't check revocation for {} (0x{status:08X})", path.display());
        (status, org) = check(&file, path, false);
    }
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if status != 0 {
        let why = match status {
            0x800B_0100 => "it isn't signed".to_string(),
            0x8009_6010 => "it was changed or damaged after signing (incomplete download?)".to_string(),
            0x800B_0101 => "the signature has expired".to_string(),
            0x800B_010C => "the certificate was revoked".to_string(),
            0x800B_0109 => "the certificate isn't trusted by this PC".to_string(),
            s => windows::core::Error::from_hresult(windows::core::HRESULT(s as i32)).message().trim().to_string() + &format!(" (0x{s:08X})"),
        };
        bail!("{name} failed the signature check: {why} — not running it");
    }
    if !same_company(&org, who) {
        bail!("{name} is signed by '{org}', not {who} — not running it");
    }
    info!("signature: {name} is signed by {org}");
    Ok(Verified { _lock: file })
}

#[cfg(test)]
mod tests {
    use super::same_company;

    /// Real files: NCMD_SIG="ok|C:\x.exe|NVIDIA Corporation;bad|C:\y.exe|Intel Corporation"
    #[test]
    #[ignore]
    fn live_signatures() {
        for c in std::env::var("NCMD_SIG").unwrap().split(';').filter(|c| !c.is_empty()) {
            let f: Vec<&str> = c.split('|').collect();
            let r = super::verify(std::path::Path::new(f[1]), f[2]);
            println!("{} {} -> {}", f[0], f[1], r.as_ref().map(|_| "accepted".to_string()).unwrap_or_else(|e| format!("{e:#}")));
            assert_eq!(r.is_ok(), f[0] == "ok", "{c}");
        }
    }

    #[test]
    fn companies() {
        assert!(same_company("Advanced Micro Devices Inc.", "Advanced Micro Devices, Inc."));
        assert!(same_company("Advanced Micro Devices INC.", "Advanced Micro Devices"));
        assert!(same_company("NVIDIA Corporation", "NVIDIA Corporation") && same_company("Intel Corporation", "Intel Corporation"));
        assert!(!same_company("Fake NVIDIA Corporation Drivers", "NVIDIA Corporation") && !same_company("", "NVIDIA Corporation"));
    }
}
