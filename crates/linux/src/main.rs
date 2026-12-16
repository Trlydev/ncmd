//! ncmd for Linux: control Windows PCs running ncmd over the LAN — no SSH.
//!
//!   ncmd discover                 find PCs with `ncmd remote on`
//!   ncmd login <pc> [--key K]     log in once (password prompt, or a shared key)
//!   ncmd vol mute                 run on the default PC
//!   ncmd @gamingpc win list       run on a specific PC
//!   ncmd hosts | default <pc> | logout <pc>

use std::io::{IsTerminal, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ncmd_proto as proto;
use serde::{Deserialize, Serialize};

const USAGE: &str = "\
ncmd for Linux — control Windows PCs running ncmd over the LAN (no SSH)

On the Windows PC (once):  ncmd remote on --password <something>     (or: ncmd remote key)

  ncmd discover                     find PCs on the network
  ncmd login <pc|ip>                log in (asks for the password)
  ncmd login <pc|ip> --key <key>    log in with a shared key from `ncmd remote key`
  ncmd login <pc|ip> --password <p> non-interactive (scripts; lands in shell history)
  ncmd <command…>                   run on the default PC, e.g.  ncmd vol mute
  ncmd @<pc> <command…>             run on a specific PC, e.g.  ncmd @gamingpc win list
  ncmd hosts                        PCs you're logged in to (* = default)
  ncmd default <pc>                 change the default PC
  ncmd logout <pc>                  forget a PC

Everything else is the Windows ncmd: `ncmd help` shows what it can do.";

// ------------------------------------------------------------------ saved hosts

#[derive(Serialize, Deserialize, Clone)]
struct Host {
    id: String,
    name: String,
    addr: String,
    port: u16,
    /// "password" or "key"
    auth: String,
    /// derived secret (hex); the password itself is never stored
    secret: String,
}

#[derive(Serialize, Deserialize, Default)]
struct Hosts {
    default: Option<String>,
    hosts: Vec<Host>,
}

fn hosts_path() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .context("$HOME not set")?;
    Ok(base.join("ncmd").join("hosts.json"))
}

fn load() -> Hosts {
    hosts_path().ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save(h: &Hosts) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let p = hosts_path()?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&p)?;
    f.write_all(serde_json::to_string_pretty(h)?.as_bytes())?;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?; // also for an existing file
    Ok(())
}

impl Hosts {
    fn find(&self, q: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.name.eq_ignore_ascii_case(q) || h.id == q || h.addr == q)
    }
}

// ------------------------------------------------------------------ discovery

/// Broadcast addresses of every IPv4 interface (plus the global one).
fn broadcast_targets() -> Vec<Ipv4Addr> {
    let mut v = vec![Ipv4Addr::BROADCAST];
    if let Ok(ifs) = if_addrs::get_if_addrs() {
        for i in ifs {
            if let if_addrs::IfAddr::V4(a) = i.addr
                && !a.ip.is_loopback()
                && let Some(b) = a.broadcast
                && !v.contains(&b)
            {
                v.push(b);
            }
        }
    }
    v
}

fn discover(timeout: Duration) -> Result<Vec<(proto::Announce, IpAddr)>> {
    // Reply port = 47801 when free, so a host firewall can allow it by port
    // (e.g. `sudo ufw allow 47801/udp`); replies to broadcasts aren't "related" traffic.
    let sock = UdpSocket::bind(("0.0.0.0", proto::UDP_PORT)).or_else(|_| UdpSocket::bind(("0.0.0.0", 0)))?;
    sock.set_broadcast(true)?;
    for b in broadcast_targets() {
        let _ = sock.send_to(proto::DISCOVER, (b, proto::UDP_PORT));
    }
    let deadline = Instant::now() + timeout;
    let mut found: Vec<(proto::Announce, IpAddr)> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        sock.set_read_timeout(Some(left))?;
        match sock.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Ok(a) = serde_json::from_slice::<proto::Announce>(&buf[..n])
                    && a.proto == proto::PROTO
                    && !found.iter().any(|(x, _)| x.id == a.id)
                {
                    found.push((a, from.ip()));
                }
            }
            Err(_) => break,
        }
    }
    found.sort_by(|a, b| a.0.name.to_lowercase().cmp(&b.0.name.to_lowercase()));
    Ok(found)
}

// ------------------------------------------------------------------ connecting

fn connect(addr: &str, port: u16) -> Result<TcpStream> {
    let sa: SocketAddr = (addr, port).to_socket_addrs()?.next().with_context(|| format!("can't resolve {addr}"))?;
    let s = TcpStream::connect_timeout(&sa, Duration::from_secs(3)).with_context(|| format!("can't reach {sa} (is the PC on, `ncmd remote on`, agent running?)"))?;
    s.set_nodelay(true)?;
    Ok(s)
}

struct Outcome {
    code: i32,
}

/// One request: stream output to our stdout/stderr, return the exit code.
/// The agent closes without a hello when this address is locked out after failed logins.
fn handshake_hint(e: anyhow::Error) -> anyhow::Error {
    if e.to_string().contains("closed during handshake") {
        anyhow::anyhow!("the PC refused the connection — too many failed logins from this computer? wait a minute and try again")
    } else {
        e
    }
}

fn run_on(stream: TcpStream, h: &Host, args: Vec<String>, stdin: Option<String>, quiet: bool) -> Result<Outcome> {
    let (r, hello) = proto::client_hello(stream.try_clone()?).map_err(handshake_hint)?;
    if hello.id != h.id {
        bail!("a different PC ('{}') answered at {} — run `ncmd discover`", hello.name, h.addr);
    }
    let secret: proto::Secret = proto::from_hex(&h.secret)?.try_into().map_err(|_| anyhow::anyhow!("corrupt saved secret; `ncmd login {}` again", h.name))?;
    let (mut rx, _tx) = proto::client_finish(r, stream, &hello, &h.auth, &secret, &proto::Request { args, stdin })?;
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    loop {
        let f = rx.recv().map_err(|e| {
            if e.to_string().contains("closed") {
                anyhow::anyhow!("'{}' rejected the login — the password/key changed? run `ncmd login {}` again", h.name, h.name)
            } else {
                e
            }
        })?;
        match f.first() {
            Some(&proto::OUT) if !quiet => {
                out.write_all(&f[1..])?;
                out.flush()?;
            }
            Some(&proto::ERR) if !quiet => {
                err.write_all(&f[1..])?;
                err.flush()?;
            }
            Some(&proto::EXIT) if f.len() >= 5 => return Ok(Outcome { code: i32::from_le_bytes(f[1..5].try_into()?) }),
            Some(&proto::REFUSED) => bail!("{}", String::from_utf8_lossy(&f[1..])),
            _ => {}
        }
    }
}

fn run(target: Option<&str>, args: Vec<String>) -> Result<i32> {
    let mut hs = load();
    let h = match target {
        Some(t) => hs.find(t).cloned().with_context(|| format!("not logged in to '{t}' — `ncmd login {t}` first (`ncmd hosts` lists yours)"))?,
        None => {
            let d = hs.default.clone().context("no PC yet — `ncmd discover`, then `ncmd login <pc>`")?;
            hs.hosts.iter().find(|h| h.id == d).cloned().context("default PC not found — `ncmd default <pc>`")?
        }
    };
    let stdin = if args.iter().any(|a| a == "-") && !std::io::stdin().is_terminal() {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Some(s)
    } else {
        None
    };
    let stream = match connect(&h.addr, h.port) {
        Ok(s) => s,
        Err(e) => {
            // new IP (DHCP)? look for the same PC by id
            let found = discover(Duration::from_millis(1200)).unwrap_or_default();
            let Some((a, ip)) = found.into_iter().find(|(a, _)| a.id == h.id) else { return Err(e) };
            let e2 = hs.hosts.iter_mut().find(|x| x.id == h.id).unwrap();
            e2.addr = ip.to_string();
            e2.port = a.port;
            save(&hs)?;
            eprintln!("ncmd: '{}' moved to {ip}", h.name);
            connect(&ip.to_string(), a.port)?
        }
    };
    let h = hs.hosts.iter().find(|x| x.id == h.id).cloned().unwrap();
    Ok(run_on(stream, &h, args, stdin, false)?.code)
}

// ------------------------------------------------------------------ local commands

fn cmd_discover() -> Result<i32> {
    let found = discover(Duration::from_millis(1500))?;
    if found.is_empty() {
        println!("No PCs answered.");
        println!("  • On the Windows PC: `ncmd remote on` (and `ncmd remote status` should say listening).");
        println!("  • A firewall on this PC may drop the replies: e.g. `sudo ufw allow 47801/udp`.");
        println!("  • You can still log in by address: `ncmd login 192.168.1.50`.");
        return Ok(1);
    }
    let hs = load();
    for (a, ip) in found {
        let mark = if hs.hosts.iter().any(|h| h.id == a.id) { "logged in" } else { "" };
        println!("{:<20} {:<16} ncmd {:<8} login: {:<16} {mark}", a.name, ip, a.version, a.auth.join("/"));
    }
    Ok(0)
}

enum Cred {
    Ask,
    Password(String),
    Key(String),
}

fn cmd_login(target: &str, cred: Cred) -> Result<i32> {
    // a saved name, a discovered name, or an address
    let (addr, port) = if let Some(h) = load().find(target) {
        (h.addr.clone(), h.port)
    } else if target.parse::<IpAddr>().is_ok() || target.contains('.') || target.contains(':') {
        match target.rsplit_once(':').and_then(|(a, p)| p.parse::<u16>().ok().map(|p| (a.to_string(), p))) {
            Some(x) => x,
            None => (target.to_string(), proto::TCP_PORT),
        }
    } else {
        let found = discover(Duration::from_millis(1500))?;
        let (a, ip) = found
            .into_iter()
            .find(|(a, _)| a.name.eq_ignore_ascii_case(target) || a.id == target)
            .with_context(|| format!("no PC named '{target}' answered (try `ncmd discover`, or log in by IP address)"))?;
        (ip.to_string(), a.port)
    };
    let stream = connect(&addr, port)?;
    let (_, hello) = proto::client_hello(stream.try_clone()?).map_err(handshake_hint)?;
    drop(stream);
    let (auth, secret) = match cred {
        Cred::Key(k) => {
            if !hello.auth.iter().any(|a| a == "key") {
                bail!("'{}' has no shared key set up (on Windows: `ncmd remote key`)", hello.name);
            }
            ("key", proto::key_from_text(&k)?)
        }
        Cred::Ask | Cred::Password(_) => {
            if !hello.auth.iter().any(|a| a == "password") {
                bail!("'{}' only accepts a shared key: `ncmd login {target} --key ncmd-…`", hello.name);
            }
            let pw = match cred {
                Cred::Password(p) => p,
                _ => rpassword::prompt_password(format!("Password for {}: ", hello.name))?,
            };
            ("password", proto::password_secret(&pw, &hello.salt)?)
        }
    };
    let host = Host { id: hello.id.clone(), name: hello.name.clone(), addr, port, auth: auth.into(), secret: proto::to_hex(&secret) };
    // prove it works before saving
    let check = run_on(connect(&host.addr, host.port)?, &host, vec!["--version".into()], None, true).map_err(|e| {
        if e.to_string().contains("rejected the login") {
            anyhow::anyhow!("wrong {} for '{}' (5 wrong tries lock this computer out for a minute)", if auth == "key" { "key" } else { "password" }, host.name)
        } else {
            e
        }
    })?;
    if check.code != 0 {
        bail!("'{}' answered, but ncmd failed there (exit {})", host.name, check.code);
    }
    let mut hs = load();
    hs.hosts.retain(|h| h.id != host.id);
    let first = hs.hosts.is_empty();
    if first || hs.default.is_none() {
        hs.default = Some(host.id.clone());
    }
    println!("logged in to '{}' ({}){}", host.name, host.addr, if first { " — it's your default PC" } else { "" });
    hs.hosts.push(host);
    save(&hs)?;
    Ok(0)
}

fn cmd_hosts() -> Result<i32> {
    let hs = load();
    if hs.hosts.is_empty() {
        println!("Not logged in to any PC. `ncmd discover`, then `ncmd login <pc>`.");
        return Ok(0);
    }
    for h in &hs.hosts {
        let d = if hs.default.as_deref() == Some(h.id.as_str()) { "*" } else { " " };
        println!("{d} {:<20} {:<16} by {}", h.name, h.addr, h.auth);
    }
    Ok(0)
}

fn cmd_default(t: &str) -> Result<i32> {
    let mut hs = load();
    let id = hs.find(t).map(|h| h.id.clone()).with_context(|| format!("not logged in to '{t}'"))?;
    hs.default = Some(id);
    save(&hs)?;
    println!("default PC: {t}");
    Ok(0)
}

fn cmd_logout(t: &str) -> Result<i32> {
    let mut hs = load();
    let id = hs.find(t).map(|h| h.id.clone()).with_context(|| format!("not logged in to '{t}'"))?;
    hs.hosts.retain(|h| h.id != id);
    if hs.default.as_deref() == Some(id.as_str()) {
        hs.default = hs.hosts.first().map(|h| h.id.clone());
    }
    save(&hs)?;
    println!("logged out of '{t}'");
    Ok(0)
}

fn real_main() -> Result<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = |i: usize| args.get(i).map(String::as_str);
    match a(0) {
        None | Some("-h") | Some("--linux-help") => {
            println!("{USAGE}");
            Ok(0)
        }
        Some("--client-version") => {
            println!("ncmd for Linux {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Some("discover") => cmd_discover(),
        Some("login") => {
            let t = a(1).context("ncmd login <pc|ip> [--key ncmd-…]")?;
            let cred = match (a(2), a(3)) {
                (Some("--key"), Some(k)) => Cred::Key(k.to_string()),
                (Some("--key"), None) => Cred::Key(rpassword::prompt_password("Shared key: ")?),
                // for scripts; note it ends up in shell history
                (Some("--password"), Some(p)) => Cred::Password(p.to_string()),
                (None, _) => Cred::Ask,
                (Some(x), _) => bail!("unexpected '{x}' (use --key <key> or --password <password>)"),
            };
            cmd_login(t, cred)
        }
        Some("logout") => cmd_logout(a(1).context("ncmd logout <pc>")?),
        Some("hosts") => cmd_hosts(),
        Some("default") => match a(1) {
            Some(t) => cmd_default(t),
            None => cmd_hosts(),
        },
        Some(t) if t.starts_with('@') => {
            if args.len() < 2 {
                bail!("ncmd {t} <command…>");
            }
            run(Some(&t[1..]), args[1..].to_vec())
        }
        Some(_) => run(None, args),
    }
}

fn main() -> ExitCode {
    match real_main() {
        Ok(c) => ExitCode::from(c.clamp(0, 255) as u8),
        Err(e) => {
            eprintln!("ncmd: {e:#}");
            ExitCode::from(1)
        }
    }
}
