use std::collections::HashMap;
use std::mem::size_of;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::util::{from_wide, h, norm_exe, quote_arg};

#[derive(Serialize, Clone)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub threads: u32,
}

pub fn list() -> Result<Vec<ProcInfo>> {
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                out.push(ProcInfo {
                    pid: e.th32ProcessID,
                    ppid: e.th32ParentProcessID,
                    name: from_wide(&e.szExeFile),
                    threads: e.cntThreads,
                });
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    Ok(out)
}

pub fn name_map() -> HashMap<u32, String> {
    list().unwrap_or_default().into_iter().map(|p| (p.pid, p.name)).collect()
}

/// A target is a pid ("1234") or an exe name with or without ".exe" (case-insensitive).
pub fn resolve(target: &str) -> Result<Vec<ProcInfo>> {
    let all = list()?;
    let v: Vec<_> = match target.parse::<u32>() {
        Ok(pid) => all.into_iter().filter(|p| p.pid == pid).collect(),
        Err(_) => {
            let want = norm_exe(target);
            all.into_iter().filter(|p| norm_exe(&p.name) == want).collect()
        }
    };
    Ok(v)
}

pub fn kill_pid(pid: u32) -> Result<()> {
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, false, pid).with_context(|| format!("open pid {pid}"))?;
        let r = TerminateProcess(h, 1);
        debug!("proc: TerminateProcess({pid}) -> {r:?}");
        let _ = CloseHandle(h);
        r.with_context(|| format!("terminate pid {pid}"))
    }
}

/// Process creation time (FILETIME ticks), if we may query it.
fn created(pid: u32) -> Option<u64> {
    use windows::Win32::Foundation::FILETIME;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let r = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
    }
}

pub fn kill(target: &str, tree: bool) -> Result<usize> {
    let all = list()?;
    let roots = resolve(target)?;
    if roots.is_empty() {
        bail!("no process matching '{target}'");
    }
    let mut pids: Vec<u32> = roots.iter().map(|p| p.pid).collect();
    if tree {
        // Windows reuses process ids, and a process keeps its parent's id after the parent exits:
        // something started long ago by a *previous* owner of this pid would look like a child.
        // A real child is always created after its parent, so require that.
        let mut i = 0;
        while i < pids.len() {
            let parent = pids[i];
            let parent_born = created(parent);
            for p in &all {
                if p.ppid == parent && p.pid != parent && !pids.contains(&p.pid) {
                    match (parent_born, created(p.pid)) {
                        (Some(pb), Some(cb)) if cb >= pb => pids.push(p.pid),
                        (pb, cb) => debug!("proc: pid {} has parent id {parent} but isn't its child (created {cb:?} vs parent {pb:?})", p.pid),
                    }
                }
            }
            i += 1;
        }
        pids.reverse(); // children first
    }
    let me = std::process::id();
    let mut n = 0;
    let mut last_err = None;
    for pid in pids.into_iter().filter(|&p| p != me) {
        match kill_pid(pid) {
            Ok(()) => n += 1,
            Err(e) => last_err = Some(e),
        }
    }
    match (n, last_err) {
        (0, Some(e)) => Err(e),
        _ => Ok(n),
    }
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum Priority {
    Idle,
    Below,
    Normal,
    Above,
    High,
    Realtime,
}

pub fn set_priority(target: &str, p: Priority) -> Result<usize> {
    let class = match p {
        Priority::Idle => IDLE_PRIORITY_CLASS,
        Priority::Below => BELOW_NORMAL_PRIORITY_CLASS,
        Priority::Normal => NORMAL_PRIORITY_CLASS,
        Priority::Above => ABOVE_NORMAL_PRIORITY_CLASS,
        Priority::High => HIGH_PRIORITY_CLASS,
        Priority::Realtime => REALTIME_PRIORITY_CLASS,
    };
    let procs = resolve(target)?;
    if procs.is_empty() {
        bail!("no process matching '{target}'");
    }
    for pr in &procs {
        unsafe {
            let h = OpenProcess(PROCESS_SET_INFORMATION, false, pr.pid)?;
            let r = SetPriorityClass(h, class);
            let _ = CloseHandle(h);
            r?;
        }
    }
    Ok(procs.len())
}

/// Wait until no process matches `target`. Returns false on timeout.
pub fn wait_close(target: &str, timeout_ms: Option<u64>) -> Result<bool> {
    let start = std::time::Instant::now();
    loop {
        if resolve(target)?.is_empty() {
            return Ok(true);
        }
        if timeout_ms.is_some_and(|t| start.elapsed().as_millis() as u64 >= t) {
            return Ok(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum Show {
    Normal,
    Hidden,
    Min,
    Max,
}

pub struct ExecOpts<'a> {
    pub program: &'a str,
    pub args: &'a [String],
    pub cwd: Option<&'a str>,
    pub show: Show,
    pub elevate: bool,
    pub wait: bool,
}

/// Run as another user (replaces NirCmd runas): CreateProcessWithLogonW. `user` = "name",
/// "PC\\name" or "name@domain". Returns the exit code if `wait`.
pub fn exec_as(user: &str, password: &str, program: &str, args: &[String], cwd: Option<&str>, wait: bool) -> Result<Option<u32>> {
    let (domain, name) = match (user.split_once('\\'), user.split_once('@')) {
        (Some((d, n)), _) => (d.to_string(), n.to_string()),
        (None, Some((n, d))) => (d.to_string(), n.to_string()),
        _ => (".".to_string(), user.to_string()),
    };
    let mut cmdline: Vec<u16> = std::iter::once(quote_arg(program))
        .chain(args.iter().map(|a| quote_arg(a)))
        .collect::<Vec<_>>()
        .join(" ")
        .encode_utf16()
        .chain([0])
        .collect();
    let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    let dir = cwd.map(h);
    unsafe {
        CreateProcessWithLogonW(
            &h(&name),
            &h(&domain),
            &h(password),
            LOGON_WITH_PROFILE,
            PCWSTR::null(),
            Some(windows::core::PWSTR(cmdline.as_mut_ptr())),
            CREATE_UNICODE_ENVIRONMENT,
            None,
            dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            &si,
            &mut pi,
        )
        .map_err(|e| {
            let m = e.message();
            if e.code() == windows::Win32::Foundation::ERROR_LOGON_FAILURE.to_hresult() {
                anyhow::anyhow!("wrong user name or password for '{user}'")
            } else {
                anyhow::anyhow!("can't start '{program}' as '{user}': {m}")
            }
        })?;
        let _ = CloseHandle(pi.hThread);
        let mut code = None;
        if wait && WaitForSingleObject(pi.hProcess, INFINITE) == WAIT_OBJECT_0 {
            let mut c = 0u32;
            GetExitCodeProcess(pi.hProcess, &mut c)?;
            code = Some(c);
        }
        let _ = CloseHandle(pi.hProcess);
        Ok(code)
    }
}

/// ShellExecuteEx: works with exes, documents, URLs, and "runas" elevation. Returns exit code if waited.
pub fn exec(o: &ExecOpts) -> Result<Option<u32>> {
    let file = h(o.program);
    // cmd.exe does its own command-line parsing and does not understand \" escapes: pass arguments
    // that already contain quotes through verbatim (`ncmd exec cmd /c "echo hi > "C:\a b\f.txt""`).
    let is_cmd = std::path::Path::new(o.program)
        .file_stem()
        .is_some_and(|s| s.eq_ignore_ascii_case("cmd"));
    let params = h(&o
        .args
        .iter()
        .map(|a| if is_cmd && a.contains('"') { a.clone() } else { quote_arg(a) })
        .collect::<Vec<_>>()
        .join(" "));
    let dir = o.cwd.map(h);
    let show = match o.show {
        Show::Normal => SW_SHOWNORMAL,
        Show::Hidden => SW_HIDE,
        Show::Min => SW_SHOWMINNOACTIVE,
        Show::Max => SW_SHOWMAXIMIZED,
    };
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpVerb: if o.elevate { w!("runas") } else { PCWSTR::null() },
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: dir.as_ref().map(|d| PCWSTR(d.as_ptr())).unwrap_or(PCWSTR::null()),
        nShow: show.0,
        ..Default::default()
    };
    debug!(
        "exec: file='{}' params='{}' cwd={:?} elevate={} wait={}",
        o.program, params, o.cwd, o.elevate, o.wait
    );
    unsafe { ShellExecuteExW(&mut sei).with_context(|| format!("failed to launch '{}'", o.program))? };
    let hp: HANDLE = sei.hProcess;
    debug!("exec: launched, process handle valid={} pid={}", !hp.is_invalid(), if hp.is_invalid() { 0 } else { unsafe { GetProcessId(hp) } });
    if hp.is_invalid() {
        return Ok(None); // e.g. opened in an existing process (DDE / URL)
    }
    let mut code = None;
    unsafe {
        if o.wait && WaitForSingleObject(hp, INFINITE) == WAIT_OBJECT_0 {
            let mut c = 0u32;
            GetExitCodeProcess(hp, &mut c)?;
            code = Some(c);
        }
        let _ = CloseHandle(hp);
    }
    Ok(code)
}

// ------------------------------------------------------------------ suspend / resume / affinity

/// Suspend (true) or resume (false) every thread of the matching processes. Returns how many processes.
pub fn suspend(target: &str, on: bool) -> Result<usize> {
    let procs = resolve(target)?;
    if procs.is_empty() {
        bail!("no process matching '{target}'");
    }
    let me = std::process::id();
    let pids: Vec<u32> = procs.iter().map(|p| p.pid).filter(|&p| p != me).collect();
    let mut done = std::collections::HashSet::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?;
        let mut te = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        if Thread32First(snap, &mut te).is_ok() {
            loop {
                if pids.contains(&te.th32OwnerProcessID) {
                    match OpenThread(THREAD_SUSPEND_RESUME, false, te.th32ThreadID) {
                        Ok(t) => {
                            let r = if on { SuspendThread(t) } else { ResumeThread(t) };
                            if r != u32::MAX {
                                done.insert(te.th32OwnerProcessID);
                            }
                            let _ = CloseHandle(t);
                        }
                        Err(e) => debug!("proc: OpenThread {} of pid {}: {e}", te.th32ThreadID, te.th32OwnerProcessID),
                    }
                }
                if Thread32Next(snap, &mut te).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    if done.is_empty() {
        bail!("could not {} '{target}' (elevated or protected process? try an elevated terminal)", if on { "suspend" } else { "resume" });
    }
    Ok(done.len())
}

/// "0,2-3" -> bitmask; "all" -> every CPU.
pub fn parse_cpus(spec: &str) -> Result<usize> {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(64).min(usize::BITS as usize);
    if spec.eq_ignore_ascii_case("all") {
        return Ok(if n >= usize::BITS as usize { usize::MAX } else { (1usize << n) - 1 });
    }
    let mut mask = 0usize;
    for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim().parse::<usize>()?, b.trim().parse::<usize>()?),
            None => {
                let x = part.parse::<usize>().with_context(|| format!("'{part}' is not a CPU number"))?;
                (x, x)
            }
        };
        for c in a..=b {
            if c >= n {
                bail!("CPU {c} doesn't exist (this PC has {n}: 0-{})", n - 1);
            }
            mask |= 1 << c;
        }
    }
    if mask == 0 {
        bail!("no CPUs given");
    }
    Ok(mask)
}

pub fn set_affinity(target: &str, mask: usize) -> Result<usize> {
    let procs = resolve(target)?;
    if procs.is_empty() {
        bail!("no process matching '{target}'");
    }
    for p in &procs {
        unsafe {
            let h = OpenProcess(PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION, false, p.pid)
                .with_context(|| format!("open pid {}", p.pid))?;
            let r = SetProcessAffinityMask(h, mask);
            let _ = CloseHandle(h);
            r.with_context(|| format!("set affinity of pid {}", p.pid))?;
        }
    }
    Ok(procs.len())
}

pub fn get_affinity(pid: u32) -> Result<Vec<usize>> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let (mut pm, mut sm) = (0usize, 0usize);
        let r = GetProcessAffinityMask(h, &mut pm, &mut sm);
        let _ = CloseHandle(h);
        r?;
        Ok((0..usize::BITS as usize).filter(|i| pm & (1 << i) != 0).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpus() {
        assert_eq!(parse_cpus("0").unwrap(), 1);
        assert_eq!(parse_cpus("0,1").unwrap(), 3);
        assert!(parse_cpus("").is_err());
        assert!(parse_cpus("99999").is_err());
        assert!(parse_cpus("all").unwrap() >= 1);
    }
}
