//! ncmd LAN client — shared by the Linux `ncmd` and Windows `ncmd.exe`:
//! discover PCs, log in (password or shared key), run commands on them; plus self-update from
//! GitHub releases.

use std::io::{IsTerminal, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ncmd_proto as proto;
use serde::{Deserialize, Serialize};

pub mod wake;
pub mod xfer;

pub use proto::TCP_PORT;

// ------------------------------------------------------------------ saved hosts

#[derive(Serialize, Deserialize, Clone)]
pub struct Host {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub port: u16,
    /// "password" or "key"
    pub auth: String,
    /// derived secret (hex); the password itself is never stored
    secret: String,
    /// Network card address, learned when connecting (for `ncmd wake`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    /// Its ncmd version, as of the last connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Hosts {
    pub default: Option<String>,
    pub hosts: Vec<Host>,
}

/// ~/.config/ncmd (Linux) or %APPDATA%\ncmd (Windows)
pub fn config_dir() -> Result<PathBuf> {
    if cfg!(windows) {
        return Ok(std::env::var_os("APPDATA").map(PathBuf::from).context("%APPDATA% not set")?.join("ncmd"));
    }
    // XDG spec: an empty or relative XDG_CONFIG_HOME is ignored
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .context("$HOME not set")?;
    Ok(base.join("ncmd"))
}

fn hosts_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("hosts.json"))
}

fn load() -> Hosts {
    hosts_path().ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save(h: &Hosts) -> Result<()> {
    let p = hosts_path()?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    let data = serde_json::to_string_pretty(h)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&p)?;
        f.write_all(data.as_bytes())?;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    std::fs::write(&p, data)?; // %APPDATA% is private to the user
    Ok(())
}

impl Hosts {
    fn find(&self, q: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.name.eq_ignore_ascii_case(q) || h.id == q || h.addr == q)
    }
}

// ------------------------------------------------------------------ discovery

/// Broadcast addresses of every IPv4 interface (plus the global one).
pub(crate) fn broadcast_targets() -> Vec<Ipv4Addr> {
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

pub fn discover(timeout: Duration) -> Result<Vec<(proto::Announce, IpAddr)>> {
    // Reply port = 47801 when free, so a host firewall can allow it by port
    // (e.g. `sudo ufw allow 47801/udp`); replies to broadcasts aren't "related" traffic.
    // On Windows the local agent may own 47801: use any port there.
    let sock = if cfg!(windows) {
        UdpSocket::bind(("0.0.0.0", 0))?
    } else {
        UdpSocket::bind(("0.0.0.0", proto::UDP_PORT)).or_else(|_| UdpSocket::bind(("0.0.0.0", 0)))?
    };
    sock.set_broadcast(true)?;
    let targets = broadcast_targets();
    let ask = || {
        for b in &targets {
            let _ = sock.send_to(proto::DISCOVER, (*b, proto::UDP_PORT));
        }
        // our own PC answers on loopback, not on the broadcast
        let _ = sock.send_to(proto::DISCOVER, (Ipv4Addr::LOCALHOST, proto::UDP_PORT));
    };
    // single packets get lost (1 in 8 on a busy PC): ask a few times, answers are deduplicated
    ask();
    let mut asked = Instant::now();
    let deadline = Instant::now() + timeout;
    let mut found: Vec<(proto::Announce, IpAddr)> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        if asked.elapsed() >= Duration::from_millis(300) {
            ask();
            asked = Instant::now();
        }
        sock.set_read_timeout(Some(left.min(Duration::from_millis(100))))?;
        match sock.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Ok(a) = serde_json::from_slice::<proto::Announce>(&buf[..n])
                    && a.proto == proto::PROTO
                {
                    // prefer a LAN address over 127.0.0.1 for the same PC
                    if let Some(e) = found.iter_mut().find(|(x, _)| x.id == a.id) {
                        if e.1.is_loopback() {
                            e.1 = from.ip();
                        }
                    } else {
                        found.push((a, from.ip()));
                    }
                }
            }
            // Windows reports an ICMP "port unreachable" (e.g. our loopback probe when this PC
            // isn't listening) as a reset on the next read: not the end of the replies
            Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(_) => break,
        }
    }
    found.sort_by(|a, b| a.0.name.to_lowercase().cmp(&b.0.name.to_lowercase()));
    Ok(found)
}

// ------------------------------------------------------------------ connecting

fn connect(addr: &str, port: u16) -> Result<TcpStream> {
    let sa: SocketAddr = (addr, port).to_socket_addrs()?.next().with_context(|| format!("can't resolve {addr}"))?;
    let s = TcpStream::connect_timeout(&sa, Duration::from_secs(3))
        .with_context(|| format!("can't reach {sa} (is the PC on, `ncmd remote on`, agent running?)"))?;
    s.set_nodelay(true)?;
    Ok(s)
}

/// The agent closes without a hello when this address is locked out after failed logins.
fn handshake_hint(e: anyhow::Error) -> anyhow::Error {
    if e.to_string().contains("closed during handshake") {
        anyhow::anyhow!("the PC refused the connection — too many failed logins from this computer? wait a minute and try again")
    } else {
        e
    }
}

/// One request: stream output to our stdout/stderr, return the exit code.
fn run_on(stream: TcpStream, h: &Host, args: Vec<String>, stdin: Option<String>, quiet: bool) -> Result<i32> {
    let (r, hello) = proto::client_hello(stream.try_clone()?).map_err(handshake_hint)?;
    note_version(&h.id, &hello.version);
    if hello.id != h.id {
        bail!("a different PC ('{}') answered at {} — run `ncmd discover`", hello.name, h.addr);
    }
    let secret: proto::Secret = proto::from_hex(&h.secret)?.try_into().map_err(|_| anyhow::anyhow!("corrupt saved secret; `ncmd login {}` again", h.name))?;
    let (mut rx, _tx) = proto::client_finish(r, stream, &hello, &h.auth, &secret, &proto::Request { args, stdin, ..Default::default() })?;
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
            Some(&proto::EXIT) if f.len() >= 5 => return Ok(i32::from_le_bytes(f[1..5].try_into()?)),
            Some(&proto::REFUSED) => bail!("{}", String::from_utf8_lossy(&f[1..])),
            _ => {}
        }
    }
}

/// Log in to `target` (or the default PC) and send `req`: the encrypted channel, ready to use.
/// Remember the version a PC reported.
fn note_version(id: &str, version: &str) {
    let mut hs = load();
    if let Some(h) = hs.hosts.iter_mut().find(|h| h.id == id)
        && h.version.as_deref() != Some(version)
    {
        h.version = Some(version.to_string());
        let _ = save(&hs);
    }
}

pub fn session(target: Option<&str>, req: &proto::Request) -> Result<(Host, proto::Receiver<TcpStream>, proto::Sender<TcpStream>)> {
    let (h, stream) = open(target)?;
    let (r, hello) = proto::client_hello(stream.try_clone()?).map_err(handshake_hint)?;
    note_version(&h.id, &hello.version);
    if hello.id != h.id {
        bail!("a different PC ('{}') answered at {} — run `ncmd discover`", hello.name, h.addr);
    }
    let secret: proto::Secret = proto::from_hex(&h.secret)?.try_into().map_err(|_| anyhow::anyhow!("corrupt saved secret; `ncmd login {}` again", h.name))?;
    let (rx, tx) = proto::client_finish(r, stream, &hello, &h.auth, &secret, req)?;
    Ok((h, rx, tx))
}

/// Commands that need a secret typed by the user each time (`unlock`): asked here, where the user
/// is typing (hidden), or read as one line when piped. Sent on as the command's stdin, so it is
/// never part of the command line or a log.
pub fn secret_for(args: &[String], whose: &str) -> Result<Option<String>> {
    // the command word, after global flags (`-v unlock`)
    if args.iter().find(|a| !a.starts_with('-')).map(String::as_str) != Some("unlock") {
        return Ok(None);
    }
    let pw = if std::io::stdin().is_terminal() {
        rpassword::prompt_password(format!("Password to unlock {whose}: "))?
    } else {
        let mut l = String::new();
        std::io::BufRead::read_line(&mut std::io::stdin().lock(), &mut l)?;
        l.trim_end_matches(['\r', '\n']).to_string()
    };
    if pw.is_empty() {
        bail!("no password given");
    }
    Ok(Some(pw))
}

/// Run `args` on `target` (a saved name/id/address) or the default PC. Returns the remote exit code.
/// `root` (alone) opens an interactive shell instead.
pub fn run(target: Option<&str>, args: Vec<String>) -> Result<i32> {
    if args.len() == 1 && args[0] == "root" {
        return root(target);
    }
    let secret = secret_for(&args, target.unwrap_or("your default PC"))?;
    let stdin = if secret.is_some() {
        secret
    } else if args.iter().any(|a| a == "-") && !std::io::stdin().is_terminal() {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Some(s)
    } else {
        None
    };
    let (h, stream) = open(target)?;
    run_on(stream, &h, args, stdin, false)
}

/// Resolve `target` (or the default PC) and connect; finds a PC again by id after an IP change.
fn open(target: Option<&str>) -> Result<(Host, TcpStream)> {
    let mut hs = load();
    let h = match target {
        Some(t) => hs.find(t).cloned().with_context(|| format!("not logged in to '{t}' — `ncmd login {t}` first (`ncmd hosts` lists yours)"))?,
        None => {
            let d = hs.default.clone().context("no PC yet — `ncmd discover`, then `ncmd login <pc>`")?;
            hs.hosts.iter().find(|h| h.id == d).cloned().context("default PC not found — `ncmd default <pc>`")?
        }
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
    // remember its network card for `ncmd wake` (from the ARP table, now that we've talked to it)
    if let Ok(peer) = stream.peer_addr()
        && let Some(mac) = wake::mac_of(peer.ip())
        && let Some(e) = hs.hosts.iter_mut().find(|x| x.id == h.id)
        && e.mac.as_deref() != Some(mac.as_str())
    {
        e.mac = Some(mac);
        let _ = save(&hs);
    }
    let h = hs.hosts.iter().find(|x| x.id == h.id).cloned().unwrap();
    Ok((h, stream))
}

/// The saved PC for a name / id (or the default PC).
pub fn find_host(target: Option<&str>) -> Option<Host> {
    let hs = load();
    match target {
        Some(t) => hs.find(t).cloned(),
        None => hs.default.as_ref().and_then(|d| hs.hosts.iter().find(|h| &h.id == d).cloned()),
    }
}

/// Run `args` on every PC you're logged in to at once; output grouped per PC.
pub fn run_all(args: Vec<String>) -> Result<i32> {
    let hosts = load().hosts;
    if hosts.is_empty() {
        bail!("no PCs yet — `ncmd discover`, then `ncmd login <pc>`");
    }
    let stdin = match secret_for(&args, "every PC")? {
        Some(s) => Some(s),
        None if args.iter().any(|a| a == "-") && !std::io::stdin().is_terminal() => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            Some(s)
        }
        None => None,
    };
    let (txc, rxc) = std::sync::mpsc::channel();
    for h in hosts {
        let (args, stdin, txc) = (args.clone(), stdin.clone(), txc.clone());
        std::thread::spawn(move || {
            let r = collect(&h.id, args, stdin);
            let _ = txc.send((h.name, r));
        });
    }
    drop(txc);
    let mut worst = 0;
    let color = std::io::stdout().is_terminal();
    // print each PC's result as it finishes
    for (name, r) in rxc {
        let head = if color { format!("\x1b[1m── {name}\x1b[0m") } else { format!("── {name}") };
        match r {
            Ok((code, out, err)) => {
                println!("{head}{}", if code != 0 { format!("  (exit {code})") } else { String::new() });
                std::io::stdout().write_all(&out)?;
                std::io::stderr().write_all(&err)?;
                if code != 0 && worst == 0 {
                    worst = code;
                }
            }
            Err(e) => {
                println!("{head}  (unreachable)");
                eprintln!("ncmd: {e:#}");
                worst = 1;
            }
        }
        std::io::stdout().flush()?;
    }
    Ok(worst)
}

/// Run a long command on a PC and hand each line of its output to `f` until it ends.
pub fn stream_lines(target: &str, args: Vec<String>, f: &mut dyn FnMut(&str)) -> Result<()> {
    let (_, mut rx, _tx) = session(Some(target), &proto::Request { args, ..Default::default() })?;
    let mut buf = Vec::new();
    loop {
        let fr = rx.recv()?;
        match fr.first() {
            Some(&proto::OUT) => {
                buf.extend_from_slice(&fr[1..]);
                while let Some(i) = buf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=i).collect();
                    f(String::from_utf8_lossy(&line).trim_end());
                }
            }
            Some(&proto::EXIT) => return Ok(()),
            Some(&proto::REFUSED) => bail!("{}", String::from_utf8_lossy(&fr[1..])),
            _ => {}
        }
    }
}

/// Run a command on one PC and collect (exit code, stdout, stderr).
pub fn collect(target: &str, args: Vec<String>, stdin: Option<String>) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let (_, mut rx, _tx) = session(Some(target), &proto::Request { args, stdin, ..Default::default() })?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    loop {
        let f = rx.recv()?;
        match f.first() {
            Some(&proto::OUT) => out.extend_from_slice(&f[1..]),
            Some(&proto::ERR) => err.extend_from_slice(&f[1..]),
            Some(&proto::EXIT) if f.len() >= 5 => return Ok((i32::from_le_bytes(f[1..5].try_into()?), out, err)),
            Some(&proto::REFUSED) => bail!("{}", String::from_utf8_lossy(&f[1..])),
            _ => {}
        }
    }
}

// ------------------------------------------------------------------ interactive shell

/// `ncmd root`: an interactive shell on the PC, like SSH. Leave with `exit`.
pub fn root(target: Option<&str>) -> Result<i32> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("`ncmd root` needs a terminal (for one command use: ncmd shell \"<command>\")");
    }
    let (h, stream) = open(target)?;
    let (r, hello) = proto::client_hello(stream.try_clone()?).map_err(handshake_hint)?;
    if hello.id != h.id {
        bail!("a different PC ('{}') answered at {} — run `ncmd discover`", hello.name, h.addr);
    }
    let secret: proto::Secret = proto::from_hex(&h.secret)?.try_into().map_err(|_| anyhow::anyhow!("corrupt saved secret; `ncmd login {}` again", h.name))?;
    let size = term::size();
    let (mut rx, tx) = proto::client_finish(r, stream, &hello, &h.auth, &secret, &proto::Request { pty: Some(size), ..Default::default() })?;
    eprintln!("ncmd: connected to {} — type `exit` to leave\r", h.name);
    let raw = term::Raw::enable()?;
    let tx = std::sync::Arc::new(std::sync::Mutex::new(tx));
    // keystrokes -> PC
    let ktx = tx.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut input = std::io::stdin();
        loop {
            match input.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ktx.lock().unwrap().frame(proto::IN, &buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
    });
    // window size changes -> PC
    let rtx = tx.clone();
    std::thread::spawn(move || {
        let mut last = size;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let now = term::size();
            if now != last {
                last = now;
                if rtx.lock().unwrap().frame(proto::RESIZE, &now.to_bytes()).is_err() {
                    break;
                }
            }
        }
    });
    let mut out = std::io::stdout();
    let code = loop {
        let f = match rx.recv() {
            Ok(f) => f,
            Err(e) => {
                drop(raw);
                bail!("connection to {} lost: {e:#}", h.name);
            }
        };
        match f.first() {
            Some(&proto::OUT) => {
                out.write_all(&f[1..])?;
                out.flush()?;
            }
            Some(&proto::EXIT) if f.len() >= 5 => break i32::from_le_bytes(f[1..5].try_into()?),
            _ => {}
        }
    };
    drop(raw);
    eprintln!("\nncmd: disconnected from {}", h.name);
    Ok(code)
}

/// Terminal raw mode + size, restored when the guard drops.
#[cfg(unix)]
mod term {
    pub struct Raw(libc::termios);
    impl Raw {
        pub fn enable() -> anyhow::Result<Raw> {
            unsafe {
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(0, &mut t) != 0 {
                    anyhow::bail!("not a terminal");
                }
                let saved = t;
                libc::cfmakeraw(&mut t);
                libc::tcsetattr(0, libc::TCSANOW, &t);
                Ok(Raw(saved))
            }
        }
    }
    impl Drop for Raw {
        fn drop(&mut self) {
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &self.0);
            }
        }
    }
    pub fn size() -> ncmd_proto::PtySize {
        unsafe {
            let mut w: libc::winsize = std::mem::zeroed();
            if libc::ioctl(1, libc::TIOCGWINSZ, &mut w) == 0 && w.ws_col > 0 {
                return ncmd_proto::PtySize { cols: w.ws_col, rows: w.ws_row };
            }
        }
        ncmd_proto::PtySize { cols: 120, rows: 30 }
    }
}

#[cfg(windows)]
mod term {
    use windows::Win32::System::Console::*;
    pub struct Raw {
        modes: Vec<(windows::Win32::Foundation::HANDLE, CONSOLE_MODE)>,
    }
    impl Raw {
        pub fn enable() -> anyhow::Result<Raw> {
            let mut modes = Vec::new();
            unsafe {
                let inp = GetStdHandle(STD_INPUT_HANDLE)?;
                let out = GetStdHandle(STD_OUTPUT_HANDLE)?;
                let (mut mi, mut mo) = (CONSOLE_MODE::default(), CONSOLE_MODE::default());
                GetConsoleMode(inp, &mut mi)?;
                GetConsoleMode(out, &mut mo)?;
                modes.push((inp, mi));
                modes.push((out, mo));
                // keys arrive as VT sequences; Ctrl+C goes to the remote shell, not to us
                let _ = SetConsoleMode(inp, (mi & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT)) | ENABLE_VIRTUAL_TERMINAL_INPUT);
                let _ = SetConsoleMode(out, mo | ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN);
            }
            Ok(Raw { modes })
        }
    }
    impl Drop for Raw {
        fn drop(&mut self) {
            for (h, m) in &self.modes {
                unsafe {
                    let _ = SetConsoleMode(*h, *m);
                }
            }
        }
    }
    pub fn size() -> ncmd_proto::PtySize {
        unsafe {
            let mut i = CONSOLE_SCREEN_BUFFER_INFO::default();
            if let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE)
                && GetConsoleScreenBufferInfo(h, &mut i).is_ok()
            {
                let r = i.srWindow;
                return ncmd_proto::PtySize { cols: (r.Right - r.Left + 1) as u16, rows: (r.Bottom - r.Top + 1) as u16 };
            }
        }
        ncmd_proto::PtySize { cols: 120, rows: 30 }
    }
}

// ------------------------------------------------------------------ host management

pub fn cmd_discover() -> Result<i32> {
    let found = discover(Duration::from_millis(1500))?;
    if found.is_empty() {
        println!("No PCs answered.");
        println!("  • On the Windows PC: `ncmd remote on` (and `ncmd remote status` should say listening).");
        if cfg!(unix) {
            println!("  • A firewall on this PC may drop the replies: e.g. `sudo ufw allow 47801/udp`.");
        }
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

pub enum Cred {
    Ask,
    Password(String),
    Key(String),
}

pub fn cmd_login(target: &str, cred: Cred) -> Result<i32> {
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
                bail!("'{}' has no shared key set up (on that PC: `ncmd remote key`)", hello.name);
            }
            ("key", proto::key_from_text(&k)?)
        }
        c => {
            if !hello.auth.iter().any(|a| a == "password") {
                bail!("'{}' only accepts a shared key: `ncmd login {target} --key ncmd-…`", hello.name);
            }
            let pw = match c {
                Cred::Password(p) => p,
                _ => rpassword::prompt_password(format!("Password for {}: ", hello.name))?,
            };
            ("password", proto::password_secret(&pw, &hello.salt)?)
        }
    };
    let mac = addr.parse::<IpAddr>().ok().and_then(wake::mac_of);
    let host = Host { id: hello.id.clone(), name: hello.name.clone(), addr, port, auth: auth.into(), secret: proto::to_hex(&secret), mac, version: Some(hello.version.clone()) };
    // prove it works before saving
    let code = run_on(connect(&host.addr, host.port)?, &host, vec!["--version".into()], None, true).map_err(|e| {
        if e.to_string().contains("rejected the login") {
            anyhow::anyhow!("wrong {} for '{}' (5 wrong tries lock this computer out for a minute)", if auth == "key" { "key" } else { "password" }, host.name)
        } else {
            e
        }
    })?;
    if code != 0 {
        bail!("'{}' answered, but ncmd failed there (exit {code})", host.name);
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

#[derive(Serialize)]
pub struct HostInfo {
    pub name: String,
    pub addr: String,
    pub auth: String,
    pub default: bool,
    pub version: Option<String>,
}

pub fn host_list() -> Vec<HostInfo> {
    let hs = load();
    hs.hosts
        .iter()
        .map(|h| HostInfo { name: h.name.clone(), addr: h.addr.clone(), auth: h.auth.clone(), default: hs.default.as_deref() == Some(h.id.as_str()), version: h.version.clone() })
        .collect()
}

pub fn cmd_hosts() -> Result<i32> {
    let l = host_list();
    if l.is_empty() {
        println!("Not logged in to any PC. `ncmd discover`, then `ncmd login <pc>`.");
        return Ok(0);
    }
    let me = env!("CARGO_PKG_VERSION");
    for h in l {
        let v = h.version.as_deref().unwrap_or("?");
        let behind = h.version.as_deref().is_some_and(|v| newer(me, v));
        println!("{} {:<20} {:<16} by {:<9} ncmd {v}{}", if h.default { "*" } else { " " }, h.name, h.addr, h.auth, if behind { "  (older — `ncmd @all update` or `ncmd update --everywhere`)" } else { "" });
    }
    Ok(0)
}

/// Each saved PC's current version (asked fresh; None = didn't answer). Unauthenticated: only
/// the hello every ncmd sends.
pub fn pc_versions() -> Vec<(String, Option<String>)> {
    let hosts = load().hosts;
    let handles: Vec<_> = hosts
        .into_iter()
        .map(|h| {
            std::thread::spawn(move || {
                let v = (|| -> Option<String> {
                    let addr: SocketAddr = (h.addr.parse::<IpAddr>().ok()?, h.port).into();
                    let s = TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).ok()?;
                    s.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
                    let line = {
                        let mut r = std::io::BufReader::new(s);
                        let mut l = String::new();
                        std::io::BufRead::read_line(&mut r, &mut l).ok()?;
                        l
                    };
                    serde_json::from_str::<serde_json::Value>(&line).ok()?["version"].as_str().map(str::to_string)
                })();
                if let Some(v) = &v {
                    note_version(&h.id, v);
                }
                (h.name, v)
            })
        })
        .collect();
    handles.into_iter().filter_map(|t| t.join().ok()).collect()
}

/// `ncmd update` on one PC. Agents up to 1.0.6 on Windows can leave the connection hanging when they
/// restart on the new version, so stop waiting once the new version answers.
fn update_pc(h: &Host, newest: Option<&str>) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let before = pc_versions().into_iter().find(|(n, _)| *n == h.name).and_then(|x| x.1);
    let (tx, rx) = std::sync::mpsc::channel();
    let id = h.id.clone();
    std::thread::spawn(move || tx.send(collect(&id, vec!["update".into()], None)));
    let t = std::time::Instant::now();
    let mut seen = 0;
    loop {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(r) => return r,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => bail!("the connection closed"),
            Err(_) => {}
        }
        let now = pc_versions().into_iter().find(|(n, _)| *n == h.name).and_then(|x| x.1);
        if now.is_some() && now != before && now.as_deref() == newest {
            seen += 1;
        }
        // a few rounds more: it may still be finishing its other copies
        if seen >= 4 || t.elapsed() > Duration::from_secs(600) {
            bail!("the connection closed");
        }
    }
}

/// `ncmd update --everywhere`: every PC you're logged in to first (so this one never loses them),
/// then the caller updates itself. Returns lines to print.
pub fn update_pcs() -> Vec<String> {
    let mut out = Vec::new();
    let newest = latest(release_asset()).ok().map(|r| r.version);
    // what its agent really runs; it may be restarting right now
    let running = |name: &str| {
        let mut v = None;
        for _ in 0..8 {
            v = pc_versions().into_iter().find(|(n, _)| n == name).and_then(|x| x.1);
            if v.as_ref().is_some_and(|v| newest.as_ref().is_none_or(|n| !newer(n, v))) {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        v
    };
    for h in load().hosts {
        match update_pc(&h, newest.as_deref()) {
            // "done" isn't proof: ask which version answers now
            Ok((0, o, _)) => out.push(match (running(&h.name), &newest) {
                (Some(v), Some(n)) if newer(n, &v) => {
                    format!("✗ {}: still on ncmd {v} ({n} is out). It said: {}", h.name, String::from_utf8_lossy(&o).lines().last().unwrap_or("nothing").trim())
                }
                (Some(v), _) => format!("✓ {}: ncmd {v}", h.name),
                (None, _) => format!("? {}: updated, but it doesn't answer yet", h.name),
            }),
            Ok((_, o, e)) => {
                let msg = String::from_utf8_lossy(&e).trim().trim_start_matches("ncmd: ").to_string();
                out.push(format!("✗ {}: {}", h.name, if msg.is_empty() { String::from_utf8_lossy(&o).trim().to_string() } else { msg }));
            }
            // its agent restarted on the new version before answering: ask its version again
            Err(e) if format!("{e:#}").contains("closed") => {
                std::thread::sleep(Duration::from_secs(4));
                out.push(match running(&h.name) {
                    Some(v) if newest.as_ref().is_some_and(|n| newer(n, &v)) => format!("✗ {}: the connection dropped during the update and it's still on ncmd {v}", h.name),
                    Some(v) => format!("✓ {}: now ncmd {v}", h.name),
                    None => format!("? {}: the connection dropped during the update and it doesn't answer yet", h.name),
                });
            }
            Err(e) => out.push(format!("✗ {}: {e:#}", h.name)),
        }
    }
    out
}

pub fn cmd_default(t: &str) -> Result<i32> {
    let mut hs = load();
    let id = hs.find(t).map(|h| h.id.clone()).with_context(|| format!("not logged in to '{t}'"))?;
    hs.default = Some(id);
    save(&hs)?;
    println!("default PC: {t}");
    Ok(0)
}

pub fn cmd_logout(t: &str) -> Result<i32> {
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

/// Parse `login <target> [--key K | --password P]` style arguments.
pub fn parse_cred(rest: &[String]) -> Result<Cred> {
    Ok(match (rest.first().map(String::as_str), rest.get(1)) {
        (Some("--key"), Some(k)) => Cred::Key(k.clone()),
        (Some("--key"), None) => Cred::Key(rpassword::prompt_password("Shared key: ")?),
        // for scripts; note it ends up in shell history
        (Some("--password"), Some(p)) => Cred::Password(p.clone()),
        (None, _) => Cred::Ask,
        (Some(x), _) => bail!("unexpected '{x}' (use --key <key> or --password <password>)"),
    })
}

// ------------------------------------------------------------------ self-update

pub const REPO: &str = "Trlydev/ncmd";

fn curl() -> &'static str {
    // Windows 10 1803+ ships curl.exe in System32
    if cfg!(windows) { "curl.exe" } else { "curl" }
}

fn curl_text(url: &str) -> Result<String> {
    let o = std::process::Command::new(curl())
        .args(["-fsSL", "--max-time", "30", "-H", "Accept: application/vnd.github+json", "-A", "ncmd-updater", url])
        .output()
        .with_context(|| format!("can't run {} (needed for updates)", curl()))?;
    if !o.status.success() {
        bail!("download failed: {}", String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";

/// A web page / text file as a browser asks for it (vendor sites refuse other clients).
pub fn web_text(url: &str, referer: Option<&str>) -> Result<String> {
    let mut c = std::process::Command::new(curl());
    c.args(["-fsSL", "--max-time", "60", "-A", BROWSER_UA]);
    if let Some(r) = referer {
        c.args(["-e", r]);
    }
    let o = c.arg(url).output().with_context(|| format!("can't run {}", curl()))?;
    if !o.status.success() {
        bail!("couldn't fetch {url}: {}", String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Does this download exist? (asks for the headers only)
pub fn web_exists(url: &str, referer: Option<&str>) -> bool {
    let mut c = std::process::Command::new(curl());
    c.args(["-fsI", "--max-time", "30", "-A", BROWSER_UA]);
    if let Some(r) = referer {
        c.args(["-e", r]);
    }
    // no redirects: AMD answers a missing file with one
    c.arg(url).output().is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).lines().next().is_some_and(|l| l.contains(" 200")))
}

/// Download a (big) file with a progress bar on the terminal.
pub fn web_download(url: &str, referer: Option<&str>, to: &Path) -> Result<()> {
    let mut c = std::process::Command::new(curl());
    // a stalled connection is retried instead of hanging forever
    c.args(["-fL", "--retry", "3", "--connect-timeout", "30", "--speed-limit", "1000", "--speed-time", "60", "-A", BROWSER_UA]);
    c.arg(if std::io::stderr().is_terminal() { "-#" } else { "-sS" });
    if let Some(r) = referer {
        c.args(["-e", r]);
    }
    let st = c.arg("-o").arg(to).arg(url).status().with_context(|| format!("can't run {}", curl()))?;
    if !st.success() {
        let _ = std::fs::remove_file(to);
        bail!("download of {url} failed");
    }
    Ok(())
}

fn curl_file(url: &str, to: &Path) -> Result<()> {
    let st = std::process::Command::new(curl())
        .args(["-fsSL", "--max-time", "300", "-A", "ncmd-updater", "-o"])
        .arg(to)
        .arg(url)
        .status()
        .with_context(|| format!("can't run {}", curl()))?;
    if !st.success() {
        bail!("download of {url} failed");
    }
    Ok(())
}

pub struct Release {
    pub version: String,
    pub asset_url: String,
    pub sha_url: String,
}

/// Latest GitHub release and the download URLs of `asset` + `asset.sha256`.
/// This build's release file: ncmd.exe / ncmd-arm64.exe on Windows, ncmd-linux-<cpu> on Linux.
pub fn release_asset() -> &'static str {
    match (cfg!(windows), std::env::consts::ARCH) {
        (true, "aarch64") => "ncmd-arm64.exe",
        (true, _) => "ncmd.exe",
        (false, "aarch64") => "ncmd-linux-aarch64",
        (false, _) => "ncmd-linux-x86_64",
    }
}

pub fn latest(asset: &str) -> Result<Release> {
    let j: serde_json::Value = serde_json::from_str(&curl_text(&format!("https://api.github.com/repos/{REPO}/releases/latest"))?)?;
    let tag = j["tag_name"].as_str().context("no release found")?;
    let url = |name: &str| -> Result<String> {
        j["assets"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["name"] == name))
            .and_then(|x| x["browser_download_url"].as_str())
            .map(str::to_string)
            .with_context(|| format!("release {tag} has no {name}"))
    };
    Ok(Release { version: tag.trim_start_matches('v').to_string(), asset_url: url(asset)?, sha_url: url(&format!("{asset}.sha256"))? })
}

/// "0.10.2" > "0.9.9"; "1.0.2-hf" is a hotfix after 1.0.2, "1.1.0-rc1" comes before 1.1.0.
pub fn newer(a: &str, b: &str) -> bool {
    let p = |s: &str| {
        let s = s.trim().trim_start_matches('v');
        let end = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
        let mut n: Vec<u64> = s[..end].split('.').filter(|x| !x.is_empty()).map(|x| x.parse().unwrap_or(0)).collect();
        n.resize(n.len().max(4), 0);
        let tag = s[end..].trim_start_matches(['-', '.', '+']).to_lowercase();
        let rank = match tag.as_str() {
            "" => 1,
            t if ["rc", "beta", "alpha", "pre", "dev"].iter().any(|p| t.starts_with(p)) => 0,
            _ => 2,
        };
        (n, rank, tag)
    };
    p(a) > p(b)
}

/// Download the release asset into `dir` and verify its SHA-256. Returns the file path.
pub fn download_verified(r: &Release, dir: &Path, file_name: &str) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    std::fs::create_dir_all(dir)?;
    let dst = dir.join(file_name);
    curl_file(&r.asset_url, &dst)?;
    let want = curl_text(&r.sha_url)?.split_whitespace().next().unwrap_or_default().to_lowercase();
    let got = proto::to_hex(&Sha256::digest(std::fs::read(&dst)?));
    if want.len() != 64 || got != want {
        let _ = std::fs::remove_file(&dst);
        bail!("downloaded file failed its checksum (expected {want}, got {got}) — not installing it");
    }
    Ok(dst)
}

#[cfg(test)]
mod tests {
    #[test]
    fn hotfix_and_prerelease_versions() {
        use super::newer;
        assert!(newer("0.10.2", "0.9.9") && newer("1.0.3", "1.0.2-hf") && newer("1.0.2-hf", "1.0.2") && newer("1.0.2-hf", "1.0.1"));
        assert!(newer("1.1.0", "1.1.0-rc1") && newer("v1.0.5", "1.0.4"));
        assert!(!newer("1.0.2", "1.0.2-hf") && !newer("1.0.4", "1.0.4") && !newer("1.0", "1.0.0"));
    }

    /// Network test (run with --ignored): a file whose checksum doesn't match is refused and deleted.
    #[test]
    #[ignore]
    fn mismatched_checksum_is_refused() {
        let good = super::latest("ncmd-linux-x86_64").unwrap();
        let other = super::latest("ncmd.exe").unwrap();
        let bad = super::Release { version: good.version, asset_url: good.asset_url, sha_url: other.sha_url };
        let dir = std::env::temp_dir().join(format!("ncmd-test-{}", std::process::id()));
        let e = super::download_verified(&bad, &dir, "x").unwrap_err();
        assert!(e.to_string().contains("checksum"), "{e}");
        assert!(!dir.join("x").exists(), "bad download was left on disk");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn versions() {
        assert!(super::newer("0.10.0", "0.9.9"));
        assert!(super::newer("1.0.0", "0.99.0"));
        assert!(!super::newer("0.5.0", "0.5.0"));
        assert!(!super::newer("0.4.9", "0.5.0"));
    }
}
