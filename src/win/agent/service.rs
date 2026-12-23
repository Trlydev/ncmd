//! The optional ncmd service (LocalSystem): what only SYSTEM can do, for the signed-in user.
//!
//! - `ncmd unlock`: Windows' sign-in screen only takes input from SYSTEM. The service checks the
//!   password with Windows (LogonUser; a PIN can't be checked that way and is typed as given),
//!   then starts a short-lived helper on the sign-in desktop that types it, and confirms the
//!   session unlocked. The password is never stored.
//! - `ncmd admin <command>` (only after `ncmd agent service on --allow-admin`): runs the command
//!   with the caller's own elevated token, without a UAC prompt.
//!
//! Set up from an elevated terminal: `ncmd agent service on`. It runs from its own copy in
//! Program Files (only admins can replace it) and is reached through `\\.\pipe\ncmd-service`;
//! every request is checked against the identity of the process that sent it.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::Services::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::core::{PCWSTR, PWSTR};

use crate::common::agentio::{print_frames, write_frame};
use crate::util::h;

const NAME: &str = "ncmd";
const PIPE: &str = r"\\.\pipe\ncmd-service";
const PREFS: &str = r"HKLM\Software\ncmd";

#[derive(Serialize, Deserialize, Default)]
struct Req {
    op: String,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    stdin: Option<String>,
}

// ------------------------------------------------------------------ client side

fn connect() -> Result<File> {
    for _ in 0..40 {
        match OpenOptions::new().read(true).write(true).open(PIPE) {
            Ok(f) => return Ok(f),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => crate::util::sleep_ms(25),
            Err(_) => break,
        }
    }
    bail!("this needs the ncmd service, which isn't running — set it up once from an elevated terminal: ncmd agent service on")
}

fn call(req: &Req) -> Result<i32> {
    let mut p = connect()?;
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    p.write_all(&line)?;
    print_frames(&mut p)
}

pub fn unlock(password: String) -> Result<i32> {
    call(&Req { op: "unlock".into(), password: Some(password), ..Default::default() })
}

/// Windows Update installs through the service (SYSTEM): returns its summary line.
pub fn install_updates(ids: Vec<String>) -> Result<String> {
    let mut p = connect()?;
    let mut line = serde_json::to_vec(&Req { op: "updates".into(), args: ids, ..Default::default() })?;
    line.push(b'\n');
    p.write_all(&line)?;
    let (mut out, mut err) = (String::new(), String::new());
    loop {
        let (k, d) = crate::common::agentio::read_frame(&mut p).context("the service closed the connection")?;
        match k {
            1 => out.push_str(&String::from_utf8_lossy(&d)),
            2 => err.push_str(&String::from_utf8_lossy(&d)),
            3 if d.len() == 4 => {
                if i32::from_le_bytes([d[0], d[1], d[2], d[3]]) == 0 {
                    return Ok(out.trim().to_string());
                }
                bail!("{}", err.trim().trim_start_matches("ncmd: "));
            }
            _ => bail!("bad answer from the service"),
        }
    }
}

/// Is the service there to do something for us?
pub fn reachable() -> bool {
    call_quiet("ping").is_ok()
}

fn call_quiet(op: &str) -> Result<()> {
    let mut p = connect()?;
    let mut line = serde_json::to_vec(&Req { op: op.into(), ..Default::default() })?;
    line.push(b'\n');
    p.write_all(&line)?;
    while crate::common::agentio::read_frame(&mut p)?.0 != 3 {}
    Ok(())
}

/// A GPU / chipset maker's installer through the service (SYSTEM); it re-checks the signature.
pub fn install_driver(file: &Path, source: &str) -> Result<String> {
    let mut p = connect()?;
    let mut line = serde_json::to_vec(&Req { op: "driver".into(), args: vec![file.display().to_string(), source.to_string()], ..Default::default() })?;
    line.push(b'\n');
    p.write_all(&line)?;
    let (mut out, mut err) = (String::new(), String::new());
    loop {
        let (k, d) = crate::common::agentio::read_frame(&mut p).context("the service closed the connection")?;
        match k {
            1 => out.push_str(&String::from_utf8_lossy(&d)),
            2 => err.push_str(&String::from_utf8_lossy(&d)),
            3 if d.len() == 4 => {
                if i32::from_le_bytes([d[0], d[1], d[2], d[3]]) == 0 {
                    return Ok(out.trim().to_string());
                }
                bail!("{}", err.trim().trim_start_matches("ncmd: "));
            }
            _ => bail!("bad answer from the service"),
        }
    }
}

pub fn admin(args: Vec<String>) -> Result<i32> {
    let stdin = if args.iter().any(|a| a == "-") && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Some(s)
    } else {
        None
    };
    let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
    call(&Req { op: "admin".into(), args, cwd, stdin, ..Default::default() })
}

// ------------------------------------------------------------------ setup (elevated)

fn service_dir() -> PathBuf {
    PathBuf::from(std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into())).join("ncmd").join("service")
}

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn manager(access: u32) -> Result<Sc> {
    Ok(Sc(unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }.context("open the service manager (needs an elevated terminal)")?))
}

fn open(access: u32) -> Option<Sc> {
    let m = manager(SC_MANAGER_CONNECT).ok()?;
    unsafe { OpenServiceW(m.0, &h(NAME), access) }.ok().map(Sc)
}

fn state() -> Option<SERVICE_STATUS_CURRENT_STATE> {
    let s = open(SERVICE_QUERY_STATUS)?;
    let mut st = SERVICE_STATUS::default();
    unsafe { QueryServiceStatus(s.0, &mut st) }.ok()?;
    Some(st.dwCurrentState)
}

fn stop_and_wait(s: &Sc) {
    let mut st = SERVICE_STATUS::default();
    unsafe {
        let _ = ControlService(s.0, SERVICE_CONTROL_STOP, &mut st);
    }
    for _ in 0..50 {
        if state().is_none_or(|x| x == SERVICE_STOPPED) {
            return;
        }
        crate::util::sleep_ms(100);
    }
}

pub fn allow_admin() -> bool {
    crate::reg::get(PREFS, "AllowAdmin").ok().and_then(|v| v.data.as_u64()) == Some(1)
}

/// Copy this exe to the service's place (the service must be stopped).
fn put_service_exe() -> Result<()> {
    let dir = service_dir();
    let exe = dir.join("ncmd.exe");
    std::fs::create_dir_all(&dir)?;
    // leftovers from earlier updates
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("old-")) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let me = std::env::current_exe()?;
    if me.canonicalize().ok() != exe.canonicalize().ok() {
        // the stopped service's process may still hold its exe for a moment: move it aside
        if exe.exists() && std::fs::remove_file(&exe).is_err() {
            std::fs::rename(&exe, dir.join(format!("old-{}.exe", std::process::id()))).with_context(|| format!("replace {}", exe.display()))?;
        }
        std::fs::copy(&me, &exe).with_context(|| format!("copy to {}", exe.display()))?;
    }
    Ok(())
}

fn start_and_wait(s: &Sc) -> Result<()> {
    unsafe { StartServiceW(s.0, None) }.context("start the service")?;
    for _ in 0..50 {
        if connect().is_ok() {
            break;
        }
        crate::util::sleep_ms(100);
    }
    Ok(())
}

/// `ncmd agent service on [--allow-admin]`
pub fn enable(allow_admin_cmds: bool) -> Result<String> {
    if !crate::util::is_elevated() {
        bail!("setting up the ncmd service needs an elevated terminal (or SSH as an admin)");
    }
    let dir = service_dir();
    let exe = dir.join("ncmd.exe");
    // stop a running one so its exe can be replaced
    if let Some(s) = open(SERVICE_STOP | SERVICE_QUERY_STATUS) {
        stop_and_wait(&s);
    }
    put_service_exe()?;
    let cmd = format!("\"{}\" agent service-run", exe.display());
    let m = manager(SC_MANAGER_ALL_ACCESS)?;
    let svc = unsafe {
        match OpenServiceW(m.0, &h(NAME), SERVICE_ALL_ACCESS) {
            Ok(s) => {
                ChangeServiceConfigW(s, SERVICE_WIN32_OWN_PROCESS, SERVICE_AUTO_START, SERVICE_ERROR_NORMAL, &h(&cmd), PCWSTR::null(), None, PCWSTR::null(), PCWSTR::null(), PCWSTR::null(), &h("ncmd helper"))?;
                s
            }
            Err(_) => CreateServiceW(
                m.0,
                &h(NAME),
                &h("ncmd helper"),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                &h(&cmd),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(), // LocalSystem
                PCWSTR::null(),
            )
            .context("create the service")?,
        }
    };
    let svc = Sc(svc);
    unsafe {
        let desc = h("Lets ncmd unlock the screen (ncmd unlock) and run admin commands for the signed-in user (ncmd admin)");
        let mut d = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(desc.as_ptr() as *mut u16) };
        let _ = ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_DESCRIPTION, Some(&mut d as *mut _ as *const c_void));
    }
    crate::reg::set(PREFS, "AllowAdmin", &[if allow_admin_cmds { "1" } else { "0" }.to_string()], crate::cli::types::RegType::Dword)?;
    // whose remote-control settings to use while nobody is signed in, and who signs in then
    let owner = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
    crate::reg::set(PREFS, "Owner", std::slice::from_ref(&owner), crate::cli::types::RegType::Sz)?;
    crate::reg::set(PREFS, "OwnerRemoteConfig", &[crate::common::remote::config_path()?.display().to_string()], crate::cli::types::RegType::Sz)?;
    start_and_wait(&svc)?;
    Ok(format!(
        "ncmd service running ({})\n  ncmd unlock works now; while nobody is signed in, other PCs can still sign in ({owner}) and use power commands{}",
        exe.display(),
        if allow_admin_cmds { "; ncmd admin <command> runs commands elevated without a prompt" } else { " (ncmd admin is off; --allow-admin turns it on)" }
    ))
}

/// `ncmd` for all users in Program Files; it can sit next to a Scoop install and come first on PATH.
fn system_copy() -> PathBuf {
    service_dir().parent().map(|d| d.join("ncmd.exe")).unwrap_or_default()
}

/// Every place in Program Files ncmd may be in; only administrators can change these.
pub fn admin_copies() -> [PathBuf; 2] {
    [system_copy(), service_dir().join("ncmd.exe")]
}

fn version_of(exe: &Path) -> Option<String> {
    use std::os::windows::process::CommandExt;
    let o = std::process::Command::new(exe).arg("--version").creation_flags(0x0800_0000).output().ok()?;
    String::from_utf8_lossy(&o.stdout).split_whitespace().last().map(str::to_string)
}

/// The admin-owned copies (the service's and the one for all users) that aren't `new` yet.
fn stale_copies(new: &Path) -> Vec<&'static str> {
    let Ok(want) = std::fs::read(new) else { return vec![] };
    let stale = |p: PathBuf| p.is_file() && std::fs::read(&p).map_or(true, |b| b != want);
    let mut v = Vec::new();
    if state().is_some() && stale(service_dir().join("ncmd.exe")) {
        v.push("service");
    }
    // never replaced by an older one
    if stale(system_copy()) && !version_of(&system_copy()).zip(version_of(new)).is_some_and(|(have, new)| ncmd_client::newer(&have, &new)) {
        v.push("Program Files copy");
    }
    v
}

/// After `ncmd install` / `update`: bring the service and the all-users copy to `new`. From a
/// normal terminal the running service does it, if `ncmd admin` is allowed.
pub fn refresh(new: &Path) {
    let stale = stale_copies(new);
    if stale.is_empty() {
        return;
    }
    let what = stale.join(" and ");
    let is_me = std::env::current_exe().is_ok_and(|m| m.canonicalize().ok() == new.canonicalize().ok());
    let r = if crate::util::is_elevated() {
        if is_me {
            refresh_here()
        } else {
            std::process::Command::new(new).args(["agent", "refresh"]).status().map(drop).map_err(Into::into)
        }
    } else if state() == Some(SERVICE_RUNNING) && allow_admin() {
        // not waited for: it restarts the very service that starts it
        let args = ["exec", "--show", "hidden", &new.display().to_string(), "agent", "refresh"].map(String::from).to_vec();
        admin(args).map(drop)
    } else {
        println!("{what}: still the previous version — run `ncmd update` once from an elevated terminal");
        return;
    };
    let mut left = stale_copies(new);
    for _ in 0..40 {
        if r.is_err() || (left.is_empty() && (state().is_none() || state() == Some(SERVICE_RUNNING))) {
            break;
        }
        crate::util::sleep_ms(500);
        left = stale_copies(new);
    }
    match r {
        Ok(()) if left.is_empty() => println!("{what}: updated"),
        Ok(()) => println!("{}: not updated — run `ncmd update` from an elevated terminal", left.join(" and ")),
        Err(e) => println!("{what}: not updated: {e:#}"),
    }
}

/// `ncmd agent refresh` (elevated, internal): this exe becomes the all-users copy and the service.
pub fn refresh_here() -> Result<()> {
    let me = std::env::current_exe()?;
    for what in stale_copies(&me) {
        if what == "service" {
            // only the file changes: the service's registration and settings stay untouched
            let svc = open(SERVICE_STOP | SERVICE_START | SERVICE_QUERY_STATUS).context("open the ncmd service")?;
            stop_and_wait(&svc);
            let put = put_service_exe();
            start_and_wait(&svc)?; // also after a failed copy: better the old version than none
            put?;
            continue;
        }
        let dst = system_copy();
        // it may be running: a running exe can be renamed, not overwritten
        let old = dst.with_file_name("ncmd.old.exe");
        if std::fs::remove_file(&old).is_err() && old.exists() {
            let _ = std::fs::rename(&old, dst.with_file_name(format!("ncmd.old-{}.exe", std::process::id())));
        }
        std::fs::rename(&dst, &old).with_context(|| format!("replace {}", dst.display()))?;
        if let Err(e) = std::fs::copy(&me, &dst) {
            let _ = std::fs::rename(&old, &dst);
            return Err(e).with_context(|| format!("write {}", dst.display()));
        }
        let _ = std::fs::remove_file(&old);
    }
    Ok(())
}

pub fn disable() -> Result<String> {
    if !crate::util::is_elevated() {
        bail!("removing the ncmd service needs an elevated terminal");
    }
    let Some(s) = open(SERVICE_ALL_ACCESS) else { return Ok("the ncmd service isn't installed".into()) };
    stop_and_wait(&s);
    unsafe { DeleteService(s.0) }.context("remove the service")?;
    drop(s);
    for v in ["AllowAdmin", "Owner", "OwnerRemoteConfig"] {
        let _ = crate::reg::delete_value(PREFS, v);
    }
    let _ = std::fs::remove_dir_all(service_dir());
    Ok("ncmd service removed".into())
}

pub fn status() -> String {
    match state() {
        None => "ncmd service: not installed (`ncmd agent service on` from an elevated terminal enables ncmd unlock / ncmd admin)".into(),
        Some(s) if s == SERVICE_RUNNING => format!("ncmd service: running; ncmd admin {}", if allow_admin() { "allowed" } else { "off" }),
        Some(_) => "ncmd service: installed but not running (`sc start ncmd` or `ncmd agent service on`)".into(),
    }
}

// ------------------------------------------------------------------ the service itself

static STOP: AtomicBool = AtomicBool::new(false);
static mut STATUS_HANDLE: SERVICE_STATUS_HANDLE = SERVICE_STATUS_HANDLE(std::ptr::null_mut());

fn report(state: SERVICE_STATUS_CURRENT_STATE) {
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        ..Default::default()
    };
    unsafe {
        let _ = SetServiceStatus(STATUS_HANDLE, &st);
    }
}

unsafe extern "system" fn control(ctrl: u32, _: u32, _: *mut c_void, _: *mut c_void) -> u32 {
    if ctrl == SERVICE_CONTROL_STOP || ctrl == SERVICE_CONTROL_SHUTDOWN {
        STOP.store(true, Relaxed);
        report(SERVICE_STOP_PENDING);
        // wake the pipe loop so it notices
        let _ = OpenOptions::new().read(true).write(true).open(PIPE);
    }
    NO_ERROR.0
}

unsafe extern "system" fn service_main(_: u32, _: *mut PWSTR) {
    unsafe {
        let Ok(hnd) = RegisterServiceCtrlHandlerExW(&h(NAME), Some(control), None) else { return };
        STATUS_HANDLE = hnd;
    }
    report(SERVICE_RUNNING);
    info!("service: running");
    if let Err(e) = serve() {
        error!("service: {e:#}");
    }
    report(SERVICE_STOPPED);
}

/// `ncmd agent service-run` (started by the service manager).
pub fn run() -> Result<()> {
    let name = h(NAME);
    let table = [SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_ptr() as *mut u16), lpServiceProc: Some(service_main) }, SERVICE_TABLE_ENTRYW::default()];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }.context("this is run by the Windows service manager (use `ncmd agent service on`)")?;
    Ok(())
}

fn reg_str(name: &str) -> Option<String> {
    crate::reg::get(PREFS, name).ok().and_then(|v| v.data.as_str().map(str::to_string)).filter(|s| !s.is_empty())
}

/// While nobody is signed in to the screen, answer remote control ourselves (sign-in and power
/// commands only); hand the port back to the user's agent as soon as someone signs in.
fn idle_listener() {
    use std::sync::Arc;
    let Some(cfg) = reg_str("OwnerRemoteConfig") else { return };
    crate::common::remote::use_config(PathBuf::from(cfg));
    let Ok(exe) = std::env::current_exe() else { return };
    let gate = Arc::new(crate::common::remote::Gate {
        allow: &["unlock", "shutdown", "reboot", "sleep", "hibernate", "abort-shutdown"],
        why: "nobody is signed in on that PC right now — `unlock` signs in; shutdown, reboot, sleep, hibernate and abort-shutdown work too",
        exe,
    });
    let mut active: Option<Arc<AtomicBool>> = None;
    while !STOP.load(Relaxed) {
        let nobody = crate::agent::session_user(unsafe { WTSGetActiveConsoleSessionId() }).is_none();
        match (nobody, &active) {
            (true, None) => {
                let busy = std::net::TcpStream::connect_timeout(&(std::net::Ipv4Addr::LOCALHOST, ncmd_proto::TCP_PORT).into(), std::time::Duration::from_millis(300)).is_ok();
                if !busy {
                    let stop = Arc::new(AtomicBool::new(false));
                    if crate::common::remote::start_listeners_until(stop.clone(), Some(gate.clone())) {
                        info!("service: nobody signed in — answering remote control");
                        active = Some(stop);
                    }
                }
            }
            (false, Some(st)) => {
                info!("service: someone signed in — leaving remote control to their agent");
                st.store(true, Relaxed);
                active = None;
            }
            _ => {}
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    if let Some(st) = active {
        st.store(true, Relaxed);
    }
}

fn serve() -> Result<()> {
    std::thread::spawn(idle_listener);
    // any signed-in user may connect; each request is checked against the caller's identity
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&h("D:P(A;;GRGW;;;AU)(A;;GA;;;SY)(A;;GA;;;BA)"), SDDL_REVISION_1, &mut sd, None)? };
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
    let name = h(PIPE);
    while !STOP.load(Relaxed) {
        let pipe = unsafe {
            CreateNamedPipeW(&name, PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 64 * 1024, 64 * 1024, 0, Some(&sa))
        };
        if pipe.is_invalid() {
            bail!("CreateNamedPipe: {}", windows::core::Error::from_win32());
        }
        let connected = unsafe { ConnectNamedPipe(pipe, None) };
        if let Err(e) = connected
            && e.code() != ERROR_PIPE_CONNECTED.to_hresult()
        {
            unsafe {
                let _ = CloseHandle(pipe);
            }
            continue;
        }
        if STOP.load(Relaxed) {
            break;
        }
        let conn = unsafe { File::from_raw_handle(pipe.0) };
        std::thread::spawn(move || {
            if let Err(e) = handle(conn) {
                warn!("service: {e:#}");
            }
        });
    }
    Ok(())
}

fn client_pid(f: &File) -> Result<u32> {
    let mut pid = 0u32;
    unsafe { GetNamedPipeClientProcessId(HANDLE(f.as_raw_handle()), &mut pid)? };
    Ok(pid)
}

fn handle(conn: File) -> Result<()> {
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line)?;
    if line.trim().is_empty() {
        return Ok(());
    }
    let req: Req = serde_json::from_str(&line).context("bad request")?;
    let pid = client_pid(&conn)?;
    let caller = crate::agent::user_sid(Some(pid)).context("who is asking")?;
    let mut c = conn;
    let r: Result<String> = match req.op.as_str() {
        "unlock" => unlock_for(&caller, req.password.as_deref().unwrap_or_default()),
        "admin" => {
            if !allow_admin() {
                Err(anyhow::anyhow!("ncmd admin is off on this PC (an admin can allow it: ncmd agent service on --allow-admin)"))
            } else {
                match run_admin(pid, &req, &mut c) {
                    Ok(code) => {
                        write_frame(&mut c, 3, &code.to_le_bytes())?;
                        return Ok(());
                    }
                    Err(e) => Err(e),
                }
            }
        }
        // installing official Windows updates is harmless for any signed-in user to ask for
        "updates" => {
            info!("service: installing {} Windows update(s) for {caller}", req.args.len());
            // request threads have no COM apartment yet
            let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
            crate::win::updates::install_ids_here(&req.args)
        }
        // a maker-signed driver installer: copied where only admins can write, signature checked
        // there (so it can't be swapped afterwards), then run as SYSTEM
        "driver" => (|| -> Result<String> {
            let (Some(src), Some(source)) = (req.args.first(), req.args.get(1)) else { bail!("bad driver request") };
            crate::win::vendor::installer_spec(source).context("unknown driver source")?;
            // drivers run in the kernel (and old signed ones can have holes): administrators only
            unsafe {
                let t = admin_token(pid).context("installing drivers")?;
                let _ = CloseHandle(t);
            }
            let dir = service_dir().join("drivers");
            std::fs::create_dir_all(&dir)?;
            let name = Path::new(src).file_name().context("bad file")?;
            let copy = dir.join(name);
            std::fs::copy(src, &copy).with_context(|| format!("copy {src}"))?;
            info!("service: driver install {} ({source}) for {caller}", copy.display());
            let r = crate::win::vendor::run_installer(&copy, source);
            let _ = std::fs::remove_file(&copy);
            r
        })(),
        "ping" => Ok("ok".into()),
        other => Err(anyhow::anyhow!("unknown request '{other}'")),
    };
    match r {
        Ok(msg) => {
            if !msg.is_empty() {
                write_frame(&mut c, 1, format!("{msg}\n").as_bytes())?;
            }
            write_frame(&mut c, 3, &0i32.to_le_bytes())?;
        }
        Err(e) => {
            write_frame(&mut c, 2, format!("ncmd: {e:#}\n").as_bytes())?;
            write_frame(&mut c, 3, &1i32.to_le_bytes())?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ unlock

/// Locked? (None: can't tell)
fn session_locked(session: u32) -> Option<bool> {
    unsafe {
        let mut p = PWSTR::null();
        let mut n = 0u32;
        WTSQuerySessionInformationW(None, session, WTSSessionInfoEx, &mut p, &mut n).ok()?;
        let info = &*(p.0 as *const WTSINFOEXW);
        let flags = if info.Level == 1 { info.Data.WTSInfoExLevel1.SessionFlags } else { -1 };
        WTSFreeMemory(p.0 as *mut c_void);
        match flags {
            0 => Some(true),  // WTS_SESSIONSTATE_LOCK
            1 => Some(false), // WTS_SESSIONSTATE_UNLOCK
            _ => None,
        }
    }
}

static FAILS: std::sync::Mutex<Vec<std::time::Instant>> = std::sync::Mutex::new(Vec::new());

const SYSTEM_SID: &str = "S-1-5-18";

fn unlock_for(caller: &str, password: &str) -> Result<String> {
    let session = unsafe { WTSGetActiveConsoleSessionId() };
    // nobody signed in: only our own remote listener (SYSTEM) may sign the owner in
    let (account, signin) = match crate::agent::session_user(session) {
        Some(a) => (a, false),
        None if caller == SYSTEM_SID => (reg_str("Owner").context("the service doesn't know whose account to sign in to (run `ncmd agent service on` again)")?, true),
        None => bail!("nobody is signed in on this PC's screen"),
    };
    if !signin && crate::agent::account_sid(&account).as_deref() != Some(caller) {
        bail!("only {account} can unlock their own session");
    }
    if !signin && session_locked(session) == Some(false) {
        return Ok("the screen isn't locked".into());
    }
    {
        let mut f = FAILS.lock().unwrap();
        f.retain(|t| t.elapsed() < std::time::Duration::from_secs(60));
        if f.len() >= 5 {
            bail!("too many wrong passwords — wait a minute");
        }
    }
    if password.is_empty() {
        bail!("no password given");
    }
    let (domain, user) = account.split_once('\\').unwrap_or(("", &account));
    let mut tok = HANDLE::default();
    let ok = unsafe { LogonUserW(&h(user), &h(domain), &h(password), LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT, &mut tok) };
    let pin_like = password.chars().all(|c| c.is_ascii_digit()) && (4..=16).contains(&password.len());
    match ok {
        Ok(()) => unsafe {
            let _ = CloseHandle(tok);
        },
        // a Windows Hello PIN can't be checked this way: type it as given
        Err(_) if pin_like => info!("service: input looks like a PIN; typing it unchecked"),
        Err(e) => {
            FAILS.lock().unwrap().push(std::time::Instant::now());
            crate::util::sleep_ms(1500);
            debug!("service: LogonUser: {e}");
            bail!("wrong password");
        }
    }
    type_on_signin_screen(session, password)?;
    if signin {
        for _ in 0..300 {
            if crate::agent::session_user(unsafe { WTSGetActiveConsoleSessionId() }).is_some() {
                info!("service: signed in {account}");
                return Ok(format!("signed in as {account}"));
            }
            crate::util::sleep_ms(100);
        }
        bail!("typed the password on the sign-in screen, but nobody signed in — is {account} the selected account there?");
    }
    for _ in 0..80 {
        if session_locked(session) == Some(false) {
            info!("service: session {session} unlocked");
            return Ok("unlocked".into());
        }
        crate::util::sleep_ms(100);
    }
    bail!("typed it on the sign-in screen, but the session is still locked{}", if pin_like { " (if you use a PIN there, give the PIN)" } else { "" })
}

/// Start `ncmd agent unlock-helper` as SYSTEM on the session's sign-in desktop; it types `text`.
fn type_on_signin_screen(session: u32, text: &str) -> Result<()> {
    unsafe {
        let mut me = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut me)?;
        let mut tok = HANDLE::default();
        let r = DuplicateTokenEx(me, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut tok);
        let _ = CloseHandle(me);
        r?;
        SetTokenInformation(tok, TokenSessionId, &session as *const u32 as *const c_void, 4)?;
        // the password goes through a pipe on stdin, never on a command line
        let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: true.into() };
        let (mut rd, mut wr) = (HANDLE::default(), HANDLE::default());
        CreatePipe(&mut rd, &mut wr, Some(&sa), 0)?;
        SetHandleInformation(wr, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
        let exe = std::env::current_exe()?;
        let mut cmd: Vec<u16> = format!("\"{}\" agent unlock-helper", exe.display()).encode_utf16().chain([0]).collect();
        let desk: Vec<u16> = "winsta0\\Winlogon".encode_utf16().chain([0]).collect();
        let si = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desk.as_ptr() as *mut u16),
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: rd,
            hStdOutput: INVALID_HANDLE_VALUE,
            hStdError: INVALID_HANDLE_VALUE,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessAsUserW(Some(tok), PCWSTR::null(), Some(PWSTR(cmd.as_mut_ptr())), None, None, true, CREATE_NO_WINDOW, None, PCWSTR::null(), &si, &mut pi);
        let _ = CloseHandle(rd);
        let _ = CloseHandle(tok);
        if let Err(e) = r {
            let _ = CloseHandle(wr);
            bail!("start the sign-in helper: {e}");
        }
        let mut w = File::from_raw_handle(wr.0);
        let _ = w.write_all(format!("{text}\n").as_bytes());
        drop(w);
        WaitForSingleObject(pi.hProcess, 20_000);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(pi.hProcess, &mut code);
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(pi.hThread);
        if code != 0 {
            bail!("the sign-in helper failed (exit {code}; see the service log)");
        }
    }
    Ok(())
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut i = INPUT { r#type: INPUT_KEYBOARD, ..Default::default() };
    i.Anonymous.ki = KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() };
    i
}

fn unicode(c: u16, up: bool) -> INPUT {
    let mut i = INPUT { r#type: INPUT_KEYBOARD, ..Default::default() };
    i.Anonymous.ki = KEYBDINPUT { wScan: c, dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() };
    i
}

fn send(inputs: &[INPUT]) {
    unsafe {
        SendInput(inputs, size_of::<INPUT>() as i32);
    }
    crate::util::sleep_ms(15);
}

/// `ncmd agent unlock-helper`: runs as SYSTEM on the sign-in desktop, types stdin's line.
pub fn unlock_helper() -> Result<()> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let text = line.trim_end_matches(['\r', '\n']);
    unsafe {
        if let Ok(d) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0)) {
            let _ = SetThreadDesktop(d);
        }
    }
    // a modifier tap lifts the lock-screen picture without typing anything
    send(&[key(VK_CONTROL, false), key(VK_CONTROL, true)]);
    crate::util::sleep_ms(1500);
    // clear whatever is in the box, type, Enter
    send(&[key(VK_CONTROL, false), key(VK_A, false), key(VK_A, true), key(VK_CONTROL, true)]);
    send(&[key(VK_BACK, false), key(VK_BACK, true)]);
    for u in text.encode_utf16() {
        send(&[unicode(u, false), unicode(u, true)]);
    }
    send(&[key(VK_RETURN, false), key(VK_RETURN, true)]);
    Ok(())
}

// ------------------------------------------------------------------ admin

/// The caller's administrator token: its own if it's elevated, else the elevated half of the split
/// token. Fails for accounts that aren't administrators.
unsafe fn admin_token(pid: u32) -> Result<HANDLE> {
    unsafe {
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let mut tok = HANDLE::default();
        let r = OpenProcessToken(proc, TOKEN_QUERY | TOKEN_DUPLICATE, &mut tok);
        let _ = CloseHandle(proc);
        r?;
        let elevated = |t: HANDLE| {
            let (mut el, mut n) = (TOKEN_ELEVATION::default(), 0u32);
            GetTokenInformation(t, TokenElevation, Some(&mut el as *mut _ as *mut c_void), size_of::<TOKEN_ELEVATION>() as u32, &mut n).is_ok() && el.TokenIsElevated != 0
        };
        if elevated(tok) {
            return Ok(tok);
        }
        let (mut linked, mut n) = (TOKEN_LINKED_TOKEN::default(), 0u32);
        let r = GetTokenInformation(tok, TokenLinkedToken, Some(&mut linked as *mut _ as *mut c_void), size_of::<TOKEN_LINKED_TOKEN>() as u32, &mut n);
        let _ = CloseHandle(tok);
        if r.is_ok() {
            if elevated(linked.LinkedToken) {
                return Ok(linked.LinkedToken);
            }
            let _ = CloseHandle(linked.LinkedToken);
        }
        bail!("your account isn't an administrator")
    }
}

/// Run ncmd with the caller's elevated token, streaming its output to `out`.
fn run_admin(pid: u32, req: &Req, out: &mut File) -> Result<i32> {
    if req.args.is_empty() {
        bail!("give the command: ncmd admin <command>");
    }
    info!("service: admin {:?} for pid {pid}", req.args);
    unsafe {
        let elevated = admin_token(pid)?;
        let mut primary = HANDLE::default();
        let r = DuplicateTokenEx(elevated, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut primary);
        let _ = CloseHandle(elevated);
        r?;
        let mut env: *mut c_void = std::ptr::null_mut();
        let _ = CreateEnvironmentBlock(&mut env, Some(primary), false);

        let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: true.into() };
        let mk = || -> Result<(HANDLE, HANDLE)> {
            let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
            CreatePipe(&mut r, &mut w, Some(&sa), 0)?;
            Ok((r, w))
        };
        let (in_r, in_w) = mk()?;
        let (out_r, out_w) = mk()?;
        let (err_r, err_w) = mk()?;
        for x in [in_w, out_r, err_r] {
            SetHandleInformation(x, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
        }
        let exe = std::env::current_exe()?;
        let line = std::iter::once(exe.display().to_string()).chain(req.args.iter().cloned()).map(|a| crate::util::quote_arg(&a)).collect::<Vec<_>>().join(" ");
        let mut cmd: Vec<u16> = line.encode_utf16().chain([0]).collect();
        let desk: Vec<u16> = "winsta0\\default".encode_utf16().chain([0]).collect();
        let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desk.as_ptr() as *mut u16), dwFlags: STARTF_USESTDHANDLES, hStdInput: in_r, hStdOutput: out_w, hStdError: err_w, ..Default::default() };
        let cwd = if Path::new(&req.cwd).is_dir() { Some(h(&req.cwd)) } else { None };
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessAsUserW(
            Some(primary),
            PCWSTR::null(),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            if env.is_null() { None } else { Some(env as *const c_void) },
            cwd.as_ref().map_or(PCWSTR::null(), |c| PCWSTR(c.as_ptr())),
            &si,
            &mut pi,
        );
        if !env.is_null() {
            let _ = DestroyEnvironmentBlock(env);
        }
        let _ = CloseHandle(primary);
        for x in [in_r, out_w, err_w] {
            let _ = CloseHandle(x);
        }
        if let Err(e) = r {
            for x in [in_w, out_r, err_r] {
                let _ = CloseHandle(x);
            }
            bail!("start the command elevated: {e}");
        }
        let mut w_in = File::from_raw_handle(in_w.0);
        if let Some(s) = &req.stdin {
            let _ = w_in.write_all(s.as_bytes());
        }
        drop(w_in);
        // both output pipes into the caller's frames
        let sink = std::sync::Arc::new(std::sync::Mutex::new(out.try_clone()?));
        let pump = |hnd: HANDLE, kind: u8| {
            let sink = sink.clone();
            let raw = hnd.0 as usize;
            std::thread::spawn(move || {
                let mut f = File::from_raw_handle(raw as *mut c_void);
                let mut buf = [0u8; 8192];
                while let Ok(n) = f.read(&mut buf) {
                    if n == 0 || write_frame(&mut *sink.lock().unwrap(), kind, &buf[..n]).is_err() {
                        break;
                    }
                }
            })
        };
        let t1 = pump(out_r, 1);
        let t2 = pump(err_r, 2);
        WaitForSingleObject(pi.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(pi.hProcess, &mut code);
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(pi.hThread);
        let _ = t1.join();
        let _ = t2.join();
        Ok(code as i32)
    }
}
