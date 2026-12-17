//! `ncmd wake <pc>`: Wake-on-LAN. The PC's network card address is remembered whenever ncmd talks
//! to it, so a PC you've logged in to can be woken by name.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// The MAC address for an IP from the ARP / neighbour table ("aa:bb:cc:dd:ee:ff").
pub fn mac_of(ip: IpAddr) -> Option<String> {
    let ip = ip.to_string();
    let text = if cfg!(windows) {
        let mut c = std::process::Command::new("arp");
        c.args(["-a", &ip]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        String::from_utf8_lossy(&c.output().ok()?.stdout).to_string()
    } else {
        std::fs::read_to_string("/proc/net/arp").ok()?
    };
    let line = text.lines().find(|l| l.split_whitespace().next() == Some(ip.as_str()))?;
    line.split_whitespace().find_map(parse_mac).filter(|m| m != "00:00:00:00:00:00")
}

/// "AA-BB-CC-DD-EE-FF" / "aa:bb:cc:dd:ee:ff" -> "aa:bb:cc:dd:ee:ff"
pub fn parse_mac(s: &str) -> Option<String> {
    let parts: Vec<&str> = s.split([':', '-']).collect();
    if parts.len() != 6 || parts.iter().any(|p| p.len() != 2 || !p.chars().all(|c| c.is_ascii_hexdigit())) {
        return None;
    }
    Some(parts.join(":").to_lowercase())
}

fn magic(mac: &str) -> Result<Vec<u8>> {
    let bytes: Vec<u8> = mac.split(':').map(|p| u8::from_str_radix(p, 16)).collect::<Result<_, _>>()?;
    let mut p = vec![0xffu8; 6];
    for _ in 0..16 {
        p.extend_from_slice(&bytes);
    }
    Ok(p)
}

/// Send the magic packet (a few times, on every network) for a saved PC name or a MAC address.
/// `wait`: then wait up to 3 minutes until the PC answers.
pub fn cmd_wake(target: &str, wait: bool) -> Result<i32> {
    let (name, mac, host) = match parse_mac(target) {
        Some(m) => (m.clone(), m, None),
        None => {
            let h = crate::find_host(Some(target)).with_context(|| format!("not logged in to '{target}' — log in once while it's on (or give its MAC address)"))?;
            let m = h.mac.clone().with_context(|| {
                format!("ncmd doesn't know '{}''s network card yet — run any command on it once while it's on (e.g. `ncmd @{} vol get`), or give its MAC address", h.name, h.name)
            })?;
            (h.name.clone(), m, Some(h))
        }
    };
    let packet = magic(&mac)?;
    let sock = UdpSocket::bind(("0.0.0.0", 0))?;
    sock.set_broadcast(true)?;
    let mut targets = crate::broadcast_targets();
    if let Some(ip) = host.as_ref().and_then(|h| h.addr.parse::<Ipv4Addr>().ok()) {
        targets.push(ip); // routers that keep the ARP entry deliver it directly too
    }
    let mut sent = 0;
    for _ in 0..3 {
        for b in &targets {
            for port in [9u16, 7] {
                if sock.send_to(&packet, (*b, port)).is_ok() {
                    sent += 1;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if sent == 0 {
        bail!("couldn't send the wake-up packet (no network?)");
    }
    eprintln!("sent a wake-up to {name} ({mac})");
    let Some(h) = host.filter(|_| wait) else {
        eprintln!("(the PC needs Wake-on-LAN enabled in its BIOS/UEFI and network adapter settings)");
        return Ok(0);
    };
    eprint!("waiting for it to answer");
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(180) {
        if std::net::TcpStream::connect_timeout(&(h.addr.parse::<IpAddr>().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)), h.port).into(), Duration::from_secs(2)).is_ok() {
            eprintln!("\n{} is up ({} s)", h.name, t.elapsed().as_secs());
            return Ok(0);
        }
        eprint!(".");
        std::thread::sleep(Duration::from_secs(3));
    }
    eprintln!();
    bail!("{} didn't answer within 3 minutes (Wake-on-LAN off, or ncmd's agent not running there yet?)", h.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macs() {
        assert_eq!(parse_mac("AA-BB-CC-DD-EE-0F").as_deref(), Some("aa:bb:cc:dd:ee:0f"));
        assert!(parse_mac("aa:bb:cc").is_none() && parse_mac("192.168.1.1").is_none());
        let p = magic("01:02:03:04:05:06").unwrap();
        assert_eq!(p.len(), 102);
        assert_eq!(&p[..6], &[0xff; 6]);
        assert_eq!(&p[96..], &[1, 2, 3, 4, 5, 6]);
    }
}
