//! ncmd LAN remote protocol — shared by the Windows agent (server) and the Linux client.
//!
//! **Discovery** (UDP): the client sends `ncmd/1 discover` to the broadcast address of each
//! interface on [`UDP_PORT`]; every Windows agent with remote enabled answers with an
//! [`Announce`] (JSON).
//!
//! **Command channel** (TCP [`TCP_PORT`]):
//! 1. server → client, plain JSON line: [`Hello`] (random server nonce, password salt, auth methods)
//! 2. client → server, plain JSON line: [`ClientHello`] (random client nonce, chosen method)
//! 3. each hello also carries a throwaway X25519 public key; both sides derive per-direction
//!    session keys from the shared secret, the X25519 result and both nonces (HMAC-SHA256);
//!    everything after is ChaCha20-Poly1305 frames: `len:u32le ciphertext`, nonce =
//!    per-direction counter. A wrong secret can't produce or read a frame, so the secret is
//!    never sent and never compared in the clear; fresh nonces stop replays. The ephemeral
//!    key exchange gives forward secrecy (a password leaked later can't decrypt recordings)
//!    and stops a passive listener from guessing the password offline.
//! 4. client sends one [`Request`]; server streams `kind:u8 data` frames
//!    ([`OUT`], [`ERR`], [`EXIT`], [`REFUSED`]).
//!
//! The shared secret is 32 bytes: either PBKDF2-HMAC-SHA256(password, salt) or a random key
//! (`ncmd-…` text form, see [`key_to_text`]).

use std::io::{BufRead, BufReader, Read, Write};

use anyhow::{Context, Result, bail};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// The wire protocol. COMPATIBILITY RULE: ncmd/2 is frozen — new releases may only ADD optional
/// fields (`#[serde(default)]`) and new frame kinds an older peer never receives unless it asked;
/// never rename, remove or reinterpret anything. CI checks every build against the previous
/// release in both directions, so an update can't cut off the PCs you control.
pub const PROTO: &str = "ncmd/2";
pub const TCP_PORT: u16 = 47800;
pub const UDP_PORT: u16 = 47801;
pub const DISCOVER: &[u8] = b"ncmd/1 discover";
pub const PBKDF2_ROUNDS: u32 = 200_000;
const MAX_FRAME: usize = 16 * 1024 * 1024;

/// Response frame kinds (first byte of each decrypted server frame).
pub const OUT: u8 = 1;
pub const ERR: u8 = 2;
pub const EXIT: u8 = 3;
pub const REFUSED: u8 = 4;
/// Interactive terminal (`ncmd root`), client → server: keystrokes / terminal size (cols:u16le rows:u16le).
pub const IN: u8 = 5;
pub const RESIZE: u8 = 6;
/// File transfer stream (`ncmd send` / `ncmd get`), either direction: see [`Xfer`].
pub const DATA: u8 = 7;

pub type Secret = [u8; 32];

// ------------------------------------------------------------------ messages

/// Discovery answer.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Announce {
    pub proto: String,
    /// Random id of this Windows install (stable; survives renames and new IPs).
    pub id: String,
    pub name: String,
    pub version: String,
    pub port: u16,
    /// "password" and/or "key"
    pub auth: Vec<String>,
    /// PBKDF2 salt (hex) for password auth.
    pub salt: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Hello {
    pub proto: String,
    pub id: String,
    pub name: String,
    pub version: String,
    pub auth: Vec<String>,
    pub salt: String,
    pub nonce: String,
    /// throwaway X25519 public key (hex)
    pub dh: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ClientHello {
    pub nonce: String,
    /// "password" or "key"
    pub auth: String,
    /// throwaway X25519 public key (hex)
    pub dh: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Request {
    pub args: Vec<String>,
    #[serde(default)]
    pub stdin: Option<String>,
    /// Set = start an interactive shell in a pseudo-terminal of this size (args ignored); then
    /// the client sends IN / RESIZE frames and the server streams OUT frames, then EXIT.
    #[serde(default)]
    pub pty: Option<PtySize>,
    /// Set = a file transfer instead of a command (args ignored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xfer: Option<Xfer>,
}

/// File transfer. The files travel as DATA frames whose first byte is a tag: `H` + JSON
/// [`FileHeader`], `D` + file bytes (after its header), `E` = end of the stream.
/// Upload: client → server, then the server answers OUT/ERR + EXIT. Download: server → client.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub enum Xfer {
    /// Save the stream in this folder on the server ("" = its Downloads folder).
    Upload { dest: String, overwrite: bool },
    /// Stream this file or folder from the server.
    Download { path: String },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct FileHeader {
    /// Relative path with `/` separators (a folder's contents keep their place under it).
    pub path: String,
    pub size: u64,
    #[serde(default)]
    pub dir: bool,
    /// Unix permission bits (the executable bit survives); 0 = default.
    #[serde(default)]
    pub mode: u32,
    /// Modification time, seconds since 1970.
    #[serde(default)]
    pub mtime: i64,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
}

impl PtySize {
    pub fn to_bytes(self) -> [u8; 4] {
        let mut b = [0u8; 4];
        b[..2].copy_from_slice(&self.cols.to_le_bytes());
        b[2..].copy_from_slice(&self.rows.to_le_bytes());
        b
    }
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        (b.len() >= 4).then(|| PtySize { cols: u16::from_le_bytes([b[0], b[1]]), rows: u16::from_le_bytes([b[2], b[3]]) })
    }
}

// ------------------------------------------------------------------ secrets

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("OS random number generator unavailable");
    b
}

pub fn password_secret(password: &str, salt_hex: &str) -> Result<Secret> {
    let salt = from_hex(salt_hex).context("bad salt")?;
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, PBKDF2_ROUNDS, &mut out);
    Ok(out)
}

/// Shared-key text form: `ncmd-` + 64 hex digits.
pub fn key_to_text(k: &Secret) -> String {
    format!("ncmd-{}", to_hex(k))
}

pub fn key_from_text(s: &str) -> Result<Secret> {
    let h = s.trim().strip_prefix("ncmd-").unwrap_or(s.trim());
    let v = from_hex(h).ok().filter(|v| v.len() == 32).context("a shared key looks like ncmd- followed by 64 hex digits")?;
    Ok(v.try_into().unwrap())
}

pub fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn from_hex(s: &str) -> Result<Vec<u8>> {
    if s.len() % 2 != 0 {
        bail!("odd hex length");
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).context("not hex")).collect()
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac accepts any key length");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// A throwaway X25519 key pair for one connection.
struct Ephemeral {
    secret: x25519_dalek::StaticSecret,
    public: [u8; 32],
}

impl Ephemeral {
    fn new() -> Self {
        let secret = x25519_dalek::StaticSecret::from(random_bytes::<32>());
        let public = x25519_dalek::PublicKey::from(&secret).to_bytes();
        Ephemeral { secret, public }
    }

    /// Shared X25519 value with the peer's public key (hex). Rejects low-order keys, which would
    /// make the result predictable.
    fn agree(&self, peer_hex: &str) -> Result<[u8; 32]> {
        let peer: [u8; 32] = from_hex(peer_hex)?.try_into().map_err(|_| anyhow::anyhow!("bad key-exchange value"))?;
        let shared = self.secret.diffie_hellman(&x25519_dalek::PublicKey::from(peer));
        if !shared.was_contributory() {
            bail!("rejected a weak key-exchange value");
        }
        Ok(shared.to_bytes())
    }
}

/// Session keys (client→server, server→client) from the shared secret, the X25519 result and
/// everything both sides said in the hellos.
fn session_keys(secret: &Secret, dh: &[u8; 32], server_nonce: &[u8], client_nonce: &[u8], auth: &str, server_dh: &[u8], client_dh: &[u8]) -> ([u8; 32], [u8; 32]) {
    let prk = hmac(secret, &[PROTO.as_bytes(), b" session", dh, server_nonce, client_nonce, auth.as_bytes(), server_dh, client_dh]);
    (hmac(&prk, &[b"c2s"]), hmac(&prk, &[b"s2c"]))
}

// ------------------------------------------------------------------ encrypted frames

pub struct Sender<W: Write> {
    w: W,
    cipher: ChaCha20Poly1305,
    ctr: u64,
}

pub struct Receiver<R: Read> {
    r: BufReader<R>,
    cipher: ChaCha20Poly1305,
    ctr: u64,
}

fn nonce(ctr: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&ctr.to_le_bytes());
    *Nonce::from_slice(&n)
}

impl<W: Write> Sender<W> {
    pub fn send(&mut self, msg: &[u8]) -> Result<()> {
        let ct = self.cipher.encrypt(&nonce(self.ctr), msg).map_err(|_| anyhow::anyhow!("encrypt failed"))?;
        self.ctr += 1;
        let mut buf = Vec::with_capacity(4 + ct.len());
        buf.extend_from_slice(&(ct.len() as u32).to_le_bytes());
        buf.extend_from_slice(&ct);
        self.w.write_all(&buf)?;
        self.w.flush()?;
        Ok(())
    }

    /// Server response frame: kind byte + data.
    pub fn frame(&mut self, kind: u8, data: &[u8]) -> Result<()> {
        let mut m = Vec::with_capacity(1 + data.len());
        m.push(kind);
        m.extend_from_slice(data);
        self.send(&m)
    }
}

impl<R: Read> Receiver<R> {
    /// The underlying reader (e.g. to change a socket's read timeout after the handshake).
    pub fn get_ref(&self) -> &R {
        self.r.get_ref()
    }

    /// Next frame. Err on EOF, tampering, replay/reordering, or a wrong secret.
    pub fn recv(&mut self) -> Result<Vec<u8>> {
        let mut len = [0u8; 4];
        self.r.read_exact(&mut len).context("connection closed")?;
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_FRAME {
            bail!("frame too large");
        }
        let mut ct = vec![0u8; len];
        self.r.read_exact(&mut ct).context("connection closed")?;
        let pt = self
            .cipher
            .decrypt(&nonce(self.ctr), ct.as_slice())
            .map_err(|_| anyhow::anyhow!("authentication failed (wrong password/key, or tampered data)"))?;
        self.ctr += 1;
        Ok(pt)
    }
}

fn read_line<R: Read>(r: &mut BufReader<R>) -> Result<String> {
    let mut s = String::new();
    // cap the plaintext handshake line
    let n = r.by_ref().take(64 * 1024).read_line(&mut s)?;
    if n == 0 {
        bail!("connection closed during handshake");
    }
    Ok(s)
}

fn write_line<W: Write>(w: &mut W, v: &impl Serialize) -> Result<()> {
    let mut b = serde_json::to_vec(v)?;
    b.push(b'\n');
    w.write_all(&b)?;
    w.flush()?;
    Ok(())
}

/// What the server knows about itself and its secrets.
pub struct ServerIdentity {
    pub id: String,
    pub name: String,
    pub version: String,
    pub salt: String,
    pub password: Option<Secret>,
    pub key: Option<Secret>,
}

impl ServerIdentity {
    fn auth(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.password.is_some() {
            v.push("password".to_string());
        }
        if self.key.is_some() {
            v.push("key".to_string());
        }
        v
    }

    pub fn announce(&self, port: u16) -> Announce {
        Announce {
            proto: PROTO.into(),
            id: self.id.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            port,
            auth: self.auth(),
            salt: self.salt.clone(),
        }
    }
}

/// Server side. Returns the channel and the client's first message (the [`Request`]); an Err
/// after the hello exchange means the client has the wrong secret.
pub fn server_handshake<R: Read, W: Write>(r: R, mut w: W, me: &ServerIdentity) -> Result<(Receiver<R>, Sender<W>, Request)> {
    let sn: [u8; 32] = random_bytes();
    let eph = Ephemeral::new();
    write_line(
        &mut w,
        &Hello {
            proto: PROTO.into(),
            id: me.id.clone(),
            name: me.name.clone(),
            version: me.version.clone(),
            auth: me.auth(),
            salt: me.salt.clone(),
            nonce: to_hex(&sn),
            dh: to_hex(&eph.public),
        },
    )?;
    let mut r = BufReader::new(r);
    let ch: ClientHello = serde_json::from_str(&read_line(&mut r)?).context("bad client hello")?;
    let cn = from_hex(&ch.nonce)?;
    if cn.len() != 32 {
        bail!("bad client nonce");
    }
    let secret = match ch.auth.as_str() {
        "password" => me.password.context("password login is not enabled on this PC")?,
        "key" => me.key.context("shared-key login is not enabled on this PC")?,
        a => bail!("unknown auth method '{a}'"),
    };
    let dh = eph.agree(&ch.dh)?;
    let (c2s, s2c) = session_keys(&secret, &dh, &sn, &cn, &ch.auth, &eph.public, &from_hex(&ch.dh)?);
    let mut rx = Receiver { r, cipher: ChaCha20Poly1305::new(Key::from_slice(&c2s)), ctr: 0 };
    let tx = Sender { w, cipher: ChaCha20Poly1305::new(Key::from_slice(&s2c)), ctr: 0 };
    let req: Request = serde_json::from_slice(&rx.recv()?).context("bad request")?;
    Ok((rx, tx, req))
}

/// Client side, step 1: read the server's hello (to learn its salt / auth methods).
pub fn client_hello<R: Read>(r: R) -> Result<(BufReader<R>, Hello)> {
    let mut r = BufReader::new(r);
    let line = read_line(&mut r)?;
    // tell an old/new mismatch apart from "not ncmd at all"
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line)
        && let Some(p) = v["proto"].as_str()
        && p != PROTO
    {
        let name = v["name"].as_str().unwrap_or("that PC");
        let ver = v["version"].as_str().unwrap_or("?");
        let older = p < PROTO;
        bail!(
            "{name} runs ncmd {ver} (protocol {p}); this ncmd speaks {PROTO}. {}",
            if older {
                format!("Update ncmd on {name} once, on that PC or over SSH (`ncmd update`); from then on releases stay compatible")
            } else {
                "Update this ncmd: `ncmd update`".to_string()
            }
        );
    }
    let h: Hello = serde_json::from_str(&line).context("not an ncmd agent")?;
    Ok((r, h))
}

/// Client side, step 2: authenticate with `secret` and send the request.
pub fn client_finish<R: Read, W: Write>(r: BufReader<R>, mut w: W, hello: &Hello, auth: &str, secret: &Secret, req: &Request) -> Result<(Receiver<R>, Sender<W>)> {
    let cn: [u8; 32] = random_bytes();
    let eph = Ephemeral::new();
    write_line(&mut w, &ClientHello { nonce: to_hex(&cn), auth: auth.into(), dh: to_hex(&eph.public) })?;
    let sn = from_hex(&hello.nonce)?;
    let dh = eph.agree(&hello.dh)?;
    let (c2s, s2c) = session_keys(secret, &dh, &sn, &cn, auth, &from_hex(&hello.dh)?, &eph.public);
    let mut tx = Sender { w, cipher: ChaCha20Poly1305::new(Key::from_slice(&c2s)), ctr: 0 };
    let rx = Receiver { r, cipher: ChaCha20Poly1305::new(Key::from_slice(&s2c)), ctr: 0 };
    tx.send(&serde_json::to_vec(req)?)?;
    Ok((rx, tx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    fn ident(pw: Option<&str>, key: Option<Secret>) -> ServerIdentity {
        let salt = to_hex(&random_bytes::<16>());
        ServerIdentity {
            id: "test".into(),
            name: "pc".into(),
            version: "0".into(),
            password: pw.map(|p| password_secret(p, &salt).unwrap()),
            salt,
            key,
        }
    }

    /// Run a server that answers one request with "echo:<args>" + exit 7, then the client.
    fn roundtrip(me: ServerIdentity, auth: &str, secret_for: impl Fn(&Hello) -> Secret) -> Result<(String, i32)> {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let srv = std::thread::spawn(move || -> Result<()> {
            let (s, _) = l.accept()?;
            let (_rx, mut tx, req) = server_handshake(s.try_clone()?, s, &me)?;
            tx.frame(OUT, format!("echo:{}", req.args.join(" ")).as_bytes())?;
            tx.frame(EXIT, &7i32.to_le_bytes())?;
            Ok(())
        });
        let s = TcpStream::connect(addr)?;
        let (r, hello) = client_hello(s.try_clone()?)?;
        let secret = secret_for(&hello);
        let (mut rx, _tx) = client_finish(r, s, &hello, auth, &secret, &Request { args: vec!["vol".into(), "mute".into()], ..Default::default() })?;
        let mut out = String::new();
        let code = loop {
            let f = rx.recv()?;
            match f[0] {
                OUT => out.push_str(std::str::from_utf8(&f[1..])?),
                EXIT => break i32::from_le_bytes(f[1..5].try_into()?),
                _ => bail!("unexpected frame"),
            }
        };
        let _ = srv.join();
        Ok((out, code))
    }

    #[test]
    fn password_roundtrip() {
        let (out, code) = roundtrip(ident(Some("hunter2"), None), "password", |h| password_secret("hunter2", &h.salt).unwrap()).unwrap();
        assert_eq!((out.as_str(), code), ("echo:vol mute", 7));
    }

    #[test]
    fn key_roundtrip() {
        let k: Secret = random_bytes();
        let txt = key_to_text(&k);
        let (out, _) = roundtrip(ident(None, Some(k)), "key", move |_| key_from_text(&txt).unwrap()).unwrap();
        assert_eq!(out, "echo:vol mute");
    }

    #[test]
    fn wrong_password_fails() {
        let r = roundtrip(ident(Some("right"), None), "password", |h| password_secret("wrong", &h.salt).unwrap());
        assert!(r.is_err());
    }

    #[test]
    fn method_not_enabled_fails() {
        let r = roundtrip(ident(Some("pw"), None), "key", |_| random_bytes());
        assert!(r.is_err());
    }

    #[test]
    fn tamper_and_replay_detected() {
        let k: Secret = random_bytes();
        let (c2s, _) = session_keys(&k, &[7; 32], &[1; 32], &[2; 32], "key", &[3; 32], &[4; 32]);
        let mk = || ChaCha20Poly1305::new(Key::from_slice(&c2s));
        let mut wire = Vec::new();
        {
            let mut tx = Sender { w: &mut wire, cipher: mk(), ctr: 0 };
            tx.send(b"first").unwrap();
            tx.send(b"second").unwrap();
        }
        // in order: fine
        let mut rx = Receiver { r: BufReader::new(wire.as_slice()), cipher: mk(), ctr: 0 };
        assert_eq!(rx.recv().unwrap(), b"first");
        assert_eq!(rx.recv().unwrap(), b"second");
        // replaying frame 1 as frame 2 fails (counter nonce)
        let first_len = 4 + u32::from_le_bytes(wire[..4].try_into().unwrap()) as usize;
        let mut replay = wire[..first_len].to_vec();
        replay.extend_from_slice(&wire[..first_len]);
        let mut rx = Receiver { r: BufReader::new(replay.as_slice()), cipher: mk(), ctr: 0 };
        assert!(rx.recv().is_ok());
        assert!(rx.recv().is_err());
        // flipping a bit fails
        let mut bad = wire.clone();
        bad[10] ^= 1;
        let mut rx = Receiver { r: BufReader::new(bad.as_slice()), cipher: mk(), ctr: 0 };
        assert!(rx.recv().is_err());
    }

    #[test]
    fn weak_dh_rejected() {
        let e = Ephemeral::new();
        assert!(e.agree(&to_hex(&[0u8; 32])).is_err(), "all-zero (low-order) key must be refused");
        assert!(e.agree(&to_hex(&Ephemeral::new().public)).is_ok());
    }

    #[test]
    fn same_password_different_session_keys() {
        // forward secrecy sanity: two connections never share session keys
        let k: Secret = random_bytes();
        let (a, b) = (Ephemeral::new(), Ephemeral::new());
        let (c, d) = (Ephemeral::new(), Ephemeral::new());
        let k1 = session_keys(&k, &a.agree(&to_hex(&b.public)).unwrap(), &[1; 32], &[2; 32], "key", &a.public, &b.public);
        let k2 = session_keys(&k, &c.agree(&to_hex(&d.public)).unwrap(), &[1; 32], &[2; 32], "key", &c.public, &d.public);
        assert_ne!(k1.0, k2.0);
    }

    #[test]
    fn key_text() {
        let k: Secret = random_bytes();
        assert_eq!(key_from_text(&key_to_text(&k)).unwrap(), k);
        assert!(key_from_text("ncmd-1234").is_err());
    }
}
