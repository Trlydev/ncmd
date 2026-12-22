//! Drivers straight from the makers, for `ncmd update drivers` on Windows (Windows Update's copies
//! are often weeks old):
//! - NVIDIA: NVIDIA's driver lookup service (Game Ready), silent install
//! - AMD Radeon: the newest Adrenalin from AMD's driver page / release notes, silent install
//! - AMD chipset (boards with an AMD chipset): AMD's version.txt, silent install
//! - Intel graphics, NPU, Wi-Fi, Bluetooth, LAN: the feed Intel's own update assistant reads,
//!   installed with the silent switches Intel documents for each package (LAN is a driver folder:
//!   pnputil). A package of an unknown kind is downloaded and verified, and the user starts it.
//!
//! Every step has a fallback: a second product list for NVIDIA, other file names for AMD, the last
//! good copy of a list when its server is down, and Windows Update for any maker that can't be
//! asked. Installers only run with a valid signature from that maker (signature.rs), and the result
//! is what Windows reports afterwards, not what the installer claims.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::system::hardware::{self, Device};
use crate::common::updates::Item;

const AMD_REFERER: &str = "https://www.amd.com/en/support/download/drivers.html";
const DAY: u64 = 86400;

/// Compares dotted versions: "621.40" is older than "621.47".
pub fn older(a: &str, b: &str) -> bool {
    let p = |s: &str| {
        let mut v = s.split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
        v.resize(v.len().max(4), 0);
        v
    };
    p(a) < p(b)
}

fn newest<'a>(v: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    v.reduce(|a, b| if older(a, b) { b } else { a })
}

fn major(v: &str) -> &str {
    v.split('.').next().unwrap_or("")
}

fn reg_s(key: &str, v: &str) -> Option<String> {
    crate::reg::get(key, v).ok().and_then(|x| x.data.as_str().map(str::to_string))
}

fn windows_build() -> u32 {
    reg_s(r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuild").and_then(|s| s.parse().ok()).unwrap_or(0)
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

/// A downloaded list, refreshed after `max_age` seconds. `fetch` must return usable data; when it
/// fails, the last good copy is used however old it is.
fn cached(name: &str, max_age: u64, fetch: impl FnOnce() -> Result<Value>) -> Result<Value> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("ncmd").join("cache");
    let p = dir.join(name);
    let read = || std::fs::read_to_string(&p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let age = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|e| e.as_secs());
    if age.is_some_and(|a| a < max_age)
        && let Some(v) = read()
    {
        return Ok(v);
    }
    match fetch() {
        Ok(v) => {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(&p, v.to_string());
            Ok(v)
        }
        Err(e) => match read() {
            Some(v) => {
                warn!("vendor: {name}: {e:#}; using the copy from {} day(s) ago", age.unwrap_or(0) / DAY);
                Ok(v)
            }
            None => Err(e),
        },
    }
}

// ------------------------------------------------------------------ NVIDIA

/// Windows' driver version 32.0.16.2140 -> NVIDIA's 621.40.
pub fn nvidia_version(win: &str) -> Option<String> {
    let parts: Vec<&str> = win.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let digits = format!("{}{:0>4}", parts[2].chars().last()?, parts[3]);
    (digits.len() == 5 && digits.is_ascii()).then(|| format!("{}.{}", &digits[..3], &digits[3..]))
}

/// NVIDIA's product id for a GPU name: the community list (knows desktop from notebook), then
/// NVIDIA's own.
fn nvidia_product(gpu: &str, laptop: bool) -> Result<String> {
    let names = nvidia_names(gpu);
    let community = cached("nvidia-gpu-data.json", 7 * DAY, || {
        let v: Value = serde_json::from_str(&ncmd_client::web_text("https://github.com/ZenitH-AT/nvidia-data/raw/main/gpu-data.json", None)?)?;
        if v["desktop"].as_object().is_none_or(|o| o.is_empty()) {
            bail!("unexpected data in the NVIDIA product list");
        }
        Ok(v)
    });
    if let Ok(v) = &community {
        let order = if laptop || gpu.contains("Laptop") { ["notebook", "desktop"] } else { ["desktop", "notebook"] };
        if let Some(id) = names.iter().find_map(|n| order.iter().find_map(|t| v[*t][n].as_str())) {
            return Ok(id.to_string());
        }
    }
    let own = cached("nvidia-products.json", 7 * DAY, || {
        let m = nvidia_list(&ncmd_client::web_text("https://www.nvidia.com/Download/API/lookupValueSearch.aspx?TypeID=3", None)?);
        if m.is_empty() {
            bail!("unexpected data in NVIDIA's own product list");
        }
        Ok(Value::Object(m))
    })?;
    names.iter().find_map(|n| own[n].as_str()).map(str::to_string).with_context(|| format!("NVIDIA doesn't list '{gpu}'"))
}

/// Spellings to look a GPU up by, most exact first.
fn nvidia_names(gpu: &str) -> Vec<String> {
    let base = gpu.trim().trim_start_matches("NVIDIA ").trim();
    let mut v = vec![base.to_string()];
    let mut add = |s: String| {
        if !v.contains(&s) {
            v.push(s)
        }
    };
    let plain = base.split(" with Max-Q").next().unwrap_or(base).trim();
    add(plain.to_string());
    // "GeForce GTX 1060 6GB": the memory size isn't always part of the listed name
    let no_mem: Vec<&str> = plain.split(' ').filter(|w| !(w.ends_with("GB") && w.trim_end_matches("GB").chars().all(|c| c.is_ascii_digit()))).collect();
    add(no_mem.join(" "));
    v
}

/// `<Name>…</Name><Value>…</Value>` pairs -> {name without "NVIDIA ": id}
fn nvidia_list(xml: &str) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    for part in xml.split("<Name>").skip(1) {
        let Some((name, rest)) = part.split_once("</Name>") else { continue };
        let Some(id) = rest.split_once("<Value>").and_then(|x| x.1.split_once("</Value>")).map(|x| x.0) else { continue };
        m.entry(name.trim().trim_start_matches("NVIDIA ").to_string()).or_insert(Value::String(id.trim().to_string()));
    }
    m
}

fn nvidia(g: &Device, laptop: bool) -> Result<Option<Item>> {
    let pfid = nvidia_product(&g.name, laptop)?;
    let os = if windows_build() >= 22000 { 135 } else { 57 };
    // Game Ready first; workstation cards only have the other branch
    let ask = |branch: &str| -> Result<Value> {
        let url = format!("https://gfwsl.geforce.com/services_toolkit/services/com/nvidia/services/AjaxDriverService.php?func=DriverManualLookup&pfid={pfid}&osID={os}&dch=1{branch}&numberOfResults=1&languageCode=1033");
        let v: Value = serde_json::from_str(&ncmd_client::web_text(&url, None)?).context("NVIDIA's answer")?;
        Ok(v["IDS"][0]["downloadInfo"].clone())
    };
    let mut info = ask("&upCRD=0")?;
    if info["Version"].as_str().is_none() {
        info = ask("")?;
    }
    let (Some(latest), Some(dl)) = (info["Version"].as_str(), info["DownloadURL"].as_str()) else { bail!("NVIDIA lists no driver for this card and Windows version") };
    if !dl.starts_with("https://") || !dl.contains(".nvidia.com/") {
        bail!("NVIDIA's answer points somewhere unexpected ({dl})");
    }
    let have = nvidia_version(&g.version).unwrap_or_default();
    if !have.is_empty() && !older(&have, latest) {
        return Ok(None);
    }
    Ok(Some(Item { kind: "gpu".into(), name: g.name.clone(), from: have, to: latest.into(), source: "nvidia".into(), id: dl.into() }))
}

// ------------------------------------------------------------------ AMD

/// The newest Adrenalin version named on AMD's driver page.
fn adrenalin_version(page: &str) -> Option<String> {
    newest(page.split("adrenalin-edition-").skip(1).filter_map(|s| s.split(['-', '_', '"', '.']).next().map(|a| (s, a))).filter_map(|(s, _)| {
        let end = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
        let v = s[..end].trim_end_matches('.');
        (v.split('.').count() == 3 && v.split('.').all(|x| x.parse::<u32>().is_ok())).then_some(v)
    }))
    .map(str::to_string)
}

/// "Driver Store Version 32.0.x.y" in the release notes: current GPUs, then the older branch.
fn store_versions(html: &str) -> Vec<String> {
    let mut text = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => {
                tag = false;
                text.push(' ');
            }
            c if !tag => text.push(c),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for part in text.split("Driver Store Version").skip(1) {
        let v: String = part.trim_start_matches(|c: char| !c.is_ascii_digit()).chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let v = v.trim_end_matches('.').to_string();
        if v.split('.').count() == 4 && !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

/// The release's version for the branch the installed driver is on (AMD numbers the branches
/// 32.0.3xxxx and 32.0.2xxxx); anything else gets the current one.
fn amd_target<'a>(have: &str, stores: &'a [String]) -> Option<&'a String> {
    let branch = |v: &str| v.split('.').nth(2).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0) / 10000;
    stores.iter().find(|s| branch(s) == branch(have)).or(stores.first())
}

fn amd_gpu(gs: &[&Device]) -> Result<Option<Item>> {
    let latest = adrenalin_version(&ncmd_client::web_text(AMD_REFERER, None)?).context("couldn't find the newest version on AMD's page")?;
    let notes = ncmd_client::web_text(&format!("https://www.amd.com/en/resources/support-articles/release-notes/RN-RAD-WIN-{}.html", latest.replace('.', "-")), None).with_context(|| format!("release notes of AMD Software {latest}"))?;
    let stores = store_versions(&notes);
    // the oldest one decides: one package updates them all
    let Some((g, to)) = gs.iter().filter_map(|g| Some((*g, amd_target(&g.version, &stores)?))).find(|(g, to)| older(&g.version, to)) else {
        if stores.is_empty() {
            bail!("AMD Software {latest} is out, but its release notes don't say which driver version it has");
        }
        return Ok(None);
    };
    // -c has every branch; AMD has used other spellings for some releases
    let url = ["whql-amd", "amd"]
        .iter()
        .flat_map(|p| ["win11-c", "win10-win11-c", "win11", "win10-win11"].map(|s| format!("https://drivers.amd.com/drivers/{p}-software-adrenalin-edition-{latest}-{s}.exe")))
        .find(|u| ncmd_client::web_exists(u, Some(AMD_REFERER)))
        .with_context(|| format!("AMD Software {latest} is out, but its download wasn't found; get it at {AMD_REFERER}"))?;
    let name = gs.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join(" + ");
    Ok(Some(Item { kind: "gpu".into(), name: format!("{name} (AMD Software {latest})"), from: g.version.clone(), to: to.clone(), source: "amd".into(), id: url }))
}

fn amd_chipset() -> Result<Option<Item>> {
    let latest = ncmd_client::web_text("https://drivers.amd.com/drivers/installer/chipset/version.txt", Some(AMD_REFERER))?.trim().to_string();
    if latest.split('.').count() < 3 || !latest.chars().all(|c| c.is_ascii_digit() || c == '.') {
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

// ------------------------------------------------------------------ Intel

/// The driver list Intel's Driver & Support Assistant uses (a zip; Windows' tar unpacks it).
pub(super) fn intel_feed() -> Result<Value> {
    cached("intel-drivers.json", DAY, || {
        let zip = std::env::temp_dir().join(format!("ncmd-intel-{}.zip", std::process::id()));
        ncmd_client::web_download("https://dsadata.intel.com/data/en", None, &zip)?;
        let o = std::process::Command::new("tar.exe").arg("-xOf").arg(&zip).arg("software-configurations.json").output();
        let _ = std::fs::remove_file(&zip);
        let text = String::from_utf8_lossy(&o.context("unpack Intel's driver list")?.stdout).trim_start_matches('\u{feff}').to_string();
        let v: Value = serde_json::from_str(&text).context("Intel's driver list")?;
        // only what's needed: the full list carries megabytes of descriptions
        let keep = v.as_array().context("Intel's driver list has a new format")?.iter().map(|x| {
            serde_json::json!({ "Name": x["Name"], "Version": x["Version"], "IsBeta": x["IsBeta"], "Files": x["Files"], "Components": x["Components"] })
        });
        Ok(Value::Array(keep.collect()))
    })
}

/// "VEN_8086&DEV_2723&SUBSYS_*8086" against "PCI\VEN_8086&DEV_2723&SUBSYS_00848086&REV_1A".
fn id_matches(pattern: &str, id: &str) -> bool {
    let id = id.rsplit('\\').next().unwrap_or(id);
    let mut parts = pattern.split('*');
    let Some(mut rest) = parts.next().and_then(|p| id.strip_prefix(p)) else { return false };
    for p in parts {
        let Some(i) = rest.find(p) else { return false };
        rest = &rest[i + p.len()..];
    }
    rest.is_empty() || rest.starts_with('&')
}

/// This Windows in Intel's spelling, e.g. "windows-11-25h2-64".
fn intel_os() -> String {
    let rel = reg_s(r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion", "DisplayVersion").unwrap_or_default().to_lowercase();
    format!("windows-{}-{rel}-64", if windows_build() >= 22000 { 11 } else { 10 })
}

/// How an Intel package is installed, by its file name; "intel" = not known, left to the user.
pub(super) fn intel_source(url: &str) -> &'static str {
    let f = url.rsplit('/').next().unwrap_or("").to_lowercase();
    match f.rsplit('.').next() {
        Some("exe") if f.starts_with("gfx_win_") => "intel-graphics",
        Some("exe") if f.starts_with("npu_win_") => "intel-npu",
        Some("exe") if f.starts_with("wifi-") => "intel-wifi",
        Some("exe") if f.starts_with("bt-") => "intel-bluetooth",
        Some("zip") if f.starts_with("wired_driver_") => "intel-lan",
        _ => "intel",
    }
}

/// Newer Intel drivers for these devices, one item per package.
fn intel(devs: &[Device], feed: &Value, os: &str) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    for d in devs.iter().filter(|d| !d.version.is_empty() && (d.has_vendor("VEN_8086") || d.has_vendor("VID_8087"))) {
        let mut best: Option<(String, Item)> = None;
        for x in feed.as_array().into_iter().flatten() {
            let name = x["Name"].as_str().unwrap_or_default();
            if x["IsBeta"] == true || name.contains("Historical") {
                continue;
            }
            let has_os = |v: &Value| v.as_array().into_iter().flatten().any(|o| o == os);
            let Some(url) = x["Files"].as_array().into_iter().flatten().find(|f| has_os(&f["OperatingSystems"])).and_then(|f| f["Url"].as_str()) else { continue };
            if !url.starts_with("https://downloadmirror.intel.com/") {
                continue;
            }
            let whole = x["Version"].as_str().and_then(|v| v.split_whitespace().next()).unwrap_or_default();
            // the driver versions this package has for this device on this Windows
            let versions: Vec<&str> = x["Components"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|c| c["DetectionType"] == "Default")
                .filter(|c| c["OperatingSystemOverrides"].as_array().is_none_or(|o| o.is_empty()) || has_os(&c["OperatingSystemOverrides"]))
                .filter(|c| c["DetectionValues"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|p| d.ids.iter().any(|i| id_matches(p, i))))
                .map(|c| c["Version"].as_str().unwrap_or(whole))
                .collect();
            // several can match (one per chip family): the installed driver has to be older than
            // every candidate of its own line before we call it outdated
            let same: Vec<&str> = versions.iter().copied().filter(|v| major(v) == major(&d.version)).collect();
            let pool = if same.is_empty() { &versions } else { &same };
            let (Some(to), true) = (newest(pool.iter().copied()), pool.iter().all(|v| older(&d.version, v))) else { continue };
            if best.as_ref().is_none_or(|(v, _)| older(v, to)) {
                let kind = if d.class == "Display" { "gpu" } else { "driver" };
                let source = intel_source(url);
                let name = if source == "intel" { format!("{} (download only)", d.name) } else { d.name.clone() };
                best = Some((to.to_string(), Item { kind: kind.into(), name, from: d.version.clone(), to: to.into(), source: source.into(), id: url.into() }));
            }
        }
        if let Some((_, i)) = best
            && !out.iter().any(|o| o.id == i.id)
        {
            out.push(i);
        }
    }
    out
}

// ------------------------------------------------------------------ all of them

#[derive(Default)]
pub struct Found {
    pub items: Vec<Item>,
    /// Makers whose graphics driver was checked at the source: Windows Update's (older) copy of it
    /// must not be offered too.
    pub gpu_checked: Vec<&'static str>,
    pub notes: Vec<String>,
}

impl Found {
    fn note(n: String) -> Self {
        Found { notes: vec![n], ..Default::default() }
    }
}

/// The makers' newest drivers for this PC. A maker that can't be asked becomes a note, and Windows
/// Update's driver stays in the list for it.
pub fn gather() -> Found {
    let mut f = Found::default();
    if std::env::var("PROCESSOR_ARCHITEW6432").or_else(|_| std::env::var("PROCESSOR_ARCHITECTURE")).is_ok_and(|a| a.eq_ignore_ascii_case("ARM64")) {
        return f; // the makers' packages are x64; ARM PCs get everything from Windows Update
    }
    let devs = &hardware::present();
    let laptop = hardware::laptop();
    let gpus = |ven: &str| devs.iter().filter(|d| d.class.eq_ignore_ascii_case("Display") && d.has_vendor(ven)).collect::<Vec<_>>();
    let (nv, amd) = (gpus("VEN_10DE"), gpus("VEN_1002"));

    // every maker is asked at the same time; the results keep this order
    let parts = std::thread::scope(|t| {
        let mut jobs = Vec::new();
        if !nv.is_empty() {
            jobs.push(t.spawn(|| timed("NVIDIA", || {
                let mut f = Found::default();
                for g in &nv {
                    match nvidia(g, laptop) {
                        Ok(i) => {
                            f.gpu_checked = vec!["nvidia"];
                            // two cards, one driver package
                            f.items.extend(i.filter(|i| !f.items.iter().any(|o| o.id == i.id)));
                        }
                        Err(e) => f.notes.push(format!("{}: {e:#} — using Windows Update for it", g.name)),
                    }
                }
                f
            })));
        }
        if !amd.is_empty() {
            jobs.push(t.spawn(|| timed("AMD graphics", || match amd_gpu(&amd) {
                Ok(i) => Found { items: i.into_iter().collect(), gpu_checked: vec!["amd"], notes: vec![] },
                Err(e) => Found::note(format!("AMD graphics: {e:#} — using Windows Update for it")),
            })));
        }
        // an AMD chipset on the board, not just an AMD CPU (VMs emulate Intel chipsets)
        if devs.iter().any(|d| d.has_vendor("VEN_1022")) {
            jobs.push(t.spawn(|| timed("AMD chipset", || match amd_chipset() {
                Ok(i) => Found { items: i.into_iter().collect(), ..Default::default() },
                Err(e) => Found::note(format!("AMD chipset: {e:#} — using Windows Update for it")),
            })));
        }
        if devs.iter().any(|d| d.has_vendor("VEN_8086") || d.has_vendor("VID_8087")) {
            jobs.push(t.spawn(|| timed("Intel", || match intel_feed() {
                Ok(feed) => {
                    let mut f = Found { items: intel(devs, &feed, &intel_os()), ..Default::default() };
                    if f.items.iter().any(|x| is_network(&x.source)) {
                        f.notes.push("installing a network driver drops the connection for a moment".into());
                    }
                    f
                }
                Err(e) => Found::note(format!("Intel: {e:#} — using Windows Update for it")),
            })));
        }
        jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Found::note("a driver check failed unexpectedly — using Windows Update for it".into()))).collect::<Vec<_>>()
    });
    for p in parts {
        f.items.extend(p.items);
        f.gpu_checked.extend(p.gpu_checked);
        f.notes.extend(p.notes);
    }
    f
}

/// Run a check and log how long it took (`ncmd -v update … --check`).
pub fn timed<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let t = std::time::Instant::now();
    let r = f();
    debug!("updates: {what} checked in {:.1} s", t.elapsed().as_secs_f32());
    r
}

/// Installing these can cut the connection: they go last, after every download.
pub fn is_network(source: &str) -> bool {
    matches!(source, "intel-lan" | "intel-wifi")
}

// ------------------------------------------------------------------ install

/// Expected signer and silent-install arguments per source.
pub fn installer_spec(source: &str) -> Option<(&'static str, &'static [&'static str])> {
    match source {
        "nvidia" => Some(("NVIDIA Corporation", &["-s", "-noreboot"])),
        "amd" => Some(("Advanced Micro Devices, Inc.", &["-INSTALL"])),
        "amd-chipset" => Some(("Advanced Micro Devices, Inc.", &["/S"])),
        // -s: documented in the packages' installation_readme.txt; it never restarts or downgrades
        "intel-graphics" | "intel-npu" => Some(("Intel Corporation", &["-s"])),
        // WiX bundles. Intel's article says "-q -s", but the Bluetooth one then waits forever, and
        // without /norestart a quiet bundle may restart the PC by itself
        "intel-wifi" | "intel-bluetooth" => Some(("Intel Corporation", &["/quiet", "/norestart"])),
        "intel-lan" => Some(("Intel Corporation", &[])),
        _ => None,
    }
}

pub fn handles(source: &str) -> bool {
    source == "intel" || installer_spec(source).is_some()
}

fn is_wifi(name: &str) -> bool {
    let n = name.to_lowercase();
    ["wi-fi", "wifi", "wireless"].iter().any(|w| n.contains(w))
}

/// What's installed now for a source, to see whether an installer really changed it.
fn current_versions(source: &str) -> Vec<String> {
    let (ven, class) = match source {
        "nvidia" => ("VEN_10DE", "Display"),
        "amd" => ("VEN_1002", "Display"),
        "intel-graphics" => ("VEN_8086", "Display"),
        "intel-npu" => ("VEN_8086", "ComputeAccelerator"),
        "intel-wifi" | "intel-lan" => ("VEN_8086", "Net"),
        "intel-bluetooth" => ("8087", "Bluetooth"),
        _ => return installed("AMD Chipset Software").into_iter().collect(),
    };
    let mut v: Vec<String> = hardware::present().into_iter().filter(|d| d.class.eq_ignore_ascii_case(class) && d.has_vendor(ven) && (class != "Net" || is_wifi(&d.name) == (source == "intel-wifi"))).map(|d| if source == "nvidia" { nvidia_version(&d.version).unwrap_or(d.version) } else { d.version }).collect();
    v.dedup();
    v
}

/// The LAN package is a zip without a signature of its own: it must be the exact file in Intel's
/// list (which we fetch ourselves). Windows then checks each driver's signature when adding it.
fn verify_listed(file: &Path) -> Result<()> {
    let name = file.file_name().context("bad file")?.to_string_lossy().to_string();
    let feed = intel_feed()?;
    let want = feed
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|x| x["Files"].as_array().into_iter().flatten())
        .find(|f| f["Url"].as_str().is_some_and(|u| u.rsplit('/').next() == Some(&name)))
        .and_then(|f| f["Hash"].as_str())
        .with_context(|| format!("{name} isn't in Intel's driver list"))?;
    let o = std::process::Command::new("certutil").arg("-hashfile").arg(file).arg("SHA1").output().context("check the download")?;
    let got = String::from_utf8_lossy(&o.stdout).lines().map(|l| l.replace(' ', "").trim().to_string()).find(|l| l.len() == 40 && l.chars().all(|c| c.is_ascii_hexdigit())).unwrap_or_default();
    if want.len() != 40 || !got.eq_ignore_ascii_case(want) {
        bail!("{name} doesn't match Intel's checksum (incomplete download?) — not installing it");
    }
    Ok(())
}

/// The driver files (.inf) in the unpacked LAN package for these network cards on this Windows.
fn lan_infs(dir: &Path, win11: bool, ids: &[String]) -> Vec<PathBuf> {
    // PCI\VEN_8086&DEV_15F3&… -> VEN_8086&DEV_15F3
    let short: Vec<String> = ids.iter().filter_map(|i| i.split_once("VEN_8086&DEV_").map(|x| format!("VEN_8086&DEV_{}", x.1.chars().take(4).collect::<String>()))).collect();
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                todo.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("inf"))
                && d.file_name().is_some_and(|n| n.eq_ignore_ascii_case(if win11 { "W11" } else { "NDIS68" }))
            {
                // UTF-16 or ASCII: compare without the zero bytes
                let text: Vec<u8> = std::fs::read(&p).unwrap_or_default().into_iter().filter(|b| *b != 0).collect();
                let text = String::from_utf8_lossy(&text).to_uppercase();
                if short.iter().any(|s| text.contains(s.as_str())) {
                    out.push(p);
                }
            }
        }
    }
    out.sort();
    out
}

fn install_lan(zip: &Path) -> Result<String> {
    verify_listed(zip)?;
    let before = current_versions("intel-lan");
    let dir = zip.with_extension("unpacked");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let r = (|| {
        let st = std::process::Command::new("tar.exe").arg("-xf").arg(zip).arg("-C").arg(&dir).status().context("unpack")?;
        if !st.success() {
            bail!("couldn't unpack {}", zip.display());
        }
        let ids: Vec<String> = hardware::present().into_iter().filter(|d| d.class.eq_ignore_ascii_case("Net")).flat_map(|d| d.ids).collect();
        let infs = lan_infs(&dir, windows_build() >= 22000, &ids);
        if infs.is_empty() {
            bail!("the package has no driver for this PC's network card");
        }
        let mut reboot = false;
        for i in &infs {
            info!("vendor: pnputil {}", i.display());
            let o = std::process::Command::new("pnputil").arg("/add-driver").arg(i).arg("/install").output().context("pnputil")?;
            let code = o.status.code().unwrap_or(-1);
            reboot |= matches!(code, 3010 | 1641);
            // 259: already there / nothing newer to do
            if !matches!(code, 0 | 259 | 3010 | 1641) {
                bail!("Windows refused the driver (pnputil {code}): {}", String::from_utf8_lossy(&o.stdout).trim().lines().last().unwrap_or("").trim());
            }
        }
        std::thread::sleep(Duration::from_secs(2)); // the card restarts on the new driver
        outcome("intel-lan", if reboot { 3010 } else { 0 }, &before, &current_versions("intel-lan"))
    })();
    let _ = std::fs::remove_dir_all(&dir);
    r
}

/// Verify and run an installer, then report what Windows says is installed.
pub fn run_installer(file: &Path, source: &str) -> Result<String> {
    let (who, args) = installer_spec(source).context("unknown driver source")?;
    if source == "intel-lan" {
        return install_lan(file);
    }
    let _held = super::signature::verify(file, who)?; // nobody can swap the file while it runs
    let before = current_versions(source);
    info!("vendor: running {} {args:?} (now: {before:?})", file.display());
    let mut child = std::process::Command::new(file).args(args).spawn().context("start the installer")?;
    // a silent installer that waits for input (on a screen nobody sees) must not hang forever
    let limit = Duration::from_secs(if matches!(source, "amd-chipset" | "intel-npu" | "intel-wifi" | "intel-bluetooth") { 15 * 60 } else { 45 * 60 });
    let t = std::time::Instant::now();
    let code = loop {
        if let Some(st) = child.try_wait()? {
            break st.code().unwrap_or(-1);
        }
        if t.elapsed() > limit {
            // with the setup programs it unpacked and started
            let _ = std::process::Command::new("taskkill").args(["/T", "/F", "/PID", &child.id().to_string()]).output();
            let _ = child.kill();
            bail!("the installer didn't finish within {} minutes (it may be waiting for input) — stopped it", limit.as_secs() / 60);
        }
        std::thread::sleep(Duration::from_secs(1));
    };
    let after = current_versions(source);
    info!("vendor: installer ended with {code} (now: {after:?})");
    outcome(source, code, &before, &after)
}

fn outcome(source: &str, code: i32, before: &[String], after: &[String]) -> Result<String> {
    let intel = matches!(source, "intel-graphics" | "intel-npu");
    // the package's wrapper adds 1000 to the installer's own code (seen: 8 -> 1008)
    let code = if intel && (1000..1100).contains(&code) { code - 1000 } else { code };
    let reboot = code == 3010 || code == 1641 || (source == "nvidia" && code == 1) || (intel && matches!(code, 2 | 14 | 17 | 18));
    let now = after.join(", ");
    // Intel's documented reasons
    let why = match code {
        8 if intel => Some("no driver in the package fits this device"),
        11 if intel => Some("not enough disk space"),
        13 if intel => Some("the PC has to be restarted first"),
        15 if intel => Some("a running program is in the way; close your apps and try again"),
        16 if intel => Some("another installation is running"),
        _ => None,
    };
    if after != before && !after.is_empty() {
        return Ok(format!("installed, now {now}{}", if reboot { " — restart the PC to finish" } else { "" }));
    }
    if reboot {
        return Ok("installed — restart the PC to finish".into());
    }
    if let Some(w) = why {
        bail!("{w}");
    }
    if code != 0 {
        bail!("the installer ended with code {code} and the driver is unchanged{}", if now.is_empty() { String::new() } else { format!(" ({now})") });
    }
    if source == "amd-chipset" && now.is_empty() {
        bail!("the installer finished, but no AMD chipset package is installed (not a supported board?)");
    }
    if now.is_empty() {
        bail!("the installer finished, but Windows doesn't show a device using the driver");
    }
    Ok(format!("the installer finished, but Windows still reports {now} — restart the PC, then check again"))
}

/// Intel: put the verified package in Downloads and say so.
fn fetch_intel(item: &Item) -> Result<String> {
    let dir = ncmd_client::xfer::downloads_dir();
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(item.id.rsplit('/').next().context("bad link")?);
    let zip = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    if !file.exists() {
        println!("downloading {} …", item.name);
        // under another name until it's checked: nobody should start an unverified file
        let part = file.with_extension(if zip { "part.zip" } else { "part.exe" });
        ncmd_client::web_download(&item.id, None, &part)?;
        if !zip && let Err(e) = super::signature::verify(&part, "Intel Corporation") {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
        std::fs::rename(&part, &file)?;
    } else if !zip {
        super::signature::verify(&file, "Intel Corporation")?;
    }
    Ok(format!("downloaded to {} — {} to install it (ncmd doesn't know this package's silent mode)", file.display(), if zip { "unpack it and run its setup" } else { "run it" }))
}

/// What `download` leaves behind: a verified installer, or a finished job with its message.
pub enum Got {
    File(PathBuf),
    Done(String),
}

/// Download one driver package and check that it's the maker's.
pub fn download(item: &Item) -> Result<Got> {
    if item.source == "intel" {
        return fetch_intel(item).map(Got::Done);
    }
    let (who, _) = installer_spec(&item.source).context("unknown driver source")?;
    // before downloading a gigabyte: can we install at all?
    if !crate::util::is_elevated() && !crate::agent::service::reachable() {
        bail!("driver installers need an elevated terminal, or the ncmd service: `ncmd agent service on`");
    }
    let dir = std::env::temp_dir().join("ncmd-drivers");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(item.id.rsplit('/').next().unwrap_or("driver.exe"));
    println!("downloading {} …", item.name);
    let referer = item.source.starts_with("amd").then_some(AMD_REFERER);
    let r = ncmd_client::web_download(&item.id, referer, &file).and_then(|_| match item.source.as_str() {
        "intel-lan" => verify_listed(&file),
        _ => super::signature::verify(&file, who).map(drop),
    });
    match r {
        Ok(()) => Ok(Got::File(file)),
        Err(e) => {
            let _ = std::fs::remove_file(&file);
            Err(e)
        }
    }
}

/// Install a downloaded package silently (here, or through the service) and delete it.
pub fn install(item: &Item, got: Got) -> Result<String> {
    let file = match got {
        Got::File(f) => f,
        Got::Done(m) => return Ok(m),
    };
    println!("installing {} ({}) …", item.name, match item.source.as_str() {
        s if is_network(s) => "the connection drops for a moment",
        "intel-bluetooth" | "intel-npu" | "amd-chipset" => "this takes a moment",
        _ => "the screen may flicker",
    });
    let r = if crate::util::is_elevated() { run_installer(&file, &item.source) } else { crate::agent::service::install_driver(&file, &item.source) };
    let _ = std::fs::remove_file(&file);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, class: &str, id: &str, version: &str) -> Device {
        Device { name: name.into(), class: class.into(), ids: vec![id.into()], version: version.into() }
    }

    #[test]
    fn versions() {
        assert_eq!(nvidia_version("32.0.16.2140").as_deref(), Some("621.40"));
        assert_eq!(nvidia_version("32.0.15.6094").as_deref(), Some("560.94"));
        assert!(older("621.40", "621.47") && !older("621.47", "621.47") && older("8.9.1", "8.11.26.148"));
        assert!(older("32.0.11024.2", "32.0.21045.35002") && !older("24.90.0", "24.90.0.0"));
    }

    #[test]
    fn nvidia_lookup() {
        assert_eq!(nvidia_names("NVIDIA GeForce GTX 1060 6GB"), ["GeForce GTX 1060 6GB", "GeForce GTX 1060"]);
        assert_eq!(nvidia_names("NVIDIA GeForce RTX 2070 with Max-Q Design")[1], "GeForce RTX 2070");
        let m = nvidia_list(r#"<LookupValue ParentID="1"><Name>NVIDIA GeForce RTX 5070</Name><Value>1070</Value></LookupValue><LookupValue><Name>RTX A2000</Name><Value>1058</Value></LookupValue>"#);
        assert_eq!((m["GeForce RTX 5070"].as_str(), m["RTX A2000"].as_str()), (Some("1070"), Some("1058")));
    }

    #[test]
    fn amd_pages() {
        let page = r#"href="https://drivers.amd.com/drivers/installer/amd-software-adrenalin-edition-26.12.1-minimalsetup-261214_web.exe" x adrenalin-edition-26.9.2-win11"#;
        assert_eq!(adrenalin_version(page).as_deref(), Some("26.12.1"));
        assert_eq!(adrenalin_version("nothing here"), None);
        let s = store_versions("<li>Windows Driver Store Version <b>32.0.32031.5009</b></li><p>(Windows Driver Store Version 32.0.21045.35002)</p>");
        assert_eq!(s, ["32.0.32031.5009", "32.0.21045.35002"]);
        assert_eq!(amd_target("32.0.21045.29003", &s).unwrap(), "32.0.21045.35002"); // older-GPU branch
        assert_eq!(amd_target("32.0.11024.2", &s).unwrap(), "32.0.32031.5009");
        assert!(amd_target("32.0.11024.2", &[]).is_none());
    }

    #[test]
    fn intel_matching() {
        let wifi = r"PCI\VEN_8086&DEV_2725&SUBSYS_00248086&REV_1A";
        assert!(id_matches("VEN_8086&DEV_2725&SUBSYS_*8086", wifi) && id_matches("VEN_8086&DEV_2725", wifi));
        assert!(!id_matches("VEN_8086&DEV_272", wifi) && !id_matches("VEN_8086&DEV_2725&SUBSYS_*1A56", wifi));
        let feed = serde_json::json!([
            { "Name": "Wi-Fi", "Version": "24.90.0", "IsBeta": false, "Files": [{ "Url": "https://downloadmirror.intel.com/1/w.exe", "OperatingSystems": ["windows-11-25h2-64"] }],
              "Components": [{ "Version": "24.90.0.3", "DetectionType": "Default", "DetectionValues": ["VEN_8086&DEV_2725&SUBSYS_*8086"], "OperatingSystemOverrides": [] }] },
            { "Name": "LAN", "Version": "31.3", "IsBeta": false, "Files": [{ "Url": "https://downloadmirror.intel.com/2/l.zip", "OperatingSystems": ["windows-11-25h2-64"] }],
              "Components": [{ "Version": "12.18.9.10", "DetectionType": "Default", "DetectionValues": ["VEN_8086&DEV_0D4C"], "OperatingSystemOverrides": [] },
                             { "Version": "12.19.2.68", "DetectionType": "Default", "DetectionValues": ["VEN_8086&DEV_0D4C"], "OperatingSystemOverrides": [] }] }
        ]);
        let os = "windows-11-25h2-64";
        let i = intel(&[dev("AX210", "Net", wifi, "23.40.0.4")], &feed, os);
        assert_eq!((i.len(), i[0].to.as_str(), i[0].source.as_str()), (1, "24.90.0.3", "intel"));
        for (f, src) in [("WiFi-24.90.0-Driver64-Win10-Win11.exe", "intel-wifi"), ("BT-24.90.0-64UWD-Win10-Win11.exe", "intel-bluetooth"), ("gfx_win_101.9261.exe", "intel-graphics"), ("npu_win_32.0.100.5600.exe", "intel-npu"), ("Wired_driver_31.3_x64.zip", "intel-lan"), ("win64_15.45.34.5174.exe", "intel")] {
            assert_eq!(intel_source(&format!("https://downloadmirror.intel.com/1/{f}")), src);
        }
        assert!(intel(&[dev("AX210", "Net", wifi, "24.90.0.3")], &feed, os).is_empty());
        assert!(intel(&[dev("AX210", "Net", wifi, "23.40.0.4")], &feed, "windows-10-1507-64").is_empty());
        // between two candidate lines: not provably outdated, so not offered
        assert!(intel(&[dev("I219", "Net", r"PCI\VEN_8086&DEV_0D4C&REV_00", "12.19.0.1")], &feed, os).is_empty());
        assert!(intel(&[dev("Radeon", "Display", r"PCI\VEN_1002&DEV_1", "1.0")], &feed, os).is_empty());
    }

    #[test]
    fn outcomes() {
        let v = |s: &str| vec![s.to_string()];
        assert!(outcome("nvidia", 0, &v("621.40"), &v("621.47")).unwrap().contains("now 621.47"));
        assert!(outcome("nvidia", 1, &v("621.40"), &v("621.47")).unwrap().contains("restart"));
        assert!(outcome("amd", 7, &v("1"), &v("1")).is_err());
        assert!(outcome("amd", 0, &v("1"), &v("1")).unwrap().contains("still reports 1"));
        assert!(outcome("amd-chipset", 0, &[], &[]).is_err());
        assert!(outcome("intel-graphics", 14, &v("1"), &v("1")).unwrap().contains("restart"));
        assert!(outcome("intel-graphics", 1014, &v("1"), &v("1")).unwrap().contains("restart"));
        assert!(outcome("intel-npu", 1008, &[], &[]).unwrap_err().to_string().contains("fits this device"));
        assert!(outcome("intel-wifi", 0, &[], &[]).is_err());
        assert!(is_wifi("Intel(R) Wi-Fi 6E AX211 160MHz") && is_wifi("Intel(R) Dual Band Wireless-AC 8265") && !is_wifi("Intel(R) Ethernet Controller I225-V"));
        assert!(outcome("intel-graphics", 8, &v("1"), &v("1")).unwrap_err().to_string().contains("fits this device"));
    }

    /// The real packages' silent mode on a PC without the hardware: NCMD_PKG=<folder with them>
    #[test]
    #[ignore]
    fn live_silent() {
        let dir = PathBuf::from(std::env::var("NCMD_PKG").unwrap());
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let src = intel_source(&e.path().display().to_string().replace('\\', "/"));
            let t = std::time::Instant::now();
            let r = if src == "intel-lan" {
                verify_listed(&e.path()).unwrap();
                let out = dir.join("lan");
                std::fs::create_dir_all(&out).unwrap();
                assert!(std::process::Command::new("tar.exe").arg("-xf").arg(e.path()).arg("-C").arg(&out).status().unwrap().success());
                Ok(format!("{:?}", lan_infs(&out, true, &[r"PCI\VEN_8086&DEV_15F3&SUBSYS_00008086".into()])))
            } else {
                run_installer(&e.path(), src)
            };
            println!("{src}: {r:?} after {} s", t.elapsed().as_secs());
        }
    }

    /// Real servers, pretend devices: `cargo test live_sources -- --ignored --nocapture` on Windows.
    #[test]
    #[ignore]
    fn live_sources() {
        let r = nvidia(&dev("NVIDIA GeForce RTX 5070", "Display", r"PCI\VEN_10DE&DEV_2F04", "32.0.15.6094"), false).unwrap().unwrap();
        println!("{r:?}");
        println!("workstation: {:?}", nvidia(&dev("NVIDIA RTX A2000 12GB", "Display", r"PCI\VEN_10DE&DEV_2571", "32.0.15.6094"), false).unwrap().unwrap());
        println!("{:?}", amd_gpu(&[&dev("AMD Radeon(TM) Graphics", "Display", r"PCI\VEN_1002&DEV_13C0", "32.0.11024.2")]).unwrap().unwrap());
        println!("{:?}", amd_chipset().unwrap());
        let feed = intel_feed().unwrap();
        let i = intel(&[dev("Arc", "Display", r"PCI\VEN_8086&DEV_56A0&SUBSYS_00000000", "31.0.101.1"), dev("AX210", "Net", r"PCI\VEN_8086&DEV_2725&SUBSYS_00248086&REV_1A", "22.0.0.1"), dev("BT", "Bluetooth", r"USB\VID_8087&PID_0032&REV_0000", "22.0.0.1")], &feed, "windows-11-25h2-64");
        i.iter().for_each(|x| println!("{x:?}"));
        assert_eq!(i.len(), 3);
    }
}
