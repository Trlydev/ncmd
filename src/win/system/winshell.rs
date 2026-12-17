//! `ncmd shell "<command>"`: run a command line in a real shell and pass its output and exit code
//! through — locally, over SSH, or from Linux (`ncmd shell "Get-Process"`).
//! Shell order: the default (`--set-default`, else PowerShell 7), then Windows PowerShell 5.1
//! (with a warning), then cmd.exe (with a warning).

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use windows::Win32::System::Registry::*;
use windows::core::w;

#[derive(Clone, Debug, PartialEq)]
enum Shell {
    Pwsh,
    WinPowershell,
    Cmd,
    Custom(PathBuf),
}

impl Shell {
    fn parse(s: &str) -> Shell {
        match s.trim().to_lowercase().as_str() {
            "pwsh" | "pwsh.exe" | "powershell7" | "ps7" => Shell::Pwsh,
            "powershell" | "powershell.exe" | "powershell5" | "ps5" | "windowspowershell" => Shell::WinPowershell,
            "cmd" | "cmd.exe" => Shell::Cmd,
            _ => Shell::Custom(PathBuf::from(s.trim())),
        }
    }

    fn label(&self) -> String {
        match self {
            Shell::Pwsh => "PowerShell 7 (pwsh)".into(),
            Shell::WinPowershell => "Windows PowerShell 5.1".into(),
            Shell::Cmd => "cmd.exe".into(),
            Shell::Custom(p) => p.display().to_string(),
        }
    }

    fn is_powershell(&self) -> bool {
        match self {
            Shell::Pwsh | Shell::WinPowershell => true,
            Shell::Custom(p) => p.file_stem().is_some_and(|s| {
                let s = s.to_string_lossy().to_lowercase();
                s == "pwsh" || s == "powershell"
            }),
            Shell::Cmd => false,
        }
    }

    fn exe(&self) -> PathBuf {
        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        match self {
            Shell::Pwsh => PathBuf::from("pwsh.exe"), // found via PATH (winget/MSI/Store installs)
            Shell::WinPowershell => PathBuf::from(format!(r"{sys}\System32\WindowsPowerShell\v1.0\powershell.exe")),
            Shell::Cmd => PathBuf::from(format!(r"{sys}\System32\cmd.exe")),
            Shell::Custom(p) => p.clone(),
        }
    }
}

// ------------------------------------------------------------------ default shell setting

const KEY: windows::core::PCWSTR = w!(r"Software\ncmd");

fn configured() -> Option<Shell> {
    unsafe {
        let mut buf = [0u16; 520];
        let mut size = (buf.len() * 2) as u32;
        RegGetValueW(HKEY_CURRENT_USER, KEY, w!("DefaultShell"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
            .ok()
            .ok()?;
        let s = crate::util::from_wide(&buf);
        (!s.is_empty()).then(|| Shell::parse(&s))
    }
}

pub fn set_default(s: &str) -> Result<String> {
    let sh = Shell::parse(s);
    if let Shell::Custom(p) = &sh
        && !p.is_file()
    {
        bail!("'{s}' is not pwsh, powershell, cmd or an existing program path");
    }
    crate::reg::set(r"HKCU\Software\ncmd", "DefaultShell", &[s.trim().to_string()], crate::reg::RegType::Sz)?;
    Ok(sh.label())
}

pub fn default_label() -> String {
    configured().unwrap_or(Shell::Pwsh).label()
}

// ------------------------------------------------------------------ running

fn command_for(sh: &Shell, script: &str, temp: &mut Option<PathBuf>) -> Result<Command> {
    let mut c = Command::new(sh.exe());
    if sh.is_powershell() {
        // UTF-8 output (PowerShell 5 defaults to the OEM code page when piped), no progress bars
        let full = format!(
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; $OutputEncoding=[Text.Encoding]::UTF8; $ProgressPreference='SilentlyContinue'\n{script}"
        );
        let utf16: Vec<u8> = full.encode_utf16().flat_map(u16::to_le_bytes).collect();
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &base64(&utf16)]);
    } else if *sh == Shell::Cmd {
        if script.contains('\n') {
            // multi-line: run it as a batch file
            let p = std::env::temp_dir().join(format!("ncmd-shell-{}.cmd", std::process::id()));
            std::fs::write(&p, format!("@echo off\r\nchcp 65001 >nul\r\n{}\r\n", script.replace("\r\n", "\n").replace('\n', "\r\n")))?;
            c.raw_arg(format!("/d /c \"{}\"", p.display()));
            *temp = Some(p);
        } else {
            c.raw_arg(format!("/d /s /c \"chcp 65001 >nul & {script}\""));
        }
    } else {
        c.args(["-c", script]); // e.g. bash / nu / fish
    }
    // Windows PowerShell serialises its error stream as CLIXML when stderr is redirected (always,
    // remotely): pipe it and turn that back into plain text
    let err = if sh.is_powershell() { Stdio::piped() } else { Stdio::inherit() };
    c.stdin(Stdio::null()).stdout(Stdio::inherit()).stderr(err);
    Ok(c)
}

/// `#< CLIXML <Objs …><S S="Error">text_x000D__x000A_</S>…</Objs>` -> the error text.
fn decode_clixml(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    const TAG: &str = "<S S=\"Error\">";
    while let Some(i) = rest.find(TAG) {
        rest = &rest[i + TAG.len()..];
        let Some(j) = rest.find("</S>") else { break };
        out.push_str(&unescape(&rest[..j]));
        rest = &rest[j + 4..];
    }
    out
}

fn unescape(s: &str) -> String {
    // _xHHHH_ escapes, then XML entities
    let mut o = String::new();
    let mut i = 0;
    let b = s.as_bytes();
    while i < s.len() {
        if b[i] == b'_' && i + 7 <= s.len() && b[i + 1] == b'x' && b[i + 6] == b'_'
            && let Ok(n) = u32::from_str_radix(&s[i + 2..i + 6], 16)
            && let Some(c) = char::from_u32(n)
        {
            o.push(c);
            i += 7;
            continue;
        }
        let c = s[i..].chars().next().unwrap();
        o.push(c);
        i += c.len_utf8();
    }
    o.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Copy the child's stderr to ours, decoding CLIXML blocks.
fn pump_stderr(r: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        use std::io::{BufRead, Write};
        let mut err = std::io::stderr();
        let mut xml: Option<String> = None;
        for line in std::io::BufReader::new(r).split(b'\n').map_while(Result::ok) {
            let l = String::from_utf8_lossy(&line).to_string();
            if l.trim_end() == "#< CLIXML" {
                xml = Some(String::new());
                continue;
            }
            if let Some(buf) = xml.as_mut() {
                buf.push_str(&l);
                if let Some(end) = buf.find("</Objs>") {
                    let (block, tail) = buf.split_at(end + 7);
                    let _ = err.write_all(decode_clixml(block).as_bytes());
                    let tail = tail.to_string();
                    xml = None;
                    if !tail.trim().is_empty() {
                        let _ = writeln!(err, "{tail}");
                    }
                }
                continue;
            }
            let _ = err.write_all(&line);
            let _ = err.write_all(b"\n");
        }
        if let Some(buf) = xml {
            let _ = err.write_all(decode_clixml(&buf).as_bytes());
        }
    })
}

/// Run `script`; returns its exit code. `using` overrides the default shell for this call.
pub fn run(script: &str, using: Option<&str>) -> Result<i32> {
    let first = using.map(Shell::parse).or_else(configured).unwrap_or(Shell::Pwsh);
    let mut order = vec![first.clone()];
    for s in [Shell::WinPowershell, Shell::Cmd] {
        if !order.contains(&s) {
            order.push(s);
        }
    }
    let mut last_err = None;
    for (i, sh) in order.iter().enumerate() {
        if i > 0 {
            eprintln!("ncmd: {} couldn't start ({}) — using {}", order[i - 1].label(), last_err.as_ref().map_or(String::new(), |e: &std::io::Error| e.to_string()), sh.label());
            warn!("shell: falling back to {}", sh.label());
        }
        let mut temp = None;
        let mut c = command_for(sh, script, &mut temp)?;
        debug!("shell: {} running {} chars", sh.label(), script.len());
        let r = c.spawn();
        let r = match r {
            Ok(mut child) => {
                let pump = child.stderr.take().map(pump_stderr);
                let st = child.wait().context("wait for shell")?;
                if let Some(p) = pump {
                    let _ = p.join();
                }
                if let Some(t) = temp {
                    let _ = std::fs::remove_file(t);
                }
                return Ok(st.code().unwrap_or(1));
            }
            Err(e) => e,
        };
        if let Some(t) = temp {
            let _ = std::fs::remove_file(t);
        }
        last_err = Some(r);
    }
    bail!("no shell could be started: {}", last_err.map_or(String::new(), |e| e.to_string()))
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for ch in b.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= ch.len() {
                s.push(T[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clixml() {
        let x = r#"<Objs Version="1.1.0.1" xmlns="x"><S S="Error">At line:2 char:23_x000D__x000A_</S><S S="Error">+ a &amp;&amp; b &gt;nul_x000D__x000A_</S></Objs>"#;
        assert_eq!(decode_clixml(x), "At line:2 char:23\r\n+ a && b >nul\r\n");
    }

    #[test]
    fn b64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn parse() {
        assert_eq!(Shell::parse("PWSH"), Shell::Pwsh);
        assert_eq!(Shell::parse("powershell"), Shell::WinPowershell);
        assert_eq!(Shell::parse("cmd"), Shell::Cmd);
        assert!(Shell::Custom(PathBuf::from(r"C:\x\pwsh.exe")).is_powershell());
    }
}

/// Interactive shells to try for `ncmd root`, best first: (label, command line).
pub fn interactive_candidates() -> Vec<(String, String)> {
    let first = configured().unwrap_or(Shell::Pwsh);
    let mut order = vec![first];
    for s in [Shell::WinPowershell, Shell::Cmd] {
        if !order.contains(&s) {
            order.push(s);
        }
    }
    order
        .into_iter()
        .map(|s| {
            let exe = s.exe().display().to_string();
            let line = if s.is_powershell() { format!("\"{exe}\" -NoLogo") } else { format!("\"{exe}\"") };
            (s.label(), line)
        })
        .collect()
}
