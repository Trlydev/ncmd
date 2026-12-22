//! Drivers straight from the GPU / chipset makers, for `ncmd update drivers` on Windows (Windows
//! Update's copies are often weeks old):
//! - NVIDIA GeForce: NVIDIA's driver lookup service (Game Ready), silent install `-s -noreboot`
//! - AMD Radeon: the newest Adrenalin from AMD's driver page / release notes, `-INSTALL`
//! - AMD chipset (AMD CPUs): AMD's version.txt, `/S`
//! Intel's site refuses scripted downloads and its packages don't install silently, so Intel
//! drivers come through Windows Update. Every installer must carry the maker's valid signature
//! before it runs (checked again by the ncmd service when it installs on the user's behalf).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::common::updates::Item;

const AMD_REFERER: &str = "https://www.amd.com/en/support/download/drivers.html";
const DISPLAY_CLASS: &str = r"HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";

#[derive(Debug, Clone)]
pub struct Gpu {
    pub name: String,
    pub version: String,
    pub vendor: &'static str,
}

fn reg_s(key: &str, v: &str) -> Option<String> {
    crate::reg::get(key, v).ok().and_then(|x| x.data.as_str().map(str::to_string))
}

/// Display adapters with their installed driver (from the device class in the registry).
pub fn gpus() -> Vec<Gpu> {
    let Ok(l) = crate::reg::list(DISPLAY_CLASS) else { return vec![] };
    l.subkeys
        .iter()
        .filter(|k| k.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|k| {
            let key = format!(r"{DISPLAY_CLASS}\{k}");
            let id = reg_s(&key, "MatchingDeviceId")?.to_lowercase();
            let vendor = if id.contains("ven_10de") {
                "nvidia"
            } else if id.contains("ven_1002") {
                "amd"
            } else if id.contains("ven_8086") {
                "intel"
            } else {
                return None;
            };
            Some(Gpu { name: reg_s(&key, "DriverDesc")?, version: reg_s(&key, "DriverVersion").unwrap_or_default(), vendor })
        })
        .collect()
}

/// An AMD chipset on the board (PCI vendor 1022), not just an AMD CPU (VMs emulate Intel chipsets).
fn amd_chipset_present() -> bool {
    crate::reg::list(r"HKLM\SYSTEM\CurrentControlSet\Enum\PCI").is_ok_and(|l| l.subkeys.iter().any(|k| k.to_uppercase().starts_with("VEN_1022")))
}

/// Installed programs' DisplayName -> DisplayVersion.
fn installed(name_contains: &str) -> Option<String> {
    for base in [r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall", r"HKLM\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"] {
        let Ok(l) = crate::reg::list(base) else { continue };
        for k in l.subkeys {
            let key = format!(r"{base}\{k}");
            if reg_s(&key, "DisplayName").is_some_and(|n| n.contains(name_contains)) {
                return reg_s(&key, "DisplayVersion");
            }
        }
    }
    None
}

/// "621.40" < "621.47"; compares dotted numbers.
pub fn older(a: &str, b: &str) -> bool {
    let p = |s: &str| s.split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    p(a) < p(b)
}

/// Windows' driver version 32.0.16.2140 -> NVIDIA's 621.40.
pub fn nvidia_version(win: &str) -> Option<String> {
    let parts: Vec<&str> = win.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let digits = format!("{}{:0>4}", parts[2].chars().last()?, parts[3]);
    (digits.len() == 5).then(|| format!("{}.{}", &digits[..3], &digits[3..]))
}

fn cache_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("ncmd").join("cache")
}

/// NVIDIA's product ids by GPU name (community-maintained list, cached for a week).
fn nvidia_products() -> Result<Value> {
    let p = cache_dir().join("nvidia-gpu-data.json");
    let fresh = std::fs::metadata(&p).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() < 7 * 86400));
    if !fresh {
        let t = ncmd_client::web_text("https://github.com/ZenitH-AT/nvidia-data/raw/main/gpu-data.json", None)?;
        let _ = std::fs::create_dir_all(cache_dir());
        let _ = std::fs::write(&p, &t);
    }
    Ok(serde_json::from_str(&std::fs::read_to_string(&p)?)?)
}

fn nvidia(g: &Gpu) -> Result<Option<Item>> {
    let name = g.name.trim_start_matches("NVIDIA ").trim();
    let data = nvidia_products()?;
    let table = if name.contains("Laptop") { "notebook" } else { "desktop" };
    let pfid = data[table][name].as_str().or_else(|| data["desktop"][name].as_str()).or_else(|| data["notebook"][name].as_str()).with_context(|| format!("NVIDIA's list doesn't know '{name}' yet"))?;
    let win11 = crate::reg::get(r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuild").ok().and_then(|v| v.data.as_str().and_then(|s| s.parse::<u32>().ok())).unwrap_or(0) >= 22000;
    let url = format!(
        "https://gfwsl.geforce.com/services_toolkit/services/com/nvidia/services/AjaxDriverService.php?func=DriverManualLookup&pfid={pfid}&osID={}&dch=1&upCRD=0&numberOfResults=1&languageCode=1033",
        if win11 { 135 } else { 57 }
    );
    let v: Value = serde_json::from_str(&ncmd_client::web_text(&url, None)?).context("NVIDIA's answer")?;
    let info = &v["IDS"][0]["downloadInfo"];
    let (Some(latest), Some(dl)) = (info["Version"].as_str(), info["DownloadURL"].as_str()) else { bail!("NVIDIA has no driver listed for {name}") };
    let have = nvidia_version(&g.version).unwrap_or_default();
    if !have.is_empty() && !older(&have, latest) {
        return Ok(None);
    }
    Ok(Some(Item { kind: "gpu".into(), name: format!("{} (Game Ready driver)", g.name), from: have, to: latest.into(), source: "nvidia".into(), id: dl.into() }))
}

/// The newest Adrenalin: version and the two driver-store versions (current GPUs, older Polaris /
/// Vega GPUs) from its release notes.
fn amd_latest() -> Result<(String, Vec<String>)> {
    let page = ncmd_client::web_text(AMD_REFERER, None)?;
    let v = page
        .split("adrenalin-edition-")
        .skip(1)
        .filter_map(|s| s.split(['-', '_']).next())
        .filter(|s| s.split('.').count() == 3 && s.split('.').all(|x| x.parse::<u32>().is_ok()))
        .max_by(|a, b| if older(a, b) { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater })
        .context("couldn't find the Adrenalin version on AMD's page")?
        .to_string();
    let notes = ncmd_client::web_text(&format!("https://www.amd.com/en/resources/support-articles/release-notes/RN-RAD-WIN-{}.html", v.replace('.', "-")), None).unwrap_or_default();
    let text: String = {
        let mut t = String::new();
        let mut tag = false;
        for c in notes.chars() {
            match c {
                '<' => tag = true,
                '>' => {
                    tag = false;
                    t.push(' ');
                }
                c if !tag => t.push(c),
                _ => {}
            }
        }
        t
    };
    let mut stores = Vec::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("Driver Store Version") {
        rest = &rest[i + 20..];
        let ver: String = rest.trim_start_matches(|c: char| !c.is_ascii_digit()).chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        if ver.starts_with("32.") && !stores.contains(&ver) {
            stores.push(ver);
        }
    }
    Ok((v, stores))
}

fn amd_gpu(gs: &[&Gpu]) -> Result<Option<Item>> {
    let (latest, stores) = amd_latest()?;
    let have = gs.iter().map(|g| g.version.clone()).max_by(|a, b| if older(a, b) { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater }).unwrap_or_default();
    // up to date if the installed driver is at least the newest of its branch
    let third = |v: &str| v.split('.').nth(2).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
    let current = stores.iter().any(|s| third(s) / 10000 == third(&have) / 10000 && !older(&have, s));
    if current || (stores.is_empty() && !have.is_empty()) {
        return Ok(None);
    }
    let url = format!("https://drivers.amd.com/drivers/whql-amd-software-adrenalin-edition-{latest}-win11-c.exe");
    let name = gs.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join(" + ");
    Ok(Some(Item { kind: "gpu".into(), name: format!("{name} (AMD Software {latest})"), from: have, to: stores.first().cloned().unwrap_or(latest), source: "amd".into(), id: url }))
}

fn amd_chipset() -> Result<Option<Item>> {
    let latest = ncmd_client::web_text("https://drivers.amd.com/drivers/installer/chipset/version.txt", Some(AMD_REFERER))?.trim().to_string();
    if latest.is_empty() || !latest.chars().next().unwrap().is_ascii_digit() {
        bail!("AMD's chipset version file looks wrong");
    }
    let have = installed("AMD Chipset Software").unwrap_or_default();
    if !have.is_empty() && !older(&have, &latest) {
        return Ok(None);
    }
    Ok(Some(Item {
        kind: "chipset".into(),
        name: "AMD chipset drivers".into(),
        from: if have.is_empty() { "(from Windows Update)".into() } else { have },
        to: latest,
        source: "amd-chipset".into(),
        id: "https://drivers.amd.com/drivers/installer/chipset/AMD_Chipset_Software.exe".into(),
    }))
}

/// The makers' newest drivers this PC can use. Problems become notes, not failures.
pub fn gather(notes: &mut Vec<String>) -> Vec<Item> {
    let mut v = Vec::new();
    let gs = gpus();
    let mut take = |what: &str, r: Result<Option<Item>>| match r {
        Ok(Some(i)) => v.push(i),
        Ok(None) => {}
        Err(e) => notes.push(format!("{what}: {e:#}")),
    };
    for g in gs.iter().filter(|g| g.vendor == "nvidia") {
        take(&g.name, nvidia(g));
    }
    let amd: Vec<&Gpu> = gs.iter().filter(|g| g.vendor == "amd").collect();
    if !amd.is_empty() {
        take("AMD graphics", amd_gpu(&amd));
    }
    if amd_chipset_present() {
        take("AMD chipset", amd_chipset());
    }
    if gs.iter().any(|g| g.vendor == "intel") {
        notes.push("Intel graphics drivers come through Windows Update (Intel doesn't allow scripted installs); newer ones: Intel Driver & Support Assistant".into());
    }
    v
}

// ------------------------------------------------------------------ install

/// Expected signer and silent-install arguments per source.
pub fn installer_spec(source: &str) -> Option<(&'static str, &'static [&'static str])> {
    match source {
        "nvidia" => Some(("NVIDIA Corporation", &["-s", "-noreboot"])),
        "amd" => Some(("Advanced Micro Devices", &["-INSTALL"])),
        "amd-chipset" => Some(("Advanced Micro Devices", &["/S"])),
        _ => None,
    }
}

/// Valid Authenticode signature whose signer contains `who`.
pub fn signed_by(file: &Path, who: &str) -> Result<()> {
    let path = file.display().to_string().replace('\'', "''");

    let ps = format!(
        r#"
        $ErrorActionPreference = 'Stop'
        try {{
            $s = Get-AuthenticodeSignature -LiteralPath '{path}'
            $subject = if ($null -ne $s.SignerCertificate) {{
                $s.SignerCertificate.Subject
            }} else {{
                ''
            }}
            [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
            [Console]::Out.WriteLine(('NCMD_SIG|{{0}}|{{1}}' -f $s.Status, $subject))
        }}
        catch {{
            [Console]::Error.WriteLine($_.Exception.Message)
            exit 2
        }}
        "#
    );

    let mut c = std::process::Command::new("powershell.exe");

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }

    let o = c
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", &ps])
        .output()
        .context("check the signature")?;

    let stdout = String::from_utf8_lossy(&o.stdout);

    if !o.status.success() {
        let stderr = String::from_utf8_lossy(&o.stderr);
        bail!(
            "Authenticode verification failed (exit {}): {}",
            o.status,
            stderr.trim()
        );
    }

    let result = stdout
        .lines()
        .find(|line| line.starts_with("NCMD_SIG|"))
        .context("PowerShell returned no signature verification result")?;

    let mut fields = result.splitn(3, '|');
    let _ = fields.next();
    let status = fields.next().unwrap_or("");
    let subject = fields.next().unwrap_or("");

    if status != "Valid" || !subject.contains(who) {
        bail!(
            "{} isn't validly signed by {who} ({status}: {subject}) — not running it",
            file.display()
        );
    }

    Ok(())
}


/// Run a verified installer; returns a summary.
pub fn run_installer(file: &Path, source: &str) -> Result<String> {
    let (who, args) = installer_spec(source).context("unknown driver source")?;
    signed_by(file, who)?;
    info!("vendor: running {} {:?}", file.display(), args);
    let mut child = std::process::Command::new(file).args(args).spawn().context("start the installer")?;
    // a silent installer that waits for input (on a screen nobody sees) must not hang forever
    let limit = std::time::Duration::from_secs(if source == "amd-chipset" { 15 * 60 } else { 45 * 60 });
    let t = std::time::Instant::now();
    let st = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if t.elapsed() > limit {
            let _ = child.kill();
            bail!("the installer didn't finish within {} minutes (it may be waiting for input) — stopped it", limit.as_secs() / 60);
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    };
    match (source, st.code()) {
        (_, Some(0)) => Ok("installed".into()),
        ("nvidia", Some(1)) => Ok("installed — restart the PC to finish".into()),
        (_, Some(3010)) => Ok("installed — restart the PC to finish".into()),
        (_, c) => bail!("the installer ended with code {}", c.unwrap_or(-1)),
    }
}

pub fn install(item: &Item) -> Result<String> {
    let dir = std::env::temp_dir().join("ncmd-drivers");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(item.id.rsplit('/').next().unwrap_or("driver.exe"));
    println!("downloading {} …", item.name);
    let referer = if item.source.starts_with("amd") { Some(AMD_REFERER) } else { None };
    ncmd_client::web_download(&item.id, referer, &file)?;
    let (who, _) = installer_spec(&item.source).context("unknown driver source")?;
    signed_by(&file, who)?;
    println!("installing {} (the screen may flicker) …", item.name);
    let r = if crate::util::is_elevated() {
        run_installer(&file, &item.source)
    } else {
        crate::agent::service::install_driver(&file, &item.source).map_err(|e| {
            if format!("{e:#}").contains("ncmd agent service on") {
                anyhow::anyhow!("driver installers need an elevated terminal, or the ncmd service: `ncmd agent service on`")
            } else {
                e
            }
        })
    };
    let _ = std::fs::remove_file(&file);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(nvidia_version("32.0.16.2140").as_deref(), Some("621.40"));
        assert_eq!(nvidia_version("32.0.15.6094").as_deref(), Some("560.94"));
        assert!(older("621.40", "621.47") && !older("621.47", "621.47") && older("8.9.1", "8.11.26.148"));
        assert!(older("32.0.11024.2", "32.0.21045.35002"));
    }
}
