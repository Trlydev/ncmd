//! Desktop agent: lets ncmd work from SSH / services / scheduled tasks.
//!
//! Commands that need the interactive desktop (windows, input, clipboard, screenshots, dialogs …)
//! fail in a non-interactive session such as an SSH login. `ncmd install` starts `ncmd agent run`
//! at every logon; it listens on `\\.\pipe\ncmd-agent-<session id>`. When ncmd finds itself without a
//! desktop it forwards the whole command line to the agent of the logged-in session, which runs it
//! there and streams stdout / stderr / exit code back.
//!
//! Security: the pipe's DACL admits only the user who owns the agent (and SYSTEM), remote clients
//! are rejected, and the client verifies that the pipe's server process runs as the same user
//! before sending anything (so another account can't squat the pipe name).
//!
//! Wire format — request: one JSON line `{"args":[…],"cwd":"…","stdin":"…"|null,"quit":bool}`.
//! Response frames: `kind:u8 len:u32le data`, kind 1 = stdout, 2 = stderr, 3 = exit code (i32le).

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::*;
use windows::core::{PCWSTR, PWSTR};

use crate::util::h;

const RELAYED_ENV: &str = "NCMD_RELAYED";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Serialize, Deserialize, Default)]
struct Request {
    args: Vec<String>,
    cwd: String,
    stdin: Option<String>,
    #[serde(default)]
    quit: bool,
    /// Upgrade: start the agent from this exe, then exit.
    #[serde(default)]
    restart: Option<String>,
    /// The client's own exe: the command runs with the caller's ncmd version, not the agent's.
    #[serde(default)]
    exe: Option<String>,
    /// Re-read hotkeys.json and report what got registered.
    #[serde(default)]
    hotkeys_reload: bool,
}

fn pipe_name(session: u32) -> String {
    format!(r"\\.\pipe\ncmd-agent-{session}")
}

/// True when this process can see a desktop (false in SSH / service sessions).
pub fn has_desktop() -> bool {
    unsafe {
        let Ok(ws) = GetProcessWindowStation() else { return false };
        let mut f = USEROBJECTFLAGS::default();
        let ok = GetUserObjectInformationW(
            HANDLE(ws.0),
            UOI_FLAGS,
            Some(&mut f as *mut _ as *mut c_void),
            size_of::<USEROBJECTFLAGS>() as u32,
            None,
        )
        .is_ok();
        const WSF_VISIBLE: u32 = 1;
        ok && (f.dwFlags & WSF_VISIBLE) != 0
    }
}

/// Set in processes the agent starts, so they never relay again.
pub fn relayed() -> bool {
    std::env::var_os(RELAYED_ENV).is_some()
}

pub fn current_session() -> u32 {
    let mut s = 0;
    unsafe {
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut s);
    }
    s
}

// ------------------------------------------------------------------ identity

/// String SID of the user a process runs as (current process if `pid` is None).
fn user_sid(pid: Option<u32>) -> Result<String> {
    unsafe {
        let proc = match pid {
            None => GetCurrentProcess(),
            Some(p) => OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p).context("open pipe server process")?,
        };
        let mut tok = HANDLE::default();
        let r = OpenProcessToken(proc, TOKEN_QUERY, &mut tok);
        if pid.is_some() {
            let _ = CloseHandle(proc);
        }
        r.context("open process token")?;
        let mut len = 0u32;
        let _ = GetTokenInformation(tok, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        let r = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut c_void), len, &mut len);
        let _ = CloseHandle(tok);
        r.context("query token user")?;
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(tu.User.Sid, &mut s)?;
        let out = s.to_string()?;
        let _ = LocalFree(Some(HLOCAL(s.0 as *mut c_void)));
        Ok(out)
    }
}

// ------------------------------------------------------------------ frames

fn write_frame(w: &mut impl Write, kind: u8, data: &[u8]) -> std::io::Result<()> {
    let mut b = Vec::with_capacity(5 + data.len());
    b.push(kind);
    b.extend_from_slice(&(data.len() as u32).to_le_bytes());
    b.extend_from_slice(data);
    w.write_all(&b)?;
    w.flush()
}

fn read_frame(r: &mut impl Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)?;
    let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    let mut data = vec![0u8; len];
    r.read_exact(&mut data)?;
    Ok((hdr[0], data))
}

// ------------------------------------------------------------------ server

/// `ncmd agent run` — serve until the session ends (or `ncmd agent stop`).
/// The agent runs from a private copy so it never locks the exe a user, Scoop or winget wants to
/// replace. If we aren't that copy yet: refresh the copy, start it, and return true (caller exits).
fn relaunch_from_private_copy() -> Result<bool> {
    let me = std::env::current_exe()?;
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .context("%LOCALAPPDATA% not set")?
        .join("ncmd")
        .join("agent");
    if me.parent().is_some_and(|p| p.eq(&dir)) {
        return Ok(false);
    }
    std::fs::create_dir_all(&dir)?;
    // leftovers from earlier upgrades (were in use then)
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with("old-") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let copy = dir.join("ncmd.exe");
    if copy.exists() && std::fs::remove_file(&copy).is_err() {
        // an old agent may still be running from it for a moment: move it aside (allowed while running)
        std::fs::rename(&copy, dir.join(format!("old-{}.exe", std::process::id())))?;
    }
    std::fs::copy(&me, &copy).context("copy agent")?;
    debug!("agent: relaunching from private copy {}", copy.display());
    spawn_detached(&copy)?;
    Ok(true)
}

/// `logon`: started by the logon entry — respects `ncmd agent autostart off`.
pub fn serve(logon: bool) -> Result<()> {
    if logon && !crate::install::autostart() {
        info!("agent: autostart is off; not starting at logon");
        return Ok(());
    }
    if !has_desktop() {
        bail!("the agent must run inside a desktop session");
    }
    if relaunch_from_private_copy()? {
        return Ok(());
    }
    let session = current_session();
    let name = h(&pipe_name(session));
    let sddl = format!("D:P(A;;GA;;;{})(A;;GA;;;SY)", user_sid(None)?);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&h(&sddl), SDDL_REVISION_1, &mut sd, None)? };
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    info!("agent: listening on {} (session {session})", pipe_name(session));
    crate::hotkey::start_thread();
    crate::agent::remote::start_listeners();
    crate::install::broadcast_env_change();
    let mut first = true;
    let mut retries = 0;
    loop {
        let mode = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { Default::default() };
        let pipe = unsafe {
            CreateNamedPipeW(
                &name,
                mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                Some(&sa),
            )
        };
        if pipe.is_invalid() {
            let e = windows::core::Error::from_win32();
            if first {
                // during an upgrade the old agent may take a moment to exit
                if retries < 50 {
                    retries += 1;
                    crate::util::sleep_ms(100);
                    continue;
                }
                bail!("another ncmd agent is already running in this session ({e})");
            }
            bail!("CreateNamedPipe failed: {e}");
        }
        first = false;
        let connected = unsafe { ConnectNamedPipe(pipe, None) };
        if let Err(e) = connected
            && e.code() != ERROR_PIPE_CONNECTED.to_hresult()
        {
            unsafe {
                let _ = CloseHandle(pipe);
            }
            continue;
        }
        let conn = unsafe { File::from_raw_handle(pipe.0) };
        std::thread::spawn(move || {
            if let Err(e) = handle(conn) {
                warn!("agent: request failed: {e:#}");
            }
        });
    }
}

fn handle(conn: File) -> Result<()> {
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line)?;
    if line.trim().is_empty() {
        return Ok(()); // a status probe: connected and hung up
    }
    let req: Request = serde_json::from_str(&line).context("bad request")?;
    if req.quit {
        info!("agent: stop requested");
        std::process::exit(0);
    }
    if req.hotkeys_reload {
        let report = crate::hotkey::reload_and_report();
        let mut c = conn;
        write_frame(&mut c, 1, format!("{report}\n").as_bytes())?;
        write_frame(&mut c, 3, &0i32.to_le_bytes())?;
        return Ok(());
    }
    if let Some(exe) = &req.restart {
        info!("agent: restarting from {exe}");
        spawn_detached(std::path::Path::new(exe))?;
        std::process::exit(0);
    }
    debug!("agent: run {:?} in {}", req.args, req.cwd);
    // Run the caller's ncmd (same user, so no privilege is gained); fall back to our own copy.
    let exe = req
        .exe
        .as_deref()
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_file())
        .map_or_else(std::env::current_exe, Ok)?;
    let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sink: Sink = Arc::new(Mutex::new(conn));
    if let Some(code) = run_command(&exe, &req.args, Some(std::path::Path::new(&req.cwd)), req.stdin, sink.clone(), gone)? {
        sink.lock().unwrap().frame(3, &code.to_le_bytes())?;
    }
    Ok(())
}

/// Where a running command's output goes: the local pipe (SSH relay) or an encrypted LAN channel.
pub trait FrameSink: Send {
    fn frame(&mut self, kind: u8, data: &[u8]) -> std::io::Result<()>;
}

impl FrameSink for File {
    fn frame(&mut self, kind: u8, data: &[u8]) -> std::io::Result<()> {
        write_frame(self, kind, data)
    }
}

pub type Sink = Arc<Mutex<dyn FrameSink>>;

/// Run `exe args` without a window, streaming stdout (kind 1) and stderr (kind 2) into `out`.
/// Returns the exit code, or None if the client went away (then the command is killed).
/// `gone` can also be set by the caller (e.g. a thread that noticed the network client hung up).
pub fn run_command(
    exe: &std::path::Path,
    args: &[String],
    cwd: Option<&std::path::Path>,
    stdin: Option<String>,
    out: Sink,
    gone: Arc<std::sync::atomic::AtomicBool>,
) -> Result<Option<i32>> {
    use std::sync::atomic::Ordering::Relaxed;
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .env(RELAYED_ENV, "1")
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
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
    // Client gone (Ctrl+C in the SSH session / on the Linux side) -> stop the command too.
    let code = loop {
        if let Some(s) = child.try_wait()? {
            break s.code().unwrap_or(1);
        }
        if gone.load(Relaxed) {
            let _ = child.kill();
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let _ = t1.join();
    let _ = t2.join();
    Ok(Some(code))
}

// ------------------------------------------------------------------ client

/// Sessions to try, best first: the physical console, then any other active (RDP) session.
fn candidate_sessions() -> Vec<u32> {
    let mut v = Vec::new();
    let console = unsafe { WTSGetActiveConsoleSessionId() };
    if console != u32::MAX {
        v.push(console);
    }
    unsafe {
        let mut p: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut n = 0u32;
        if WTSEnumerateSessionsW(None, 0, 1, &mut p, &mut n).is_ok() {
            for s in std::slice::from_raw_parts(p, n as usize) {
                if s.State == WTSActive && !v.contains(&s.SessionId) {
                    v.push(s.SessionId);
                }
            }
            WTSFreeMemory(p as *mut c_void);
        }
    }
    v
}

static LAST_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Pid of the agent that answers right now (None if none).
fn agent_pid() -> Option<u32> {
    connect().ok().map(|_| LAST_PID.load(std::sync::atomic::Ordering::Relaxed))
}

/// Connect to an agent owned by the current user. Returns (pipe, session).
fn connect() -> Result<(File, u32)> {
    let me = user_sid(None)?;
    let mut seen_other_user = false;
    for s in candidate_sessions() {
        let name = pipe_name(s);
        let mut f = None;
        for _ in 0..20 {
            match OpenOptions::new().read(true).write(true).open(&name) {
                Ok(x) => {
                    f = Some(x);
                    break;
                }
                // all instances busy: the agent is creating the next one
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => crate::util::sleep_ms(25),
                Err(_) => break,
            }
        }
        let Some(f) = f else {
            debug!("agent: no agent in session {s}");
            continue;
        };
        let mut pid = 0u32;
        unsafe { GetNamedPipeServerProcessId(HANDLE(f.as_raw_handle()), &mut pid)? };
        let owner = user_sid(Some(pid)).unwrap_or_default();
        if owner != me {
            warn!("agent: pipe in session {s} is served by pid {pid} running as {owner}, not {me}; ignoring");
            seen_other_user = true;
            continue;
        }
        debug!("agent: connected to session {s} (agent pid {pid})");
        LAST_PID.store(pid, std::sync::atomic::Ordering::Relaxed);
        return Ok((f, s));
    }
    if seen_other_user {
        bail!("the desktop is logged in as a different user; log in as yourself (ncmd only relays to your own session)");
    }
    bail!(
        "this command needs the desktop, but this is a non-interactive session (SSH / service) and no \
         ncmd agent is running in a logged-in session. On that PC run `ncmd install` once and log in"
    )
}

/// Forward `args` to the desktop agent; prints its output, returns its exit code.
pub fn relay(args: &[String]) -> Result<i32> {
    let (mut pipe, session) = connect()?;
    // `-` means stdin for clip set / script: read it here, the agent's child gets a copy
    let stdin = if args.iter().any(|a| a == "-") && !std::io::stdin().is_terminal() {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Some(s)
    } else {
        None
    };
    let req = Request {
        args: args.to_vec(),
        cwd: std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default(),
        stdin,
        quit: false,
        restart: None,
        exe: std::env::current_exe().ok().map(|p| p.display().to_string()),
        hotkeys_reload: false,
    };
    debug!("agent: relaying {:?} to session {session}", req.args);
    let mut line = serde_json::to_vec(&req)?;
    line.push(b'\n');
    pipe.write_all(&line)?;
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    loop {
        let (kind, data) = read_frame(&mut pipe).context("agent closed the connection")?;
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
            _ => bail!("bad frame from agent"),
        }
    }
}

/// `ncmd agent status`: (running?, text).
pub fn status() -> (bool, String) {
    let auto = if crate::install::autostart() { "on" } else { "off" };
    match connect() {
        Ok((_, s)) => (true, format!("agent running in session {s} (this process: session {}); autostart at logon: {auto}", current_session())),
        Err(_) => (false, format!("no agent running — start it with `ncmd agent start`; autostart at logon: {auto}")),
    }
}

/// Ask the running agent to reload hotkeys. None if no agent is running.
pub fn reload_hotkeys() -> Option<String> {
    let (mut pipe, _) = connect().ok()?;
    let mut line = serde_json::to_vec(&Request { hotkeys_reload: true, ..Default::default() }).ok()?;
    line.push(b'\n');
    pipe.write_all(&line).ok()?;
    let mut out = String::new();
    loop {
        match read_frame(&mut pipe).ok()? {
            (1, d) => out.push_str(&String::from_utf8_lossy(&d)),
            (3, _) => return Some(out),
            _ => return None,
        }
    }
}

/// `ncmd agent stop`: ask the agent in this user's session to exit.
pub fn stop() -> Result<()> {
    let (mut pipe, s) = connect()?;
    let req = Request { quit: true, ..Default::default() };
    let mut line = serde_json::to_vec(&req)?;
    line.push(b'\n');
    pipe.write_all(&line)?;
    let _ = pipe.read(&mut [0u8; 1]);
    drop(pipe);
    wait_gone();
    eprintln!("agent in session {s} stopped");
    Ok(())
}

/// Ask a running agent to restart from `exe` (used when upgrading over SSH). False if none is running.
pub fn restart_from(exe: &std::path::Path) -> bool {
    let t = std::time::Instant::now();
    let Some(old) = agent_pid() else { return false };
    debug!("agent: found running agent {old} after {} ms", t.elapsed().as_millis());
    let Ok((mut pipe, _)) = connect() else { return false };
    let req = Request { restart: Some(exe.display().to_string()), ..Default::default() };
    let Ok(mut line) = serde_json::to_vec(&req) else { return false };
    line.push(b'\n');
    if pipe.write_all(&line).is_err() {
        return false;
    }
    let _ = pipe.read(&mut [0u8; 1]);
    drop(pipe);
    // wait for the *new* agent (first launch of a fresh exe can be slow: antivirus scan)
    debug!("agent: restart requested after {} ms", t.elapsed().as_millis());
    let r = wait_for_agent(|p| p != old);
    debug!("agent: new agent up={r} after {} ms", t.elapsed().as_millis());
    r
}

/// Poll up to 30 s until an agent answers whose pid satisfies `ok`.
fn wait_for_agent(ok: impl Fn(u32) -> bool) -> bool {
    for _ in 0..300 {
        if agent_pid().is_some_and(&ok) {
            return true;
        }
        crate::util::sleep_ms(100);
    }
    false
}

/// Stop this user's agent if one is running; silent.
pub fn stop_quiet() -> Result<()> {
    let (mut pipe, _) = connect()?;
    let mut line = serde_json::to_vec(&Request { quit: true, ..Default::default() })?;
    line.push(b'\n');
    pipe.write_all(&line)?;
    let _ = pipe.read(&mut [0u8; 1]);
    drop(pipe);
    wait_gone();
    Ok(())
}

/// After asking an agent to quit: wait until its pipe no longer answers (max 3 s).
fn wait_gone() {
    for _ in 0..60 {
        if connect().is_err() {
            return;
        }
        crate::util::sleep_ms(50);
    }
}

fn session_user(session: u32) -> Option<String> {
    let q = |class| unsafe {
        let mut p = PWSTR::null();
        let mut n = 0u32;
        WTSQuerySessionInformationW(None, session, class, &mut p, &mut n).ok()?;
        let s = p.to_string().ok();
        WTSFreeMemory(p.0 as *mut c_void);
        s
    };
    let user = q(WTSUserName)?;
    if user.is_empty() {
        return None;
    }
    Some(format!("{}\\{user}", q(WTSDomainName).unwrap_or_default()))
}

/// String SID of an account name like "PC\\user" (names differ by context: an SSH session may say
/// WORKGROUP\\user where Windows says PCNAME\\user, so accounts are compared by SID).
fn account_sid(account: &str) -> Option<String> {
    unsafe {
        let (mut sid_len, mut dom_len) = (0u32, 0u32);
        let mut use_ = SID_NAME_USE::default();
        let name = h(account);
        let _ = LookupAccountNameW(PCWSTR::null(), &name, None, &mut sid_len, None, &mut dom_len, &mut use_);
        if sid_len == 0 {
            return None;
        }
        let mut sid = vec![0u8; sid_len as usize];
        let mut dom = vec![0u16; dom_len.max(1) as usize];
        LookupAccountNameW(PCWSTR::null(), &name, Some(PSID(sid.as_mut_ptr() as *mut c_void)), &mut sid_len, Some(PWSTR(dom.as_mut_ptr())), &mut dom_len, &mut use_).ok()?;
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(PSID(sid.as_mut_ptr() as *mut c_void), &mut s).ok()?;
        let out = s.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(s.0 as *mut c_void)));
        out
    }
}

/// From a session without a desktop (SSH): start the agent in the desktop session of the same
/// user, via a one-shot Task Scheduler task with an interactive logon (no password, no prompt).
pub fn start_in_desktop(exe: &std::path::Path) -> Result<u32> {
    let me_sid = user_sid(None)?;
    let me = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
    let (session, account) = candidate_sessions()
        .into_iter()
        .filter_map(|s| session_user(s).map(|u| (s, u)))
        .find(|(_, u)| account_sid(u).is_some_and(|sid| sid == me_sid))
        .with_context(|| {
            let who: Vec<String> = candidate_sessions().into_iter().filter_map(session_user).collect();
            if who.is_empty() {
                "nobody is logged in to the desktop; the agent will start when you log in".to_string()
            } else {
                format!("the desktop is logged in as {}, not {me}; the agent will start when you log in", who.join(", "))
            }
        })?;
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let tr = format!(r#""{sysroot}\System32\conhost.exe" --headless "{}" agent run"#, exe.display());
    let name = format!("ncmd agent start {}", std::process::id());
    let run = |args: &[&str]| -> Result<()> {
        let o = Command::new("schtasks.exe").args(args).creation_flags(CREATE_NO_WINDOW).output()?;
        debug!("agent: schtasks {args:?} -> {} {}", o.status, String::from_utf8_lossy(&o.stderr).trim());
        if !o.status.success() {
            bail!("schtasks {}: {}", args[0], String::from_utf8_lossy(&o.stderr).trim());
        }
        Ok(())
    };
    run(&["/create", "/f", "/tn", &name, "/tr", &tr, "/sc", "once", "/st", "23:59", "/it", "/ru", &account])?;
    let r = run(&["/run", "/tn", &name]);
    // wait until it answers, then remove the task
    let up = r.is_ok() && wait_for_agent(|_| true);
    let _ = run(&["/delete", "/f", "/tn", &name]);
    r?;
    if !up {
        bail!("started the agent in session {session}, but it doesn't answer");
    }
    Ok(session)
}

/// Start the agent detached in the current desktop session, without a console window.
pub fn spawn_detached(exe: &std::path::Path) -> Result<()> {
    crate::util::stdio_not_inheritable();
    Command::new(exe)
        .args(["agent", "run"])
        .env_remove(RELAYED_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("start agent")?;
    Ok(())
}
