//! The Linux desktop agent: runs in the graphical session and does there what an SSH session
//! can't (windows, input, clipboard, dialogs, power through polkit …), serves LAN remote control
//! (common/remote.rs) and `ncmd root` (pty.rs), and owns the hotkeys (hotkey.rs).
//!
//! Local relay: a unix socket at $XDG_RUNTIME_DIR/ncmd-agent.sock (that directory is the user's
//! own, mode 0700). Both ends check the other's uid with SO_PEERCRED, so another account can't
//! use or impersonate the agent. Same request/frame format as the Windows named pipe
//! (common/agentio.rs).

pub mod hotkey;
pub mod pty;

use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};

pub use crate::common::agentio::{FrameSink, Request, Sink, relayed, run_command};
use crate::common::agentio::{RELAYED_ENV, print_frames, read_frame, write_frame};
pub use crate::common::remote;

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", uid())))
}

fn socket_path() -> PathBuf {
    runtime_dir().join("ncmd-agent.sock")
}

/// This process can reach a graphical session (false in a plain SSH login).
pub fn has_desktop() -> bool {
    ["WAYLAND_DISPLAY", "DISPLAY"].iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

/// (pid, uid) of the process on the other end of a unix socket.
fn peer(s: &UnixStream) -> Option<(i32, u32)> {
    let mut c = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut c as *mut _ as *mut _, &mut len) };
    (r == 0).then_some((c.pid, c.uid))
}

/// The ncmd the agent should run from: the installed copy if there is one.
pub fn agent_exe() -> PathBuf {
    crate::linux::setup::installed().unwrap_or_else(|| current_exe())
}

/// current_exe without the " (deleted)" the kernel appends after `ncmd update` replaced the file.
fn current_exe() -> PathBuf {
    let p = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ncmd"));
    let s = p.to_string_lossy();
    match s.strip_suffix(" (deleted)") {
        Some(t) => PathBuf::from(t),
        None => p,
    }
}

// ------------------------------------------------------------------ autostart

fn autostart_file() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .context("$HOME not set")?;
    Ok(base.join("autostart").join("ncmd-agent.desktop"))
}

/// Autostart is on while the XDG autostart entry exists; `agent run --logon` (also what the
/// compositor lines use) exits at once when it doesn't.
pub fn autostart() -> bool {
    autostart_file().is_ok_and(|p| p.exists())
}

pub fn set_autostart(on: bool) -> Result<()> {
    let p = autostart_file()?;
    if on {
        std::fs::create_dir_all(p.parent().unwrap())?;
        let exe = agent_exe();
        std::fs::write(
            &p,
            format!(
                "[Desktop Entry]\nType=Application\nName=ncmd agent\nComment=Runs ncmd commands from SSH and other PCs in this desktop session\nExec=\"{}\" agent run --logon\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
                exe.display()
            ),
        )
        .with_context(|| format!("write {}", p.display()))?;
    } else if p.exists() {
        std::fs::remove_file(&p)?;
    }
    Ok(())
}

/// Compositors that don't read XDG autostart: (name, config file, line to add) when the line is
/// missing from the config.
pub fn compositor_autostart_hint() -> Option<(&'static str, PathBuf, String)> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let exe = agent_exe().display().to_string();
    // from SSH this process has no compositor variables: go by the live sockets
    let wm = compositor_sockets().first().map(|x| x.0).unwrap_or_else(crate::linux::wm::detect);
    let (name, file, line) = match wm {
        crate::linux::wm::Wm::Hyprland => {
            let lua = home.join(".config/hypr/hyprland.lua");
            if lua.exists() {
                ("Hyprland", lua, format!("hl.on(\"hyprland.start\", function() hl.exec_cmd(\"{exe} agent run --logon\") end)"))
            } else {
                ("Hyprland", home.join(".config/hypr/hyprland.conf"), format!("exec-once = {exe} agent run --logon"))
            }
        }
        crate::linux::wm::Wm::Sway => ("sway", home.join(".config/sway/config"), format!("exec {exe} agent run --logon")),
        crate::linux::wm::Wm::Niri => ("niri", home.join(".config/niri/config.kdl"), format!("spawn-at-startup \"{exe}\" \"agent\" \"run\" \"--logon\"")),
        _ => return None,
    };
    let present = std::fs::read_to_string(&file).is_ok_and(|s| s.lines().any(|l| !l.trim_start().starts_with(['#', '/', '-']) && l.contains("agent") && l.contains("run")));
    (!present).then_some((name, file, line))
}

// ------------------------------------------------------------------ server

/// `ncmd agent run` — serve until the session ends (or `ncmd agent stop`).
pub fn serve(logon: bool) -> Result<()> {
    if logon && !autostart() {
        info!("agent: autostart is off; not starting at logon");
        return Ok(());
    }
    if !has_desktop() {
        bail!("the agent must run inside the desktop session (start it with `ncmd agent start`)");
    }
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        // during a restart the old agent may take a moment to exit
        let mut freed = false;
        for _ in 0..50 {
            crate::util::sleep_ms(100);
            if UnixStream::connect(&path).is_err() {
                freed = true;
                break;
            }
        }
        if !freed {
            bail!("another ncmd agent is already running in this session");
        }
    }
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path).with_context(|| format!("listen on {}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    info!("agent: listening on {} ({})", path.display(), crate::linux::wm::name(crate::linux::wm::detect()));
    // run detached from whatever terminal started us; a closed terminal must not kill the agent
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    hotkey::start();
    remote::start_listeners();
    crate::common::clipsync::start();
    for s in l.incoming() {
        let Ok(s) = s else { continue };
        match peer(&s) {
            Some((_, u)) if u == uid() => {}
            other => {
                warn!("agent: refused a connection from {other:?}");
                continue;
            }
        }
        std::thread::spawn(move || {
            if let Err(e) = handle(s) {
                warn!("agent: request failed: {e:#}");
            }
        });
    }
    Ok(())
}

fn handle(conn: UnixStream) -> Result<()> {
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line)?;
    if line.trim().is_empty() {
        return Ok(()); // a status probe: connected and hung up
    }
    let req: Request = serde_json::from_str(&line).context("bad request")?;
    let mut c = conn;
    if req.quit {
        info!("agent: stop requested");
        hotkey::shutdown();
        let _ = std::fs::remove_file(socket_path());
        std::process::exit(0);
    }
    if req.hotkeys_reload {
        let report = hotkey::reload_and_report();
        write_frame(&mut c, 1, format!("{report}\n").as_bytes())?;
        write_frame(&mut c, 3, &0i32.to_le_bytes())?;
        return Ok(());
    }
    if let Some(exe) = &req.restart {
        info!("agent: restarting from {exe}");
        hotkey::shutdown();
        let _ = std::fs::remove_file(socket_path());
        spawn_detached(Path::new(exe), &[])?;
        std::process::exit(0);
    }
    debug!("agent: run {:?} in {}", req.args, req.cwd);
    // the caller's ncmd (same user, so no privilege is gained); else our own
    let exe = req.exe.as_deref().map(PathBuf::from).filter(|p| p.is_file()).unwrap_or_else(current_exe);
    let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // the client sends nothing after its request: EOF means it hung up (Ctrl+C) -> stop the command
    {
        let gone = gone.clone();
        let mut r = c.try_clone()?;
        std::thread::spawn(move || {
            let _ = r.read(&mut [0u8; 1]);
            gone.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }
    let sink: Sink = Arc::new(Mutex::new(c));
    if let Some(code) = run_command(&exe, &req.args, Some(Path::new(&req.cwd)), req.stdin, sink.clone(), gone)? {
        sink.lock().unwrap().frame(3, &code.to_le_bytes())?;
    }
    Ok(())
}

// ------------------------------------------------------------------ client

/// Connect to this user's agent (checking that it really runs as us).
fn connect() -> Result<(UnixStream, i32)> {
    let s = UnixStream::connect(socket_path()).map_err(|_| {
        anyhow::anyhow!("no ncmd agent is running in your desktop session — start it with `ncmd agent start` (or log in to the desktop)")
    })?;
    match peer(&s) {
        Some((pid, u)) if u == uid() => Ok((s, pid)),
        other => bail!("the agent socket is served by {other:?}, not by you; ignoring it"),
    }
}

fn send(s: &mut UnixStream, req: &Request) -> Result<()> {
    s.write_all(&req.line()?)?;
    Ok(())
}

/// Forward `args` to the desktop agent; prints its output, returns its exit code.
pub fn relay(args: &[String]) -> Result<i32> {
    let (mut s, pid) = connect()?;
    // `-` means stdin for clip set / script: read it here, the agent's child gets a copy
    let stdin = if let Some(pw) = ncmd_client::secret_for(args, "this PC")? {
        Some(pw)
    } else if args.iter().any(|a| a == "-") && !std::io::stdin().is_terminal() {
        let mut t = String::new();
        std::io::stdin().read_to_string(&mut t)?;
        Some(t)
    } else {
        None
    };
    debug!("agent: relaying {args:?} to agent {pid}");
    let req = Request {
        args: args.to_vec(),
        cwd: std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default(),
        stdin,
        exe: Some(current_exe().display().to_string()),
        ..Default::default()
    };
    send(&mut s, &req)?;
    print_frames(&mut s)
}

/// Is an agent up? (the probe connects and hangs up)
pub fn running() -> Option<i32> {
    connect().ok().map(|(_, pid)| pid)
}

pub fn status() -> (bool, String) {
    let auto = if autostart() { "on" } else { "off" };
    match running() {
        Some(pid) => (true, format!("agent running (pid {pid}, {}); autostart at login: {auto}", socket_path().display())),
        None => (false, format!("no agent running — start it with `ncmd agent start`; autostart at login: {auto}")),
    }
}

pub fn reload_hotkeys() -> Option<String> {
    let (mut s, _) = connect().ok()?;
    send(&mut s, &Request { hotkeys_reload: true, ..Default::default() }).ok()?;
    let mut out = String::new();
    loop {
        match read_frame(&mut s).ok()? {
            (1, d) => out.push_str(&String::from_utf8_lossy(&d)),
            (3, _) => return Some(out),
            _ => return None,
        }
    }
}

fn wait_gone() {
    for _ in 0..60 {
        if running().is_none() {
            return;
        }
        crate::util::sleep_ms(50);
    }
}

pub fn stop() -> Result<()> {
    let (mut s, pid) = connect()?;
    send(&mut s, &Request { quit: true, ..Default::default() })?;
    let _ = s.read(&mut [0u8; 1]);
    wait_gone();
    eprintln!("agent (pid {pid}) stopped");
    Ok(())
}

pub fn stop_quiet() {
    if let Ok((mut s, _)) = connect()
        && send(&mut s, &Request { quit: true, ..Default::default() }).is_ok()
    {
        let _ = s.read(&mut [0u8; 1]);
        wait_gone();
    }
}

/// Ask a running agent to restart from `exe` (new settings / new version). False if none runs.
pub fn restart_from(exe: &Path) -> bool {
    let Some(old) = running() else { return false };
    let Ok((mut s, _)) = connect() else { return false };
    if send(&mut s, &Request { restart: Some(exe.display().to_string()), ..Default::default() }).is_err() {
        return false;
    }
    let _ = s.read(&mut [0u8; 1]);
    wait_for_agent(|p| p != old)
}

fn wait_for_agent(ok: impl Fn(i32) -> bool) -> bool {
    for _ in 0..100 {
        if running().is_some_and(&ok) {
            return true;
        }
        crate::util::sleep_ms(100);
    }
    false
}

/// Start `exe agent run` in its own session, detached from this terminal.
fn spawn_detached(exe: &Path, env: &[(String, String)]) -> Result<()> {
    let mut c = Command::new(exe);
    c.args(["agent", "run"]).env_remove(RELAYED_ENV).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    for (k, v) in env {
        c.env(k, v);
    }
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    c.spawn().context("start agent")?;
    Ok(())
}

// ------------------------------------------------------------------ finding the desktop from SSH

/// Live compositor IPC sockets in the runtime dir, newest first: (kind, env var, value).
fn compositor_sockets() -> Vec<(crate::linux::wm::Wm, &'static str, String, std::time::SystemTime)> {
    use crate::linux::wm::Wm;
    let rt = runtime_dir();
    let live = |p: &Path| UnixStream::connect(p).is_ok();
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(rt.join("hypr")) {
        for e in rd.flatten() {
            let sock = e.path().join(".socket.sock");
            if live(&sock) {
                v.push((Wm::Hyprland, "HYPRLAND_INSTANCE_SIGNATURE", e.file_name().to_string_lossy().to_string(), mtime(&sock)));
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(&rt) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            let p = e.path();
            if n.starts_with("niri.") && n.ends_with(".sock") && live(&p) {
                v.push((Wm::Niri, "NIRI_SOCKET", p.display().to_string(), mtime(&p)));
            } else if n.starts_with("sway-ipc.") && n.ends_with(".sock") && live(&p) {
                v.push((Wm::Sway, "SWAYSOCK", p.display().to_string(), mtime(&p)));
            }
        }
    }
    v.sort_by(|a, b| b.3.cmp(&a.3));
    v
}

/// Environment of one of this user's processes that runs in the graphical session (X11 / GNOME /
/// KDE …): its WAYLAND_DISPLAY / DISPLAY / XAUTHORITY / DBUS address.
fn desktop_env_from_procs() -> Option<Vec<(String, String)>> {
    const KEYS: [&str; 7] = ["WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY", "DBUS_SESSION_BUS_ADDRESS", "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE", "XDG_SESSION_DESKTOP"];
    let me = uid();
    for e in std::fs::read_dir("/proc").ok()?.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        if pid == std::process::id() {
            continue;
        }
        let Ok(md) = std::fs::metadata(e.path()) else { continue };
        if std::os::unix::fs::MetadataExt::uid(&md) != me {
            continue;
        }
        let Ok(raw) = std::fs::read(e.path().join("environ")) else { continue };
        let vars: Vec<(String, String)> = raw
            .split(|b| *b == 0)
            .filter_map(|kv| {
                let s = String::from_utf8_lossy(kv);
                let (k, v) = s.split_once('=')?;
                KEYS.contains(&k).then(|| (k.to_string(), v.to_string()))
            })
            .collect();
        // a process of an SSH login inherits nothing of the sort; one with a display is in the desktop
        if vars.iter().any(|(k, v)| (k == "WAYLAND_DISPLAY" || k == "DISPLAY") && !v.is_empty()) {
            return Some(vars);
        }
    }
    None
}

/// From SSH (no desktop here): start the agent inside the logged-in desktop session. Through the
/// compositor's IPC when there is one (the agent is then the compositor's child, in the right
/// session for polkit), else detached with the desktop's environment.
pub fn start_in_desktop(exe: &Path) -> Result<String> {
    use crate::linux::wm::Wm;
    let cmd = format!("{} agent run", sh_quote(&exe.display().to_string()));
    let rt = runtime_dir().display().to_string();
    if let Some((wm, var, val, _)) = compositor_sockets().into_iter().next() {
        let mut c = match wm {
            Wm::Hyprland => {
                let mut c = Command::new("hyprctl");
                // Lua-config Hyprland (0.57+) or classic dispatchers
                let lua = Command::new("hyprctl").args(["dispatch", "hl.dsp.no_op()"]).env(var, &val).env("XDG_RUNTIME_DIR", &rt).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "ok");
                if lua {
                    c.args(["dispatch", &format!("hl.dsp.exec_cmd(\"{}\")", cmd.replace('\\', "\\\\").replace('"', "\\\""))]);
                } else {
                    c.args(["dispatch", "exec", &cmd]);
                }
                c
            }
            Wm::Niri => {
                let mut c = Command::new("niri");
                c.args(["msg", "action", "spawn", "--"]).arg(exe).args(["agent", "run"]);
                c
            }
            _ => {
                let mut c = Command::new("swaymsg");
                c.args(["exec", &cmd]);
                c
            }
        };
        let o = c.env(var, &val).env("XDG_RUNTIME_DIR", &rt).output().context("talk to the compositor")?;
        if !o.status.success() {
            bail!("{}: {}", crate::linux::wm::name(wm), String::from_utf8_lossy(&o.stderr).trim());
        }
        if !wait_for_agent(|_| true) {
            bail!("asked {} to start the agent, but it doesn't answer (see `ncmd log`)", crate::linux::wm::name(wm));
        }
        return Ok(crate::linux::wm::name(wm).to_string());
    }
    let env = desktop_env_from_procs().context("nobody is logged in to a desktop as you; the agent starts when you log in (`ncmd agent autostart on`)")?;
    spawn_detached(exe, &env)?;
    if !wait_for_agent(|_| true) {
        bail!("started the agent, but it doesn't answer (see `ncmd log`)");
    }
    Ok(env.iter().find(|(k, _)| k == "XDG_CURRENT_DESKTOP").map_or("desktop".into(), |(_, v)| v.clone()))
}

/// Without an agent: borrow the desktop session's variables so a command run from SSH can still
/// reach the compositor / X server / session bus.
pub fn import_desktop_env() -> bool {
    if let Some((_, var, val, _)) = compositor_sockets().into_iter().next() {
        let rt = runtime_dir();
        let wl = std::fs::read_dir(&rt).ok().and_then(|rd| {
            let mut v: Vec<_> = rd
                .flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    n.starts_with("wayland-") && !n.ends_with(".lock") && UnixStream::connect(e.path()).is_ok()
                })
                .collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH)));
            v.first().map(|e| e.file_name().to_string_lossy().to_string())
        });
        // single-threaded at this point (called before dispatching)
        unsafe {
            std::env::set_var("XDG_RUNTIME_DIR", &rt);
            std::env::set_var(var, val);
            if let Some(w) = wl {
                std::env::set_var("WAYLAND_DISPLAY", w);
            }
        }
        return true;
    }
    if let Some(env) = desktop_env_from_procs() {
        for (k, v) in env {
            unsafe { std::env::set_var(k, v) };
        }
        return true;
    }
    false
}

/// Start the agent now: here if this is the desktop, else in the desktop session.
pub fn start() -> Result<String> {
    let exe = agent_exe();
    if has_desktop() {
        spawn_detached(&exe, &[])?;
        if !wait_for_agent(|_| true) {
            bail!("started the agent, but it doesn't answer (see `ncmd log`)");
        }
        Ok(format!("agent started ({})", exe.display()))
    } else {
        let where_ = start_in_desktop(&exe)?;
        Ok(format!("agent started in the {where_} session ({})", exe.display()))
    }
}

fn sh_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) { s.to_string() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}
