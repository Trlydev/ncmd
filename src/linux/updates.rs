//! Update sources on Linux: the system package manager (pacman / apt / dnf / zypper), Flatpak,
//! device firmware (fwupd) and ncmd itself. `drivers` keeps only the kernel, firmware, microcode
//! and the graphics stack (Mesa / Vulkan / NVIDIA / Xorg drivers).

use std::io::IsTerminal;
use std::process::{Command, Stdio};

use anyhow::{Result, bail};

use super::sys;
use crate::common::updates::{Item, Scope};

/// Which part of "drivers" a package is, if any.
pub fn classify(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    let n = n.as_str();
    let starts = |p: &[&str]| p.iter().any(|x| n.starts_with(x));
    if starts(&["linux-firmware", "firmware-", "sof-firmware", "alsa-firmware"]) || n.ends_with("-firmware") || n.contains("-firmware-") {
        return Some("firmware");
    }
    if matches!(n, "amd-ucode" | "intel-ucode" | "intel-microcode" | "amd64-microcode" | "microcode_ctl" | "ucode-amd" | "ucode-intel") {
        return Some("firmware");
    }
    // kernels: linux, linux-lts, linux-zen, linux-cachyos …, Debian linux-image-*, Fedora kernel*
    let kernel = (n == "linux" || (n.starts_with("linux-") && !starts(&["linux-api-headers", "linux-tools", "linux-docs", "linux-libc-dev", "linux-base", "linux-sound-base"])))
        || starts(&["kernel", "kernel-default", "kernel-core", "kernel-modules"]);
    if kernel {
        return Some("kernel");
    }
    if starts(&["mesa", "lib32-mesa", "libgl1-mesa", "libglx-mesa", "libegl-mesa", "vulkan-", "lib32-vulkan-", "mesa-vulkan", "nvidia", "lib32-nvidia", "libnvidia", "xf86-video-", "xserver-xorg-video-", "intel-media-driver", "libva-mesa", "libva-intel", "intel-compute-runtime", "opencl-", "rocm-opencl", "xorg-server", "xserver-xorg-core", "xwayland", "xorg-xwayland"]) {
        return Some("graphics");
    }
    None
}

fn pm() -> Option<&'static str> {
    ["pacman", "apt-get", "dnf", "zypper"].into_iter().find(|p| sys::have(p))
}

/// Like `lines`, but an exit code outside `ok` is a failed check (offline …), not "no updates".
fn checked(prog: &str, args: &[&str], ok: &[i32], notes: &mut Vec<String>) -> Vec<String> {
    match Command::new(prog).args(args).stdin(Stdio::null()).output() {
        Ok(o) if o.status.code().is_some_and(|c| ok.contains(&c)) => String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect(),
        Ok(o) => {
            let e = String::from_utf8_lossy(&o.stderr).lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no internet?").trim().to_string();
            notes.push(format!("{prog} couldn't check for updates: {e}"));
            vec![]
        }
        Err(e) => {
            notes.push(format!("{prog}: {e}"));
            vec![]
        }
    }
}

fn lines(prog: &str, args: &[&str]) -> Vec<String> {
    Command::new(prog).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect()).unwrap_or_default()
}

fn packages(notes: &mut Vec<String>) -> Vec<Item> {
    let mut v = Vec::new();
    let item = |name: &str, from: &str, to: &str, src: &str| Item { kind: String::new(), name: name.into(), from: from.into(), to: to.into(), source: src.into(), id: name.into() };
    match pm() {
        Some("pacman") => {
            if !sys::have("checkupdates") {
                notes.push("install pacman-contrib to list Arch updates safely (ncmd never runs a partial `pacman -Sy`)".into());
                return v;
            }
            for l in checked("checkupdates", &[], &[0, 2], notes) {
                // "linux 7.3.8.arch1-1 -> 7.3.9.arch1-1"
                let f: Vec<&str> = l.split_whitespace().collect();
                if f.len() >= 4 && f[2] == "->" {
                    v.push(item(f[0], f[1], f[3], "pacman"));
                }
            }
        }
        Some("apt-get") => {
            notes.push("from the last `apt update` (it needs root to refresh)".into());
            for l in lines("apt", &["list", "--upgradable"]) {
                // "name/suite 1.2.3 amd64 [upgradable from: 1.2.2]"
                let Some((name, rest)) = l.split_once('/') else { continue };
                let f: Vec<&str> = rest.split_whitespace().collect();
                let from = l.split("upgradable from: ").nth(1).map(|s| s.trim_end_matches(']')).unwrap_or("");
                if f.len() >= 2 {
                    v.push(item(name, from, f[1], "apt"));
                }
            }
        }
        Some("dnf") => {
            for l in checked("dnf", &["check-update", "-q"], &[0, 100], notes) {
                let f: Vec<&str> = l.split_whitespace().collect();
                if f.len() == 3 && !l.starts_with(' ') {
                    let name = f[0].rsplit_once('.').map_or(f[0], |x| x.0);
                    v.push(item(name, "", f[1], "dnf"));
                }
            }
        }
        Some("zypper") => {
            for l in checked("zypper", &["-q", "list-updates"], &[0], notes) {
                let f: Vec<&str> = l.split('|').map(str::trim).collect();
                if f.len() >= 6 && f[0] == "v" {
                    v.push(item(f[2], f[3], f[4], "zypper"));
                }
            }
        }
        _ => notes.push("no known package manager (pacman, apt, dnf, zypper)".into()),
    }
    v
}

fn flatpaks() -> Vec<Item> {
    if !sys::have("flatpak") {
        return vec![];
    }
    lines("flatpak", &["remote-ls", "--updates", "--columns=name,application,version"])
        .iter()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 2).then(|| Item { kind: "app".into(), name: f[0].to_string(), from: String::new(), to: f.get(2).unwrap_or(&"").to_string(), source: "flatpak".into(), id: f[1].to_string() })
        })
        .collect()
}

fn firmware() -> Vec<Item> {
    if !sys::have("fwupdmgr") {
        return vec![];
    }
    let Ok(o) = Command::new("fwupdmgr").args(["get-updates", "--json"]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return vec![] };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&o.stdout) else { return vec![] };
    v["Devices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            let rel = d["Releases"].as_array()?.first()?;
            Some(Item {
                kind: "firmware".into(),
                name: d["Name"].as_str().unwrap_or("device").to_string(),
                from: d["Version"].as_str().unwrap_or_default().to_string(),
                to: rel["Version"].as_str().unwrap_or_default().to_string(),
                source: "fwupd".into(),
                id: d["DeviceId"].as_str().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

fn ncmd_self() -> Option<Item> {
    let current = env!("CARGO_PKG_VERSION");
    let r = ncmd_client::latest(ncmd_client::release_asset()).ok()?;
    ncmd_client::newer(&r.version, current).then(|| Item { kind: "ncmd".into(), name: "ncmd".into(), from: current.into(), to: r.version, source: "ncmd".into(), id: "ncmd".into() })
}

pub fn gather(scope: Scope) -> Result<(Vec<Item>, Vec<String>)> {
    let mut notes = Vec::new();
    let mut items: Vec<Item> = packages(&mut notes)
        .into_iter()
        .filter_map(|mut i| match (scope, classify(&i.name)) {
            (Scope::Drivers, None) => None,
            (_, c) => {
                i.kind = c.unwrap_or("package").into();
                Some(i)
            }
        })
        .collect();
    // drivers first, then the rest
    items.sort_by_key(|i| match i.kind.as_str() {
        "kernel" => 0,
        "firmware" => 1,
        "graphics" => 2,
        _ => 3,
    });
    items.extend(firmware());
    if scope == Scope::All {
        items.extend(flatpaks());
        items.extend(ncmd_self());
    }
    if pm() == Some("pacman") && items.iter().any(|i| i.source == "pacman") {
        notes.push("Arch installs pacman updates together (a partial upgrade can break the system): picking any of them upgrades all".into());
    }
    Ok((items, notes))
}

/// Run as root: sudo in a terminal (it asks for the password there), else only without a password.
fn sudo(args: &[&str]) -> Result<()> {
    let tty = std::io::stdin().is_terminal();
    let mut c = Command::new("sudo");
    if !tty {
        c.arg("-n");
    }
    let st = c.args(args).status().map_err(|_| anyhow::anyhow!("sudo is not installed"))?;
    if !st.success() {
        if !tty {
            bail!("{} needs root and there's no terminal to ask for the sudo password in — run it on that PC's terminal", args[0]);
        }
        bail!("{} failed (exit {})", args[0], st.code().unwrap_or(-1));
    }
    Ok(())
}

pub fn install(items: &[Item]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let of = |src: &str| items.iter().filter(|i| i.source == src).map(|i| i.id.as_str()).collect::<Vec<_>>();
    let mut step = |label: &str, r: Result<()>| match r {
        Ok(()) => out.push(format!("✓ {label}")),
        Err(e) => out.push(format!("✗ {label}: {e:#}")),
    };
    let pk = of("pacman");
    if !pk.is_empty() {
        step("system packages (pacman -Syu)", sudo(&["pacman", "-Syu", "--noconfirm"]));
    }
    let pk = of("apt");
    if !pk.is_empty() {
        let mut a = vec!["apt-get", "install", "--only-upgrade", "-y"];
        a.extend(pk.iter());
        step(&format!("{} apt package(s)", pk.len()), sudo(&a));
    }
    let pk = of("dnf");
    if !pk.is_empty() {
        let mut a = vec!["dnf", "upgrade", "-y"];
        a.extend(pk.iter());
        step(&format!("{} dnf package(s)", pk.len()), sudo(&a));
    }
    let pk = of("zypper");
    if !pk.is_empty() {
        let mut a = vec!["zypper", "-n", "update"];
        a.extend(pk.iter());
        step(&format!("{} zypper package(s)", pk.len()), sudo(&a));
    }
    let pk = of("flatpak");
    if !pk.is_empty() {
        let mut a = vec!["update", "-y", "--noninteractive"];
        a.extend(pk.iter());
        let r = Command::new("flatpak").args(&a).status().map_err(anyhow::Error::from).and_then(|s| if s.success() { Ok(()) } else { Err(anyhow::anyhow!("flatpak failed")) });
        step(&format!("{} flatpak app(s)", pk.len()), r);
    }
    for id in of("fwupd") {
        let r = Command::new("fwupdmgr").args(["update", id, "-y", "--no-reboot-check"]).status().map_err(anyhow::Error::from).and_then(|s| if s.success() { Ok(()) } else { Err(anyhow::anyhow!("fwupdmgr failed")) });
        step(&format!("firmware {id}"), r);
    }
    if !of("ncmd").is_empty() {
        step("ncmd", super::setup::update(false, false).map(|_| ()));
    }
    if items.iter().any(|i| matches!(i.kind.as_str(), "kernel" | "firmware")) {
        out.push("restart the PC to use the new kernel / firmware".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn driver_packages() {
        assert_eq!(classify("linux"), Some("kernel"));
        assert_eq!(classify("linux-cachyos-bore"), Some("kernel"));
        assert_eq!(classify("linux-image-6.8.0-45-generic"), Some("kernel"));
        assert_eq!(classify("linux-api-headers"), None);
        assert_eq!(classify("linux-firmware-amdgpu"), Some("firmware"));
        assert_eq!(classify("intel-ucode"), Some("firmware"));
        assert_eq!(classify("mesa"), Some("graphics"));
        assert_eq!(classify("nvidia-utils"), Some("graphics"));
        assert_eq!(classify("firefox"), None);
        assert_eq!(classify("llvm-libs"), None);
    }
}
