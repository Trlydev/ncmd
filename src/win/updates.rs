//! Update sources on Windows: Windows Update (its official COM API; `drivers` asks it for driver
//! and firmware updates only), winget and Scoop apps, and ncmd itself.

use std::cell::RefCell;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::UpdateAgent::*;
use windows::core::BSTR;

use crate::common::updates::{Item, Scope};

thread_local! {
    /// What the search found, by update id (COM objects stay on this thread).
    static FOUND: RefCell<Vec<(String, IUpdate)>> = const { RefCell::new(Vec::new()) };
}

fn session() -> Result<IUpdateSession> {
    let s: IUpdateSession = unsafe { CoCreateInstance(&UpdateSession, None, CLSCTX_ALL) }.context("Windows Update service")?;
    unsafe {
        let _ = s.SetClientApplicationID(&BSTR::from("ncmd"));
    }
    Ok(s)
}

fn windows_update(scope: Scope) -> Result<Vec<Item>> {
    let criteria = match scope {
        Scope::Drivers => "IsInstalled=0 and IsHidden=0 and Type='Driver'",
        Scope::All => "IsInstalled=0 and IsHidden=0",
    };
    let mut out = Vec::new();
    unsafe {
        let searcher = session()?.CreateUpdateSearcher()?;
        let res = searcher.Search(&BSTR::from(criteria)).context("search Windows Update (offline?)")?;
        let ups = res.Updates()?;
        for i in 0..ups.Count()? {
            let u = ups.get_Item(i)?;
            let id = u.Identity()?.UpdateID()?.to_string();
            let title = u.Title()?.to_string();
            let kind = if u.Type()? == utDriver {
                let class = u.cast::<IUpdate2>().ok().and_then(|_| u.cast::<IWindowsDriverUpdate>().ok()).and_then(|d| d.DriverClass().ok()).map(|b| b.to_string()).unwrap_or_default();
                if class.eq_ignore_ascii_case("firmware") { "firmware" } else { "driver" }
            } else {
                "windows"
            };
            out.push(Item { kind: kind.into(), name: title, from: String::new(), to: String::new(), source: "windows-update".into(), id: id.clone() });
            FOUND.with(|f| f.borrow_mut().push((id, u)));
        }
    }
    Ok(out)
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

fn winget() -> Vec<Item> {
    let Ok(o) = Command::new("winget").args(["upgrade", "--accept-source-agreements", "--disable-interactivity"]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return vec![] };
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
    // the makers' newest GPU / chipset drivers first, then Windows Update
    let mut items = super::vendor::gather(&mut notes);
    items.extend(windows_update(scope)?);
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
        let res = s.CreateUpdateSearcher()?.Search(&BSTR::from("IsInstalled=0 and IsHidden=0")).context("search Windows Update")?;
        let ups = res.Updates()?;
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
    for i in items.iter().filter(|i| super::vendor::installer_spec(&i.source).is_some()) {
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
        let st = Command::new("winget").args(["upgrade", "--id", id, "--exact", "--silent", "--accept-package-agreements", "--accept-source-agreements", "--disable-interactivity"]).status();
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
    use super::parse_winget;

    #[test]
    fn winget_table() {
        let t = "Name                Id                  Version  Available Source\r\n----------------------------------------------------------\r\nMozilla Firefox     Mozilla.Firefox     130.0    131.0     winget\r\n7-Zip               7zip.7zip           23.01    24.08     winget\r\n2 upgrades available.\r\n";
        let v = parse_winget(t);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], ("Mozilla Firefox".into(), "Mozilla.Firefox".into(), "130.0".into(), "131.0".into()));
        assert_eq!(v[1].1, "7zip.7zip");
    }
}
