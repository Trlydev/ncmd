//! The desktop agent's local wire format and command runner, shared by Windows (named pipe) and
//! Linux (unix socket) — so a relayed command behaves the same on both.
//!
//! Request: one JSON line `{"args":[…],"cwd":"…","stdin":"…"|null,"quit":bool,…}`.
//! Response frames: `kind:u8 len:u32le data`, kind 1 = stdout, 2 = stderr, 3 = exit code (i32le).

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const RELAYED_ENV: &str = "NCMD_RELAYED";

/// Set in processes the agent starts, so they never relay again.
pub fn relayed() -> bool {
    std::env::var_os(RELAYED_ENV).is_some()
}

#[derive(Serialize, Deserialize, Default)]
pub struct Request {
    pub args: Vec<String>,
    pub cwd: String,
    pub stdin: Option<String>,
    #[serde(default)]
    pub quit: bool,
    /// Upgrade: start the agent from this exe, then exit.
    #[serde(default)]
    pub restart: Option<String>,
    /// The client's own exe: the command runs with the caller's ncmd version, not the agent's.
    #[serde(default)]
    pub exe: Option<String>,
    /// Re-read hotkeys.json and report what got registered.
    #[serde(default)]
    pub hotkeys_reload: bool,
}

impl Request {
    /// The request as one JSON line.
    pub fn line(&self) -> Result<Vec<u8>> {
        let mut l = serde_json::to_vec(self)?;
        l.push(b'\n');
        Ok(l)
    }
}

pub fn write_frame(w: &mut impl Write, kind: u8, data: &[u8]) -> std::io::Result<()> {
    let mut b = Vec::with_capacity(5 + data.len());
    b.push(kind);
    b.extend_from_slice(&(data.len() as u32).to_le_bytes());
    b.extend_from_slice(data);
    w.write_all(&b)?;
    w.flush()
}

pub fn read_frame(r: &mut impl Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)?;
    let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    let mut data = vec![0u8; len];
    r.read_exact(&mut data)?;
    Ok((hdr[0], data))
}

/// Where a running command's output goes: the local pipe/socket (SSH relay) or an encrypted LAN channel.
pub trait FrameSink: Send {
    fn frame(&mut self, kind: u8, data: &[u8]) -> std::io::Result<()>;
}

impl FrameSink for std::fs::File {
    fn frame(&mut self, kind: u8, data: &[u8]) -> std::io::Result<()> {
        write_frame(self, kind, data)
    }
}

#[cfg(unix)]
impl FrameSink for std::os::unix::net::UnixStream {
    fn frame(&mut self, kind: u8, data: &[u8]) -> std::io::Result<()> {
        write_frame(self, kind, data)
    }
}

pub type Sink = Arc<Mutex<dyn FrameSink>>;

/// Print the frames of a relayed command; returns its exit code.
pub fn print_frames(r: &mut impl Read) -> Result<i32> {
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    loop {
        let (kind, data) = read_frame(r).context("agent closed the connection")?;
        match kind {
            1 => {
                out.write_all(&data)?;
                out.flush()?;
            }
            2 => {
                err.write_all(&data)?;
                err.flush()?;
            }
            3 if data.len() == 4 => return Ok(i32::from_le_bytes([data[0], data[1], data[2], data[3]])),
            _ => anyhow::bail!("bad frame from agent"),
        }
    }
}

/// Run `exe args` (without a window on Windows), streaming stdout (kind 1) and stderr (kind 2)
/// into `out`. Returns the exit code, or None if the client went away (then the command is killed).
/// `gone` can also be set by the caller (e.g. a thread that noticed the network client hung up).
pub fn run_command(exe: &Path, args: &[String], cwd: Option<&Path>, stdin: Option<String>, out: Sink, gone: Arc<AtomicBool>) -> Result<Option<i32>> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .env(RELAYED_ENV, "1")
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    if let Some(d) = cwd.filter(|d| d.is_dir()) {
        cmd.current_dir(d);
    }
    let mut child = cmd.spawn().context("start ncmd")?;
    if let (Some(text), Some(mut si)) = (stdin, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = si.write_all(text.as_bytes());
        });
    }
    let pump = |src: Box<dyn Read + Send>, kind: u8| {
        let out = out.clone();
        let gone = gone.clone();
        std::thread::spawn(move || {
            let mut src = src;
            let mut buf = [0u8; 8192];
            loop {
                match src.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if out.lock().unwrap().frame(kind, &buf[..n]).is_err() {
                            gone.store(true, Relaxed);
                            break;
                        }
                    }
                }
            }
        })
    };
    let t1 = pump(Box::new(child.stdout.take().unwrap()), 1);
    let t2 = pump(Box::new(child.stderr.take().unwrap()), 2);
    // Client gone (Ctrl+C in the SSH session / on the other PC) -> stop the command too.
    let code = loop {
        if let Some(s) = child.try_wait()? {
            break exit_code(s);
        }
        if gone.load(Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let _ = t1.join();
    let _ = t2.join();
    Ok(Some(code))
}

fn exit_code(s: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = s.signal() {
            return 128 + sig;
        }
    }
    s.code().unwrap_or(1)
}
