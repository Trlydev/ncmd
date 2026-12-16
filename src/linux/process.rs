//! Processes on Linux: /proc + signals.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::cli::types::Priority;

#[derive(Serialize, Clone)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub threads: u32,
}

/// (ppid, threads, start time in clock ticks) from /proc/<pid>/stat
fn stat(pid: u32) -> Option<(u32, u32, u64)> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // the name field is in parentheses and may contain spaces: split after the last ')'
    let rest = &s[s.rfind(')')? + 2..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    Some((f.get(1)?.parse().ok()?, f.get(17)?.parse().ok()?, f.get(19)?.parse().ok()?))
}

fn name_of(pid: u32) -> String {
    // the executable's file name (comm is cut at 15 characters)
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().trim_end_matches(" (deleted)").to_string()))
        .or_else(|| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|s| s.trim().to_string()))
        .unwrap_or_default()
}

pub fn list() -> Result<Vec<ProcInfo>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc")?.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        let Some((ppid, threads, _)) = stat(pid) else { continue };
        out.push(ProcInfo { pid, ppid, name: name_of(pid), threads });
    }
    out.sort_by_key(|p| p.pid);
    Ok(out)
}

/// pid, or a program name (case-insensitive, ".exe" ignored so Windows habits work).
pub fn resolve(target: &str) -> Result<Vec<ProcInfo>> {
    let all = list()?;
    Ok(match target.parse::<u32>() {
        Ok(pid) => all.into_iter().filter(|p| p.pid == pid).collect(),
        Err(_) => {
            let want = crate::util::norm_exe(target);
            all.into_iter().filter(|p| crate::util::norm_exe(&p.name) == want).collect()
        }
    })
}

fn signal(pid: u32, sig: i32) -> Result<()> {
    if unsafe { libc::kill(pid as i32, sig) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::EPERM) {
            bail!("no permission for pid {pid} (another user's or a system process — try sudo)");
        }
        bail!("signal pid {pid}: {e}");
    }
    Ok(())
}

pub fn kill_pid(pid: u32) -> Result<()> {
    signal(pid, libc::SIGKILL)
}

/// SIGKILL; with `tree` also children. Like on Windows, a child must have started after its
/// parent — pids get reused and an orphan keeps its dead parent's id.
pub fn kill(target: &str, tree: bool) -> Result<usize> {
    let all = list()?;
    let roots = resolve(target)?;
    if roots.is_empty() {
        bail!("no process matching '{target}'");
    }
    let mut pids: Vec<u32> = roots.iter().map(|p| p.pid).collect();
    if tree {
        let mut i = 0;
        while i < pids.len() {
            let parent = pids[i];
            let pstart = stat(parent).map(|s| s.2);
            for p in &all {
                if p.ppid == parent && !pids.contains(&p.pid) && stat(p.pid).zip(pstart).is_some_and(|(c, ps)| c.2 >= ps) {
                    pids.push(p.pid);
                }
            }
            i += 1;
        }
        pids.reverse();
    }
    let me = std::process::id();
    let mut n = 0;
    let mut last = None;
    for pid in pids.into_iter().filter(|&p| p != me) {
        match kill_pid(pid) {
            Ok(()) => n += 1,
            Err(e) => last = Some(e),
        }
    }
    match (n, last) {
        (0, Some(e)) => Err(e),
        _ => Ok(n),
    }
}

/// Ask politely (SIGTERM) — the Linux counterpart of closing a program's windows.
pub fn close(target: &str) -> Result<usize> {
    let ps = resolve(target)?;
    if ps.is_empty() {
        bail!("no process matching '{target}'");
    }
    for p in &ps {
        signal(p.pid, libc::SIGTERM)?;
    }
    Ok(ps.len())
}

pub fn set_priority(target: &str, p: Priority) -> Result<usize> {
    let nice = match p {
        Priority::Idle => 19,
        Priority::Below => 10,
        Priority::Normal => 0,
        Priority::Above => -5,
        Priority::High => -10,
        Priority::Realtime => -20,
    };
    let ps = resolve(target)?;
    if ps.is_empty() {
        bail!("no process matching '{target}'");
    }
    for pr in &ps {
        if unsafe { libc::setpriority(libc::PRIO_PROCESS, pr.pid as libc::id_t, nice) } != 0 {
            let e = std::io::Error::last_os_error();
            if nice < 0 && e.raw_os_error() == Some(libc::EACCES) {
                bail!("raising priority above normal needs root on Linux (sudo)");
            }
            bail!("set priority of pid {}: {e}", pr.pid);
        }
    }
    Ok(ps.len())
}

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

pub fn suspend(target: &str, on: bool) -> Result<usize> {
    let ps = resolve(target)?;
    if ps.is_empty() {
        bail!("no process matching '{target}'");
    }
    for p in ps.iter().filter(|p| p.pid != std::process::id()) {
        signal(p.pid, if on { libc::SIGSTOP } else { libc::SIGCONT })?;
    }
    Ok(ps.len())
}

pub fn set_affinity(target: &str, mask: usize) -> Result<usize> {
    let ps = resolve(target)?;
    if ps.is_empty() {
        bail!("no process matching '{target}'");
    }
    for p in &ps {
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            for c in 0..usize::BITS as usize {
                if mask & (1 << c) != 0 {
                    libc::CPU_SET(c, &mut set);
                }
            }
            // all threads of the process
            for t in std::fs::read_dir(format!("/proc/{}/task", p.pid))?.flatten() {
                if let Some(tid) = t.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) {
                    libc::sched_setaffinity(tid, size_of::<libc::cpu_set_t>(), &set);
                }
            }
        }
    }
    Ok(ps.len())
}

pub fn get_affinity(pid: u32) -> Result<Vec<usize>> {
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(pid as i32, size_of::<libc::cpu_set_t>(), &mut set) != 0 {
            bail!("pid {pid}: {}", std::io::Error::last_os_error());
        }
        Ok((0..libc::CPU_SETSIZE as usize).filter(|&c| libc::CPU_ISSET(c, &set)).collect())
    }
}

/// "0,2-3" / "all" -> bit mask (same syntax as Windows).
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

/// Start a program / open a file or URL. `--wait` returns its exit code.
pub fn exec(program: &str, args: &[String], cwd: Option<&str>, elevate: bool, wait: bool) -> Result<Option<i32>> {
    use std::os::unix::process::CommandExt;
    let is_doc = !Path::new(program).is_file() && super::sys::find(program).is_none()
        && (program.contains("://") || Path::new(program).exists());
    let mut cmd = if elevate {
        let mut c = std::process::Command::new("pkexec");
        c.arg(program).args(args);
        c
    } else if is_doc {
        // a file or URL: the desktop's default app
        let mut c = std::process::Command::new("xdg-open");
        c.arg(program);
        c
    } else {
        let mut c = std::process::Command::new(program);
        c.args(args);
        c
    };
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    if wait {
        let st = cmd.status().with_context(|| format!("can't start '{program}'"))?;
        return Ok(Some(st.code().unwrap_or(1)));
    }
    // detached: own session, no terminal, doesn't die with us
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().with_context(|| format!("can't start '{program}'"))?;
    Ok(None)
}
