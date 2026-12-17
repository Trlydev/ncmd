//! `ncmd root` into a Linux PC: the user's login shell in a pseudo-terminal (forkpty), driven over
//! the encrypted LAN channel — what sshd does, minus sshd.

use std::ffi::CString;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use ncmd_proto as proto;

type Tx = Arc<Mutex<proto::Sender<TcpStream>>>;

fn winsize(s: proto::PtySize) -> libc::winsize {
    libc::winsize { ws_row: s.rows.clamp(5, 1000), ws_col: s.cols.clamp(10, 1000), ws_xpixel: 0, ws_ypixel: 0 }
}

/// The user's shell: $SHELL, else the passwd entry, else /bin/sh.
fn user_shell() -> String {
    if let Some(s) = std::env::var("SHELL").ok().filter(|s| std::path::Path::new(s).is_file()) {
        return s;
    }
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_shell.is_null() {
            let s = std::ffi::CStr::from_ptr((*pw).pw_shell).to_string_lossy().to_string();
            if std::path::Path::new(&s).is_file() {
                return s;
            }
        }
    }
    "/bin/sh".into()
}

/// Run the shell until it exits or the client goes away. Returns the shell's exit code.
pub fn run(size: proto::PtySize, mut rx: proto::Receiver<TcpStream>, tx: Tx) -> Result<i32> {
    let shell = user_shell();
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    // everything the child needs is prepared before fork (only exec-safe calls after it)
    let path = CString::new(shell.clone())?;
    let name = std::path::Path::new(&shell).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "sh".into());
    let argv0 = CString::new(format!("-{name}"))?; // leading dash = login shell
    let argv = [argv0.as_ptr(), std::ptr::null()];
    let mut env: Vec<CString> = std::env::vars()
        .filter(|(k, _)| k != "TERM" && k != crate::common::agentio::RELAYED_ENV)
        .filter_map(|(k, v)| CString::new(format!("{k}={v}")).ok())
        .collect();
    env.push(CString::new("TERM=xterm-256color")?);
    env.push(CString::new(format!("SHELL={shell}"))?);
    let envp: Vec<*const libc::c_char> = env.iter().map(|c| c.as_ptr()).chain([std::ptr::null()]).collect();
    let chome = CString::new(home)?;
    let ws = winsize(size);

    let mut master: libc::c_int = -1;
    let pid = unsafe { libc::forkpty(&mut master, std::ptr::null_mut(), std::ptr::null(), &ws) };
    if pid < 0 {
        bail!("forkpty failed: {}", std::io::Error::last_os_error());
    }
    if pid == 0 {
        unsafe {
            // the agent ignores SIGHUP; a shell must get it back
            libc::signal(libc::SIGHUP, libc::SIG_DFL);
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            libc::chdir(chome.as_ptr());
            libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr());
            libc::_exit(127);
        }
    }
    info!("pty: started {shell} ({}x{}) as pid {pid}", size.cols, size.rows);
    let done = Arc::new(AtomicBool::new(false));

    // screen output -> client (poll with a timeout so it can stop when the shell is gone even if
    // a background job still holds the terminal open)
    let out_tx = tx.clone();
    let d2 = done.clone();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        loop {
            let mut p = libc::pollfd { fd: master, events: libc::POLLIN, revents: 0 };
            let r = unsafe { libc::poll(&mut p, 1, 100) };
            if r == 0 {
                if d2.load(Relaxed) {
                    break;
                }
                continue;
            }
            if r < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            let n = unsafe { libc::read(master, buf.as_mut_ptr() as *mut _, buf.len()) };
            if n <= 0 {
                break; // EIO: every holder of the terminal is gone
            }
            if out_tx.lock().unwrap().frame(proto::OUT, &buf[..n as usize]).is_err() {
                break;
            }
        }
    });

    // keystrokes / resizes <- client; client gone -> hang up the shell
    let d3 = done.clone();
    std::thread::spawn(move || {
        loop {
            match rx.recv() {
                Ok(f) => match f.first() {
                    Some(&proto::IN) => {
                        if d3.load(Relaxed) {
                            return; // the shell is gone and its terminal closed
                        }
                        let mut data = &f[1..];
                        while !data.is_empty() {
                            let n = unsafe { libc::write(master, data.as_ptr() as *const _, data.len()) };
                            if n <= 0 {
                                return;
                            }
                            data = &data[n as usize..];
                        }
                    }
                    Some(&proto::RESIZE) => {
                        if let Some(sz) = proto::PtySize::from_bytes(&f[1..]) {
                            let ws = winsize(sz);
                            unsafe { libc::ioctl(master, libc::TIOCSWINSZ, &ws) };
                        }
                    }
                    _ => {}
                },
                Err(_) => {
                    if !d3.load(Relaxed) {
                        unsafe { libc::kill(-pid, libc::SIGHUP) }; // the shell's whole process group
                        unsafe { libc::kill(pid, libc::SIGHUP) };
                    }
                    return;
                }
            }
        }
    });

    let mut status = 0;
    while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
    }
    done.store(true, Relaxed);
    let _ = reader.join();
    unsafe { libc::close(master) };
    let code = if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) };
    info!("pty: {shell} exited with {code}");
    Ok(code)
}
