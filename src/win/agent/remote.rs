//! LAN remote control (no SSH): `ncmd remote on --password …` makes the desktop agent accept
//! commands from the native Linux `ncmd` (and answer its discovery broadcasts).
//! Protocol and crypto: crates/proto. Settings: %APPDATA%\ncmd\remote.json (readable by this user
//! and admins only); secrets are DPAPI-encrypted bound to this machine. (Per-user DPAPI can't be
//! used: an SSH login with a key never unlocks it, so `ncmd remote …` over SSH would fail.)

use std::collections::HashMap;
use std::net::{IpAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ncmd_proto as proto;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::*;
use windows::core::PCWSTR;

#[derive(Serialize, Deserialize, Default)]
struct Config {
    enabled: bool,
    id: String,
    name: Option<String>,
    salt: String,
    /// DPAPI-protected secrets (hex)
    password: Option<String>,
    key: Option<String>,
}

fn path() -> Result<PathBuf> {
    Ok(std::env::var_os("APPDATA").map(PathBuf::from).context("%APPDATA% not set")?.join("ncmd").join("remote.json"))
}

fn load() -> Config {
    let mut c: Config = path().ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if c.id.is_empty() {
        c.id = proto::to_hex(&proto::random_bytes::<8>());
    }
    if c.salt.is_empty() {
        c.salt = proto::to_hex(&proto::random_bytes::<16>());
    }
    c
}

fn save(c: &Config) -> Result<()> {
    let p = path()?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(&p, serde_json::to_string_pretty(c)?).with_context(|| format!("write {}", p.display()))
}

// ------------------------------------------------------------------ DPAPI

fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    unsafe {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB::default();
        // extra entropy: the file only decrypts on this machine AND with this tag
        let tag = b"ncmd remote secret v1";
        let ent = CRYPT_INTEGER_BLOB { cbData: tag.len() as u32, pbData: tag.as_ptr() as *mut u8 };
        if protect {
            CryptProtectData(&input, PCWSTR::null(), Some(&ent), None, None, CRYPTPROTECT_UI_FORBIDDEN | CRYPTPROTECT_LOCAL_MACHINE, &mut out)?;
        } else {
            CryptUnprotectData(&input, None, Some(&ent), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)?;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        Ok(v)
    }
}

fn seal(s: &proto::Secret) -> Result<String> {
    Ok(proto::to_hex(&dpapi(s, true)?))
}

fn unseal(h: &str) -> Option<proto::Secret> {
    dpapi(&proto::from_hex(h).ok()?, false).ok()?.try_into().ok()
}

fn display_name(c: &Config) -> String {
    c.name.clone().unwrap_or_else(|| std::env::var("COMPUTERNAME").unwrap_or_else(|_| "windows-pc".into()))
}

fn identity(c: &Config) -> proto::ServerIdentity {
    proto::ServerIdentity {
        id: c.id.clone(),
        name: display_name(c),
        version: env!("CARGO_PKG_VERSION").into(),
        salt: c.salt.clone(),
        password: c.password.as_deref().and_then(unseal),
        key: c.key.as_deref().and_then(unseal),
    }
}

// ------------------------------------------------------------------ firewall

const RULE_TCP: &str = "ncmd remote (TCP 47800)";
const RULE_UDP: &str = "ncmd remote discovery (UDP 47801)";

fn netsh(args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("netsh")
        .args(args)
        .creation_flags(0x0800_0000)
        .output()
        .is_ok_and(|o| o.status.success())
}

fn firewall_present() -> bool {
    netsh(&["advfirewall", "firewall", "show", "rule", &format!("name={RULE_TCP}")])
}

/// Inbound allow rules for the local subnet only. Needs elevation. Without them Windows would pop
/// up "allow access?" the first time the agent listens.
fn firewall(on: bool) -> Result<()> {
    if !crate::util::is_elevated() {
        bail!("firewall rules need an elevated terminal (or SSH as an admin)");
    }
    for r in [RULE_TCP, RULE_UDP] {
        netsh(&["advfirewall", "firewall", "delete", "rule", &format!("name={r}")]);
    }
    if on {
        let tcp = proto::TCP_PORT.to_string();
        let udp = proto::UDP_PORT.to_string();
        let ok = netsh(&["advfirewall", "firewall", "add", "rule", &format!("name={RULE_TCP}"), "dir=in", "action=allow", "protocol=TCP", &format!("localport={tcp}"), "remoteip=localsubnet", "profile=any"])
            && netsh(&["advfirewall", "firewall", "add", "rule", &format!("name={RULE_UDP}"), "dir=in", "action=allow", "protocol=UDP", &format!("localport={udp}"), "remoteip=localsubnet", "profile=any"]);
        if !ok {
            bail!("netsh could not add the firewall rules");
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ CLI

fn read_secret(prompt: &str) -> Result<String> {
    let p = crate::util::read_password(prompt)?;
    if p.chars().count() < 6 {
        bail!("use at least 6 characters");
    }
    Ok(p)
}

/// Apply changed settings: the agent restarts so its listeners pick them up.
fn reload_agent() -> String {
    let exe = crate::install::installed_exe().map_or_else(|| std::env::current_exe().unwrap_or_default(), |p| p);
    if crate::agent::restart_from(&crate::install::stable_path(&exe)) {
        "agent restarted with the new settings".into()
    } else {
        "the agent isn't running — start it with `ncmd agent start` (remote control needs it)".into()
    }
}

pub fn on(password: Option<String>, name: Option<String>) -> Result<()> {
    let mut c = load();
    if let Some(n) = name {
        c.name = Some(n);
    }
    if let Some(p) = password {
        if p.chars().count() < 6 {
            bail!("use a password of at least 6 characters");
        }
        c.password = Some(seal(&proto::password_secret(&p, &c.salt)?)?);
    } else if c.password.is_none() && c.key.is_none() {
        let p = read_secret("Password for remote control: ")?;
        c.password = Some(seal(&proto::password_secret(&p, &c.salt)?)?);
    }
    c.enabled = true;
    save(&c)?;
    println!("remote      on: '{}' accepts commands from the LAN (port {})", display_name(&c), proto::TCP_PORT);
    match firewall(true) {
        Ok(()) => println!("firewall    allowed from the local subnet only"),
        Err(e) => println!("firewall    NOT set up: {e:#} — run `ncmd remote on` elevated once"),
    }
    println!("agent       {}", reload_agent());
    println!("\nOn Linux:   ncmd discover   then   ncmd login {}", display_name(&c));
    Ok(())
}

pub fn off() -> Result<()> {
    let mut c = load();
    c.enabled = false;
    save(&c)?;
    println!("remote      off");
    match firewall(false) {
        Ok(()) => println!("firewall    rules removed"),
        Err(_) => println!("firewall    rules left in place (remove them from an elevated terminal: `ncmd remote off`)"),
    }
    println!("agent       {}", reload_agent());
    Ok(())
}

/// Set / change / clear the password.
pub fn password(new: Option<String>, clear: bool) -> Result<()> {
    let mut c = load();
    if clear {
        c.password = None;
        println!("password login disabled");
    } else {
        let p = match new {
            Some(p) => p,
            None => read_secret("New password for remote control: ")?,
        };
        if p.chars().count() < 6 {
            bail!("use at least 6 characters");
        }
        // a new salt invalidates everything derived from the old password
        c.salt = proto::to_hex(&proto::random_bytes::<16>());
        c.password = Some(seal(&proto::password_secret(&p, &c.salt)?)?);
        println!("password set — Linux machines need `ncmd login {}` again", display_name(&c));
    }
    save(&c)?;
    if c.enabled {
        println!("{}", reload_agent());
    }
    Ok(())
}

/// Generate a new shared key (printed once), or remove it.
pub fn key(clear: bool) -> Result<()> {
    let mut c = load();
    if clear {
        c.key = None;
        save(&c)?;
        println!("shared-key login disabled");
    } else {
        let k: proto::Secret = proto::random_bytes();
        c.key = Some(seal(&k)?);
        save(&c)?;
        println!("{}", proto::key_to_text(&k));
        eprintln!("\nShared key for '{}' — shown only now. On Linux:", display_name(&c));
        eprintln!("  ncmd login {} --key {}", display_name(&c), proto::key_to_text(&k));
        if !c.enabled {
            eprintln!("Remote control is off: `ncmd remote on` to enable it.");
        }
    }
    if c.enabled {
        eprintln!("{}", reload_agent());
    }
    Ok(())
}

#[derive(Serialize)]
pub struct Status {
    pub enabled: bool,
    pub name: String,
    pub id: String,
    pub port: u16,
    pub auth: Vec<String>,
    pub firewall: bool,
    pub listening: bool,
}

pub fn status() -> Status {
    let c = load();
    let id = identity(&c);
    let listening = TcpStream::connect_timeout(&(std::net::Ipv4Addr::LOCALHOST, proto::TCP_PORT).into(), Duration::from_millis(500)).is_ok();
    Status {
        enabled: c.enabled,
        name: id.name.clone(),
        id: c.id.clone(),
        port: proto::TCP_PORT,
        auth: id.announce(proto::TCP_PORT).auth,
        firewall: firewall_present(),
        listening,
    }
}

pub fn set_name(name: &str) -> Result<()> {
    let mut c = load();
    c.name = Some(name.to_string());
    save(&c)?;
    println!("name set to '{name}'");
    if c.enabled {
        println!("{}", reload_agent());
    }
    Ok(())
}

// ------------------------------------------------------------------ agent side

struct NetSink(proto::Sender<TcpStream>);
impl crate::agent::FrameSink for NetSink {
    fn frame(&mut self, kind: u8, data: &[u8]) -> std::io::Result<()> {
        self.0.frame(kind, data).map_err(std::io::Error::other)
    }
}

/// Failed logins per address: 5 within a minute locks that address out for the rest of the minute.
static FAILS: Mutex<Option<HashMap<IpAddr, Vec<Instant>>>> = Mutex::new(None);

fn locked_out(ip: IpAddr) -> bool {
    let mut g = FAILS.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    let v = m.entry(ip).or_default();
    v.retain(|t| t.elapsed() < Duration::from_secs(60));
    v.len() >= 5
}

fn note_failure(ip: IpAddr) {
    FAILS.lock().unwrap().get_or_insert_with(HashMap::new).entry(ip).or_default().push(Instant::now());
}

/// Called by the agent at start: listen on the LAN if remote control is enabled.
pub fn start_listeners() {
    let c = load();
    if !c.enabled {
        return;
    }
    let me = Arc::new(identity(&c));
    if me.password.is_none() && me.key.is_none() {
        warn!("remote: enabled but no password or key could be read; not listening");
        return;
    }
    let ann = serde_json::to_vec(&me.announce(proto::TCP_PORT)).unwrap_or_default();
    std::thread::spawn(move || match UdpSocket::bind(("0.0.0.0", proto::UDP_PORT)) {
        Ok(sock) => {
            let mut buf = [0u8; 64];
            while let Ok((n, from)) = sock.recv_from(&mut buf) {
                if &buf[..n] == proto::DISCOVER {
                    debug!("remote: discovery from {from}");
                    let _ = sock.send_to(&ann, from);
                }
            }
        }
        Err(e) => warn!("remote: discovery port {} unavailable: {e}", proto::UDP_PORT),
    });
    let me2 = me.clone();
    std::thread::spawn(move || {
        let l = match TcpListener::bind(("0.0.0.0", proto::TCP_PORT)) {
            Ok(l) => l,
            Err(e) => {
                error!("remote: can't listen on port {}: {e} (another user's agent?)", proto::TCP_PORT);
                return;
            }
        };
        info!("remote: listening on port {} as '{}'", proto::TCP_PORT, me2.name);
        for s in l.incoming().flatten() {
            let me = me2.clone();
            std::thread::spawn(move || {
                let ip = s.peer_addr().map(|a| a.ip()).unwrap_or(IpAddr::from([0, 0, 0, 0]));
                if let Err(e) = serve_conn(s, &me, ip) {
                    warn!("remote: {ip}: {e:#}");
                }
            });
        }
    });
}

fn serve_conn(s: TcpStream, me: &proto::ServerIdentity, ip: IpAddr) -> Result<()> {
    if locked_out(ip) {
        warn!("remote: {ip} is locked out after repeated failed logins");
        return Ok(());
    }
    let r = s.try_clone()?;
    r.set_read_timeout(Some(Duration::from_secs(15)))?; // only for the handshake
    let (mut rx, tx, req) = match proto::server_handshake(r, s.try_clone()?, me) {
        Ok(x) => x,
        // a client that only read our hello (e.g. `ncmd login` looking up the salt) isn't a failed login
        Err(e) if e.to_string().contains("closed during handshake") => {
            debug!("remote: {ip} hung up after the hello");
            return Ok(());
        }
        Err(e) => {
            note_failure(ip);
            warn!("remote: login from {ip} failed: {e:#}");
            std::thread::sleep(Duration::from_secs(1));
            return Ok(());
        }
    };
    // the handshake timeout must not apply to the session: clear it on the copy that reads
    // (on Windows each socket handle keeps its own timeout)
    s.set_read_timeout(None)?;
    rx.get_ref().set_read_timeout(None)?;
    if let Some(size) = req.pty {
        info!("remote: {ip} opens an interactive shell");
        let tx = Arc::new(Mutex::new(tx));
        let code = crate::agent::pty::run(size, rx, tx.clone())?;
        tx.lock().unwrap().frame(proto::EXIT, &code.to_le_bytes())?;
        return Ok(());
    }
    info!("remote: {ip} runs {:?}", req.args);
    let gone = Arc::new(AtomicBool::new(false));
    // the client sends nothing more; a read returning means it hung up (Ctrl+C) -> stop the command
    {
        let gone = gone.clone();
        std::thread::spawn(move || {
            let _ = rx.recv();
            gone.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }
    let sink: crate::agent::Sink = Arc::new(Mutex::new(NetSink(tx)));
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let exe = std::env::current_exe()?;
    if let Some(code) = crate::agent::run_command(&exe, &req.args, home.as_deref(), req.stdin, sink.clone(), gone)? {
        sink.lock().unwrap().frame(proto::EXIT, &code.to_le_bytes())?;
    }
    Ok(())
}
