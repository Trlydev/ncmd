//! `ncmd reg …` (registry) and `ncmd ini …` (INI files).

use anyhow::{Context, Result, bail};
use serde::Serialize;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, WIN32_ERROR};
use windows::Win32::System::Registry::*;
use windows::core::{PCWSTR, PWSTR};

use crate::util::{from_wide, h};

// ------------------------------------------------------------------ keys

/// "HKCU\Software\X", "HKEY_CURRENT_USER/Software/X", "HKCU:\Software\X", "Computer\HKCU\…"
pub fn parse_key(path: &str) -> Result<(HKEY, String, &'static str)> {
    let p = path.trim().replace('/', "\\");
    let p = p.strip_prefix("Computer\\").or_else(|| p.strip_prefix("computer\\")).unwrap_or(&p).to_string();
    let (root, rest) = p.split_once('\\').unwrap_or((&p, ""));
    let (hk, name) = match root.trim_end_matches(':').to_uppercase().as_str() {
        "HKLM" | "HKEY_LOCAL_MACHINE" => (HKEY_LOCAL_MACHINE, "HKEY_LOCAL_MACHINE"),
        "HKCU" | "HKEY_CURRENT_USER" => (HKEY_CURRENT_USER, "HKEY_CURRENT_USER"),
        "HKCR" | "HKEY_CLASSES_ROOT" => (HKEY_CLASSES_ROOT, "HKEY_CLASSES_ROOT"),
        "HKU" | "HKEY_USERS" => (HKEY_USERS, "HKEY_USERS"),
        "HKCC" | "HKEY_CURRENT_CONFIG" => (HKEY_CURRENT_CONFIG, "HKEY_CURRENT_CONFIG"),
        _ => bail!("'{path}' doesn't start with a registry root (HKCU, HKLM, HKCR, HKU, HKCC)"),
    };
    Ok((hk, rest.trim_matches('\\').to_string(), name))
}

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn err(r: WIN32_ERROR, what: &str) -> anyhow::Error {
    if r == windows::Win32::Foundation::ERROR_ACCESS_DENIED {
        anyhow::anyhow!("{what}: access denied (HKLM and other users' keys need an elevated terminal)")
    } else if r == ERROR_FILE_NOT_FOUND {
        anyhow::anyhow!("{what}: not found")
    } else {
        anyhow::anyhow!("{what}: {}", windows::core::Error::from(r.to_hresult()).message())
    }
}

fn open(path: &str, write: bool, create: bool) -> Result<Key> {
    let (root, sub, _) = parse_key(path)?;
    let mut k = HKEY::default();
    let access = if write { KEY_READ | KEY_WRITE } else { KEY_READ };
    let r = unsafe {
        if create {
            RegCreateKeyExW(root, &h(&sub), None, None, REG_OPTION_NON_VOLATILE, access, None, &mut k, None)
        } else {
            RegOpenKeyExW(root, &h(&sub), None, access, &mut k)
        }
    };
    if r.is_err() {
        return Err(err(r, &format!("key {path}")));
    }
    Ok(Key(k))
}

// ------------------------------------------------------------------ values

#[derive(Serialize, Clone)]
pub struct RegValue {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub data: serde_json::Value,
}

impl RegValue {
    /// Plain-text form for the terminal.
    pub fn text(&self) -> String {
        match &self.data {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Array(a) => a.iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join("\n"),
            v => v.to_string(),
        }
    }
}

fn type_name(t: REG_VALUE_TYPE) -> &'static str {
    match t {
        REG_SZ => "sz",
        REG_EXPAND_SZ => "expand",
        REG_DWORD => "dword",
        REG_QWORD => "qword",
        REG_MULTI_SZ => "multi",
        REG_BINARY => "binary",
        REG_NONE => "none",
        _ => "other",
    }
}

fn decode(name: String, t: REG_VALUE_TYPE, b: &[u8]) -> RegValue {
    let wide = || -> Vec<u16> { b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect() };
    let data = match t {
        REG_SZ | REG_EXPAND_SZ => serde_json::json!(from_wide(&wide())),
        REG_DWORD if b.len() >= 4 => serde_json::json!(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        REG_QWORD if b.len() >= 8 => serde_json::json!(u64::from_le_bytes(b[..8].try_into().unwrap())),
        REG_MULTI_SZ => {
            let w = wide();
            let v: Vec<String> = w.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect();
            serde_json::json!(v)
        }
        _ => serde_json::json!(b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")),
    };
    RegValue { name, kind: type_name(t), data }
}

/// `@` or "" = the key's default value.
fn value_name(v: &str) -> &str {
    if v == "@" { "" } else { v }
}

pub fn get(path: &str, value: &str) -> Result<RegValue> {
    let k = open(path, false, false)?;
    let n = h(value_name(value));
    let mut t = REG_VALUE_TYPE::default();
    let mut size = 0u32;
    unsafe {
        let r = RegQueryValueExW(k.0, &n, None, Some(&mut t), None, Some(&mut size));
        if r.is_err() {
            return Err(err(r, &format!("value '{value}' in {path}")));
        }
        let mut buf = vec![0u8; size as usize];
        let r = RegQueryValueExW(k.0, &n, None, Some(&mut t), Some(buf.as_mut_ptr()), Some(&mut size));
        if r.is_err() {
            return Err(err(r, &format!("value '{value}' in {path}")));
        }
        buf.truncate(size as usize);
        Ok(decode(value.to_string(), t, &buf))
    }
}

#[derive(Serialize)]
pub struct Listing {
    pub key: String,
    pub subkeys: Vec<String>,
    pub values: Vec<RegValue>,
}

pub fn list(path: &str) -> Result<Listing> {
    let k = open(path, false, false)?;
    let (_, sub, root) = parse_key(path)?;
    let mut subkeys = Vec::new();
    let mut values = Vec::new();
    unsafe {
        for i in 0.. {
            let mut name = vec![0u16; 256];
            let mut len = name.len() as u32;
            let r = RegEnumKeyExW(k.0, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None);
            if r == ERROR_NO_MORE_ITEMS || r.is_err() {
                break;
            }
            subkeys.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        for i in 0.. {
            let mut name = vec![0u16; 16384];
            let mut nlen = name.len() as u32;
            let mut t = 0u32;
            let mut size = 0u32;
            let r = RegEnumValueW(k.0, i, Some(PWSTR(name.as_mut_ptr())), &mut nlen, None, Some(&mut t), None, Some(&mut size));
            if r == ERROR_NO_MORE_ITEMS || r.is_err() {
                break;
            }
            let mut buf = vec![0u8; size as usize];
            let mut nlen = name.len() as u32;
            let r = RegEnumValueW(k.0, i, Some(PWSTR(name.as_mut_ptr())), &mut nlen, None, Some(&mut t), Some(buf.as_mut_ptr()), Some(&mut size));
            if r.is_err() {
                continue;
            }
            buf.truncate(size as usize);
            let n = String::from_utf16_lossy(&name[..nlen as usize]);
            values.push(decode(if n.is_empty() { "@".into() } else { n }, REG_VALUE_TYPE(t), &buf));
        }
    }
    subkeys.sort_by_key(|s| s.to_lowercase());
    Ok(Listing { key: if sub.is_empty() { root.to_string() } else { format!("{root}\\{sub}") }, subkeys, values })
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum RegType {
    #[value(alias = "string", alias = "reg_sz")]
    Sz,
    #[value(alias = "reg_expand_sz", alias = "expand_sz")]
    Expand,
    #[value(alias = "reg_dword", alias = "int", alias = "number")]
    Dword,
    #[value(alias = "reg_qword")]
    Qword,
    #[value(alias = "reg_multi_sz", alias = "multi_sz", alias = "list")]
    Multi,
    #[value(alias = "reg_binary", alias = "bin", alias = "hex")]
    Binary,
}

fn parse_int(s: &str) -> Result<u64> {
    let t = s.trim();
    Ok(match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16)?,
        None => t.parse().with_context(|| format!("'{s}' is not a number"))?,
    })
}

pub fn set(path: &str, value: &str, data: &[String], t: RegType) -> Result<()> {
    let k = open(path, true, true)?;
    let wide = |s: &str| -> Vec<u8> { s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect() };
    let (ty, bytes): (REG_VALUE_TYPE, Vec<u8>) = match t {
        RegType::Sz => (REG_SZ, wide(&data.join(" "))),
        RegType::Expand => (REG_EXPAND_SZ, wide(&data.join(" "))),
        RegType::Dword => {
            let n = parse_int(data.first().context("give a number")?)?;
            (REG_DWORD, u32::try_from(n).context("too big for a dword; use --type qword")?.to_le_bytes().to_vec())
        }
        RegType::Qword => (REG_QWORD, parse_int(data.first().context("give a number")?)?.to_le_bytes().to_vec()),
        RegType::Multi => {
            let mut b: Vec<u8> = data.iter().flat_map(|s| wide(s)).collect();
            b.extend([0, 0]);
            (REG_MULTI_SZ, b)
        }
        RegType::Binary => {
            let hex: String = data.join("").chars().filter(|c| c.is_ascii_hexdigit()).collect();
            if hex.len() % 2 != 0 {
                bail!("binary data needs an even number of hex digits");
            }
            (REG_BINARY, (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect())
        }
    };
    let r = unsafe { RegSetValueExW(k.0, &h(value_name(value)), None, ty, Some(&bytes)) };
    if r.is_err() {
        return Err(err(r, &format!("set '{value}' in {path}")));
    }
    Ok(())
}

pub fn delete_value(path: &str, value: &str) -> Result<()> {
    let k = open(path, true, false)?;
    let r = unsafe { RegDeleteValueW(k.0, &h(value_name(value))) };
    if r.is_err() {
        return Err(err(r, &format!("value '{value}' in {path}")));
    }
    Ok(())
}

pub fn delete_key(path: &str) -> Result<()> {
    let (root, sub, _) = parse_key(path)?;
    if sub.is_empty() {
        bail!("refusing to delete a whole registry root");
    }
    let r = unsafe { RegDeleteTreeW(root, &h(&sub)) };
    if r.is_err() {
        return Err(err(r, &format!("key {path}")));
    }
    // RegDeleteTree empties the key; remove the key itself too
    let (parent, leaf) = sub.rsplit_once('\\').unwrap_or(("", &sub));
    let mut pk = HKEY::default();
    unsafe {
        if RegOpenKeyExW(root, &h(parent), None, KEY_WRITE, &mut pk).is_ok() {
            let _ = RegDeleteKeyW(pk, &h(leaf));
            let _ = RegCloseKey(pk);
        }
    }
    Ok(())
}

pub fn exists(path: &str, value: Option<&str>) -> bool {
    match value {
        None => open(path, false, false).is_ok(),
        Some(v) => get(path, v).is_ok(),
    }
}

/// Open regedit at `path` (it starts at the key stored in LastKey).
pub fn open_in_regedit(path: &str) -> Result<()> {
    let (_, sub, root) = parse_key(path)?;
    let full = if sub.is_empty() { format!("Computer\\{root}") } else { format!("Computer\\{root}\\{sub}") };
    set(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Applets\Regedit", "LastKey", &[full], RegType::Sz)?;
    // -m: new window even if regedit is already open (an open one ignores LastKey)
    crate::process::exec(&crate::process::ExecOpts {
        program: "regedit.exe",
        args: &["-m".to_string()],
        cwd: None,
        show: crate::process::Show::Normal,
        elevate: false,
        wait: false,
    })?;
    Ok(())
}

// ------------------------------------------------------------------ INI

fn abs(file: &str) -> Result<String> {
    // the profile APIs look in C:\Windows for bare names; always pass a full path
    Ok(std::path::absolute(file)?.display().to_string())
}

pub fn ini_get(file: &str, section: &str, key: &str) -> Result<Option<String>> {
    use windows::Win32::System::WindowsProgramming::GetPrivateProfileStringW;
    let f = abs(file)?;
    if !std::path::Path::new(&f).is_file() {
        bail!("{f}: no such file");
    }
    let mut buf = vec![0u16; 32768];
    let marker = "\u{1}ncmd-missing\u{1}";
    let n = unsafe { GetPrivateProfileStringW(&h(section), &h(key), &h(marker), Some(&mut buf), &h(&f)) };
    let s = String::from_utf16_lossy(&buf[..n as usize]);
    Ok(if s == marker { None } else { Some(s) })
}

/// value None = delete the key; key None = delete the whole section.
pub fn ini_write(file: &str, section: &str, key: Option<&str>, value: Option<&str>) -> Result<()> {
    use windows::Win32::System::WindowsProgramming::WritePrivateProfileStringW;
    let f = abs(file)?;
    let key_w = key.map(h);
    let val_w = value.map(h);
    unsafe {
        WritePrivateProfileStringW(
            &h(section),
            key_w.as_ref().map_or(PCWSTR::null(), |k| PCWSTR(k.as_ptr())),
            val_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            &h(&f),
        )
        .with_context(|| format!("write {f}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_parsing() {
        let (r, s, n) = parse_key(r"HKCU\Software\ncmd").unwrap();
        assert!(r == HKEY_CURRENT_USER && s == r"Software\ncmd" && n == "HKEY_CURRENT_USER");
        let (r, s, _) = parse_key("HKEY_LOCAL_MACHINE/SOFTWARE/X/").unwrap();
        assert!(r == HKEY_LOCAL_MACHINE && s == r"SOFTWARE\X");
        let (r, s, _) = parse_key(r"HKLM:\SOFTWARE").unwrap();
        assert!(r == HKEY_LOCAL_MACHINE && s == "SOFTWARE");
        let (r, s, _) = parse_key(r"Computer\HKEY_USERS\.DEFAULT").unwrap();
        assert!(r == HKEY_USERS && s == ".DEFAULT");
        assert!(parse_key(r"Software\X").is_err());
    }

    #[test]
    fn ints() {
        assert_eq!(parse_int("0x10").unwrap(), 16);
        assert_eq!(parse_int("42").unwrap(), 42);
        assert!(parse_int("x").is_err());
    }
}
