//! Update sources on Windows: Windows Update (its official COM API; `drivers` asks it for driver
//! and firmware updates only), winget and Scoop apps, and ncmd itself.

use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::UpdateAgent::*;
use windows::core::BSTR;

use crate::common::updates::{Item, Scope};

fn session() -> Result<IUpdateSession> {
    let s: IUpdateSession = unsafe { CoCreateInstance(&UpdateSession, None, CLSCTX_ALL) }.context("Windows Update service")?;
    unsafe {
        let _ = s.SetClientApplicationID(&BSTR::from("ncmd"));
    }
    Ok(s)
}

/// Search Windows Update. Drivers Windows calls "optional" are only listed when asked for by
/// deployment action; if this Windows doesn't know that criterion, the plain search still works.
fn search(s: &IUpdateSession, criteria: &str, optional: bool) -> Result<IUpdateCollection> {
    let run = |c: &str| -> windows::core::Result<IUpdateCollection> {
        unsafe {
            let r = s.CreateUpdateSearcher()?.Search(&BSTR::from(c))?;
            let code = r.ResultCode()?;
            debug!("updates: '{c}' -> result {}, {} found", code.0, r.Updates()?.Count()?);
            if code != orcSucceeded && code != orcSucceededWithErrors {
                // the call can succeed while the search itself failed
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(0x8024_402C_u32 as i32)));
            }
            r.Updates()
        }
    };
    if optional && let Ok(u) = run(&format!("{criteria} and DeploymentAction=*")) {
        return Ok(u);
    }
    run(criteria).map_err(|e| match e.code().0 as u32 {
        0x8007_0422 => anyhow::anyhow!("the Windows Update service is turned off on this PC, so its updates aren't listed"),
        // name / connection / timeout errors of WinHTTP and the update agent
        0x8024_402C | 0x8024_4022 | 0x8024_0438 | 0x8007_2EE0..=0x8007_2EFF | 0x8007_2F00..=0x8007_2F8F => anyhow::anyhow!("Windows Update can't be reached, so its updates aren't listed (no internet, or a firewall?)"),
        c => anyhow::anyhow!("Windows Update search failed, so its updates aren't listed: {} (0x{c:08X})", e.message().trim()),
    })
}

/// `gpu_checked`: graphics makers already asked directly; Windows Update's copy of their display
/// driver is older and installing it would undo the newer one.
fn windows_update(scope: Scope, gpu_checked: &[&str]) -> Result<Vec<Item>> {
    let s = session()?;
    let mut lists = vec![search(&s, "IsInstalled=0 and IsHidden=0 and Type='Driver'", true)?];
    if scope == Scope::All {
        lists.push(search(&s, "IsInstalled=0 and IsHidden=0 and Type='Software'", false)?);
    }
    let mut out: Vec<Item> = Vec::new();
    unsafe {
        for ups in lists {
            for i in 0..ups.Count()? {
                let u = ups.get_Item(i)?;
                let id = u.Identity()?.UpdateID()?.to_string();
                let title = u.Title()?.to_string();
                let drv = if u.Type()? == utDriver { u.cast::<IWindowsDriverUpdate>().ok() } else { None };
                let text = |r: windows::core::Result<BSTR>| r.map(|b| b.to_string()).unwrap_or_default();
                let class = drv.as_ref().map(|d| text(d.DriverClass())).unwrap_or_default();
                let provider = drv.as_ref().map(|d| text(d.DriverProvider())).unwrap_or_default();
                if replaced_by_maker(&class, &provider, &title, gpu_checked) {
                    debug!("updates: skipping '{title}' (checked with the maker)");
                    continue;
                }
                let kind = match (u.Type()? == utDriver, class.eq_ignore_ascii_case("firmware")) {
                    (true, true) => "firmware",
                    (true, false) => "driver",
                    _ => "windows",
                };
                if !out.iter().any(|o| o.id == id) {
                    out.push(Item { kind: kind.into(), name: title, from: String::new(), to: String::new(), source: "windows-update".into(), id });
                }
            }
        }
    }
    Ok(out)
}

fn replaced_by_maker(class: &str, provider: &str, title: &str, gpu_checked: &[&str]) -> bool {
    let text = format!("{provider} {title}").to_lowercase();
    let display = class.to_lowercase().contains("display") || class.to_lowercase().contains("video") || title.to_lowercase().contains("display");
    display && gpu_checked.iter().any(|v| if *v == "amd" { text.contains("advanced micro devices") || text.contains("amd ") } else { text.contains(v) })
}

use windows::core::Interface;

/// winget's `upgrade` table -> (name, id, version, available)
pub fn parse_winget(text: &str) -> Vec<(String, String, String, String)> {
    let lines: Vec<&str> = text.lines().map(|l| l.rsplit('\r').next().unwrap_or(l)).collect();
    let Some(h) = lines.iter().position(|l| l.contains("Id") && l.contains("Version") && l.contains("Available")) else { return vec![] };
    let head = lines[h];
    let col = |name: &str| head.find(name);
    let (Some(ci), Some(cv), Some(ca)) = (col("Id"), col("Version"), col("Available")) else { return vec![] };
    let cs = col("Source").unwrap_or(usize::MAX);
    let cut = |l: &str, a: usize, b: usize| -> String {
        let chars: Vec<char> = l.chars().collect();
        chars.get(a.min(chars.len())..b.min(chars.len())).map(|s| s.iter().collect::<String>()).unwrap_or_default().trim().to_string()
    };
    let mut v = Vec::new();
    for l in &lines[h + 1..] {
        if l.trim().is_empty() || l.starts_with('-') {
            continue;
        }
        if l.chars().count() < ca || !l.chars().nth(ci.saturating_sub(1)).is_some_and(|c| c == ' ') {
            break; // the footer ("3 upgrades available.")
        }
        let id = cut(l, ci, cv);
        if id.is_empty() || id.contains(' ') {
            continue;
        }
        v.push((cut(l, 0, ci), id, cut(l, cv, ca), cut(l, ca, cs)));
    }
    v
}

/// winget.exe; its folder isn't on PATH in SSH sessions.
fn winget_exe() -> std::path::PathBuf {
    std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join(r"Microsoft\WindowsApps\winget.exe")).filter(|p| p.symlink_metadata().is_ok()).unwrap_or_else(|| "winget".into())
}

fn winget() -> Vec<Item> {
    let Ok(o) = Command::new(winget_exe()).args(["upgrade", "--accept-source-agreements", "--disable-interactivity"]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return vec![] };
    parse_winget(&String::from_utf8_lossy(&o.stdout))
        .into_iter()
        .map(|(name, id, from, to)| Item { kind: "app".into(), name, from, to, source: "winget".into(), id })
        .collect()
}

fn scoop_cmd() -> Option<std::path::PathBuf> {
    let p = std::path::PathBuf::from(std::env::var_os("USERPROFILE")?).join("scoop").join("shims").join("scoop.cmd");
    p.is_file().then_some(p)
}

fn scoop() -> Vec<Item> {
    let Some(s) = scoop_cmd() else { return vec![] };
    let Ok(o) = Command::new("cmd.exe").args(["/d", "/c"]).arg(&s).arg("status").stdin(Stdio::null()).stderr(Stdio::null()).output() else { return vec![] };
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let mut v = Vec::new();
    let mut after_rule = false;
    for l in text.lines() {
        if l.starts_with("----") {
            after_rule = true;
            continue;
        }
        let f: Vec<&str> = l.split_whitespace().collect();
        // Name  Installed  Latest  Missing  Info
        if after_rule && f.len() >= 3 && f[0] != "ncmd" {
            v.push(Item { kind: "app".into(), name: f[0].into(), from: f[1].into(), to: f[2].into(), source: "scoop".into(), id: f[0].into() });
        }
    }
    v
}

fn ncmd_self() -> Option<Item> {
    let current = env!("CARGO_PKG_VERSION");
    let r = ncmd_client::latest(ncmd_client::release_asset()).ok()?;
    ncmd_client::newer(&r.version, current).then(|| Item { kind: "ncmd".into(), name: "ncmd".into(), from: current.into(), to: r.version, source: "ncmd".into(), id: "ncmd".into() })
}

pub fn gather(scope: Scope) -> Result<(Vec<Item>, Vec<String>)> {
    let mut notes = Vec::new();
    // the makers' newest drivers first, then Windows Update for everything else; one source being
    // down doesn't hide the others
    let found = super::vendor::gather(&mut notes);
    let mut items = found.items;
    match windows_update(scope, &found.gpu_checked) {
        Ok(v) => items.extend(v),
        Err(e) => notes.push(format!("{e:#}")),
    }
    if scope == Scope::All {
        items.extend(winget());
        items.extend(scoop());
        items.extend(ncmd_self());
    }
    Ok((items, notes))
}

/// Install these update ids here: search again (COM objects don't cross processes), download,
/// install. Windows only allows this from a local admin session or SYSTEM (the ncmd service).
pub fn install_ids_here(ids: &[String]) -> Result<String> {
    unsafe {
        let s = session()?;
        let ups = search(&s, "IsInstalled=0 and IsHidden=0", true)?;
        let coll: IUpdateCollection = CoCreateInstance(&UpdateCollection, None, CLSCTX_ALL)?;
        let mut need_dl = false;
        for i in 0..ups.Count()? {
            let u = ups.get_Item(i)?;
            if ids.contains(&u.Identity()?.UpdateID()?.to_string()) {
                if !u.EulaAccepted()?.as_bool() {
                    u.AcceptEula()?;
                }
                need_dl |= !u.IsDownloaded()?.as_bool();
                coll.Add(&u)?;
            }
        }
        let n = coll.Count()?;
        if n == 0 {
            bail!("those updates aren't offered anymore (already installed?)");
        }
        if need_dl {
            info!("updates: downloading {n}");
            let d = s.CreateUpdateDownloader()?;
            d.SetUpdates(&coll)?;
            d.Download().context("download")?;
        }
        info!("updates: installing {n}");
        let inst = s.CreateUpdateInstaller()?;
        inst.SetUpdates(&coll)?;
        let r = inst.Install().context("install")?;
        let code = r.ResultCode()?;
        let reboot = r.RebootRequired()?.as_bool();
        if code != orcSucceeded && code != orcSucceededWithErrors {
            bail!("Windows Update reported result {}", code.0);
        }
        Ok(format!("{n} Windows update(s){}{}", if code == orcSucceededWithErrors { " (some with errors)" } else { "" }, if reboot { " — restart the PC to finish" } else { "" }))
    }
}

fn windows_update_install(ids: &[&str]) -> Result<String> {
    let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
    println!("downloading and installing {} Windows update(s) — this can take a while…", ids.len());
    // a local elevated terminal may install itself; SSH / remote sessions and normal users can't
    if crate::util::is_elevated() {
        match install_ids_here(&ids) {
            Err(e) if format!("{e:#}").contains("0x80070005") => {}
            r => return r,
        }
    }
    crate::agent::service::install_updates(ids).map_err(|e| {
        anyhow::anyhow!("{e:#}\n(Windows only installs updates from a local admin terminal or through the ncmd service: `ncmd agent service on`)")
    })
}

pub fn install(items: &[Item]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let of = |src: &str| items.iter().filter(|i| i.source == src).map(|i| i.id.as_str()).collect::<Vec<_>>();
    for i in items.iter().filter(|i| super::vendor::handles(&i.source)) {
        match super::vendor::install(i) {
            Ok(m) => out.push(format!("✓ {}: {m}", i.name)),
            Err(e) => out.push(format!("✗ {}: {e:#}", i.name)),
        }
    }
    let wu = of("windows-update");
    if !wu.is_empty() {
        match windows_update_install(&wu) {
            Ok(m) => out.push(format!("✓ {m}")),
            Err(e) => out.push(format!("✗ Windows Update: {e:#}")),
        }
    }
    for id in of("winget") {
        let st = Command::new(winget_exe()).args(["upgrade", "--id", id, "--exact", "--silent", "--accept-package-agreements", "--accept-source-agreements", "--disable-interactivity"]).status();
        out.push(if st.is_ok_and(|s| s.success()) { format!("✓ {id}") } else { format!("✗ {id}: winget failed") });
    }
    if let Some(s) = scoop_cmd() {
        for id in of("scoop") {
            let st = Command::new("cmd.exe").args(["/d", "/c"]).arg(&s).args(["update", id]).status();
            out.push(if st.is_ok_and(|s| s.success()) { format!("✓ {id} (scoop)") } else { format!("✗ {id}: scoop failed") });
        }
    }
    if !of("ncmd").is_empty() {
        match super::update::run(false, false) {
            Ok(_) => out.push("✓ ncmd".into()),
            Err(e) => out.push(format!("✗ ncmd: {e:#}")),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{parse_winget, replaced_by_maker};

    #[test]
    fn maker_wins_over_windows_update() {
        let t = "NVIDIA - Display - 32.0.15.6094";
        assert!(replaced_by_maker("Video", "NVIDIA", t, &["nvidia"]));
        assert!(!replaced_by_maker("Video", "NVIDIA", t, &["amd"]) && !replaced_by_maker("Video", "NVIDIA", t, &[]));
        assert!(!replaced_by_maker("Media", "NVIDIA", "NVIDIA - Media - 1.4.6.6", &["nvidia"]));
        assert!(replaced_by_maker("Display", "Advanced Micro Devices, Inc.", "Advanced Micro Devices, Inc. - Display - 32.0.1", &["amd"]));
    }

    #[test]
    fn winget_table() {
        let t = "Name                Id                  Version  Available Source\r\n----------------------------------------------------------\r\nMozilla Firefox     Mozilla.Firefox     130.0    131.0     winget\r\n7-Zip               7zip.7zip           23.01    24.08     winget\r\n2 upgrades available.\r\n";
        let v = parse_winget(t);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], ("Mozilla Firefox".into(), "Mozilla.Firefox".into(), "130.0".into(), "131.0".into()));
        assert_eq!(v[1].1, "7zip.7zip");
    }
}
