//! `ncmd root`: an interactive shell in a Windows pseudo-console (ConPTY), driven over the
//! encrypted LAN channel — the same mechanism Windows Terminal and OpenSSH use.

use std::ffi::c_void;
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use ncmd_proto as proto;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::*;
use windows::core::{PCWSTR, PWSTR};

/// A HANDLE that may cross threads and is closed when the last owner drops it.
struct Owned(HANDLE);
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn coord(s: proto::PtySize) -> COORD {
    COORD { X: s.cols.clamp(10, 1000) as i16, Y: s.rows.clamp(5, 1000) as i16 }
}

type Tx = Arc<Mutex<proto::Sender<TcpStream>>>;

/// Run the user's shell until it exits or the client goes away. Returns the shell's exit code.
pub fn run(size: proto::PtySize, mut rx: proto::Receiver<TcpStream>, tx: Tx) -> Result<i32> {
    unsafe {
        let (mut in_r, mut in_w, mut out_r, mut out_w) = (HANDLE::default(), HANDLE::default(), HANDLE::default(), HANDLE::default());
        CreatePipe(&mut in_r, &mut in_w, None, 0)?;
        CreatePipe(&mut out_r, &mut out_w, None, 0)?;
        let hpc: HPCON = CreatePseudoConsole(coord(size), in_r, out_w, 0)?;
        // the pseudo-console owns its ends now
        let _ = CloseHandle(in_r);
        let _ = CloseHandle(out_w);
        let in_w = Arc::new(Owned(in_w));
        let out_r = Owned(out_r);

        // attribute list that attaches the child to the pseudo-console
        let mut len = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut len);
        let mut attr_buf = vec![0u8; len];
        let attrs = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr() as *mut c_void);
        InitializeProcThreadAttributeList(Some(attrs), 1, None, &mut len)?;
        UpdateProcThreadAttribute(attrs, 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize, Some(hpc.0 as *const c_void), size_of::<HPCON>(), None, None)?;
        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // The agent's own stdio is redirected (NUL); without this the shell would inherit those
        // handle values and read EOF at once. INVALID_HANDLE_VALUE (not NULL) = "use the pseudo-console".
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdOutput = windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdError = windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        si.lpAttributeList = attrs;
        let home: Vec<u16> = std::env::var("USERPROFILE").unwrap_or_default().encode_utf16().chain([0]).collect();

        let mut pi = PROCESS_INFORMATION::default();
        let mut notes = String::new();
        let mut started = None;
        let mut previous = None;
        for (label, line) in crate::winshell::interactive_candidates() {
            if let Some(prev) = &previous {
                notes.push_str(&format!("\x1b[33mncmd: {prev} isn't available — using {label}\x1b[0m\r\n"));
            }
            let mut cmd: Vec<u16> = line.encode_utf16().chain([0]).collect();
            let ok = CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR(cmd.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                None,
                PCWSTR(home.as_ptr()),
                &si.StartupInfo,
                &mut pi,
            );
            match ok {
                Ok(()) => {
                    started = Some(label);
                    break;
                }
                Err(e) => {
                    debug!("pty: {label} failed to start: {e}");
                    previous = Some(label);
                }
            }
        }
        DeleteProcThreadAttributeList(attrs);
        let Some(label) = started else {
            ClosePseudoConsole(hpc);
            bail!("no shell could be started");
        };
        info!("pty: started {label} ({}x{})", size.cols, size.rows);
        let _ = CloseHandle(pi.hThread);
        let proc = Arc::new(Owned(pi.hProcess));
        if !notes.is_empty() {
            let _ = tx.lock().unwrap().frame(proto::OUT, notes.as_bytes());
        }

        // screen output -> client
        let out_tx = tx.clone();
        let reader = std::thread::spawn(move || {
            let out_r = out_r; // move the whole Send wrapper, not just its raw HANDLE field
            let mut buf = [0u8; 16 * 1024];
            loop {
                let mut n = 0u32;
                if ReadFile(out_r.0, Some(&mut buf), Some(&mut n), None).is_err() || n == 0 {
                    break;
                }
                if out_tx.lock().unwrap().frame(proto::OUT, &buf[..n as usize]).is_err() {
                    break;
                }
            }
        });

        // keystrokes / resizes <- client; client gone -> end the shell
        let (inp, p2) = (in_w.clone(), proc.clone());
        let hpc_raw = hpc.0 as usize;
        std::thread::spawn(move || {
            loop {
                match rx.recv() {
                    Ok(f) => match f.first() {
                        Some(&proto::IN) => {
                            let mut w = 0u32;
                            if WriteFile(inp.0, Some(&f[1..]), Some(&mut w), None).is_err() {
                                break;
                            }
                        }
                        Some(&proto::RESIZE) => {
                            if let Some(sz) = proto::PtySize::from_bytes(&f[1..]) {
                                let _ = ResizePseudoConsole(HPCON(hpc_raw as _), coord(sz));
                            }
                        }
                        _ => {}
                    },
                    Err(_) => {
                        let _ = TerminateProcess(p2.0, 1);
                        break;
                    }
                }
            }
        });

        let mut code = 1u32;
        if WaitForSingleObject(proc.0, INFINITE) == WAIT_OBJECT_0 {
            let _ = GetExitCodeProcess(proc.0, &mut code);
        }
        // closing the pseudo-console flushes and ends the output pipe -> the reader finishes
        ClosePseudoConsole(hpc);
        let _ = reader.join();
        info!("pty: {label} exited with {code}");
        Ok(code as i32)
    }
}
