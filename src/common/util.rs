use serde::Serialize;
#[cfg(windows)]
use windows::core::HSTRING;

#[cfg(windows)]
pub fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

#[cfg(windows)]
pub fn copy_to_wide(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len().saturating_sub(1)).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

#[cfg(windows)]
pub fn h(s: &str) -> HSTRING {
    HSTRING::from(s)
}

pub fn print_json<T: Serialize>(v: &T) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

pub fn sleep_ms(ms: u64) {
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// Lowercase, strip a trailing ".exe" so "Spotify", "spotify.exe" compare equal.
pub fn norm_exe(s: &str) -> String {
    let l = s.to_lowercase();
    l.strip_suffix(".exe").map(str::to_string).unwrap_or(l)
}

/// Quote one argument per the MSVCRT CommandLineToArgvW rules.
#[cfg(any(windows, test))]
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"', '\n']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut bs = 0usize;
    for c in a.chars() {
        match c {
            '\\' => bs += 1,
            '"' => {
                out.push_str(&"\\".repeat(bs * 2 + 1));
                out.push('"');
                bs = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(bs));
                out.push(c);
                bs = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(bs * 2));
    out.push('"');
    out
}

/// Split a script line into args: whitespace-separated, "double" or 'single' quotes group.
pub fn split_line(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_tok = false;
    let mut quote: Option<char> = None;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' && matches!(chars.peek(), Some('"') | Some('\\')) => {
                cur.push(chars.next().unwrap())
            }
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                in_tok = true;
            }
            None if c.is_whitespace() => {
                if in_tok {
                    out.push(std::mem::take(&mut cur));
                    in_tok = false;
                }
            }
            None => {
                cur.push(c);
                in_tok = true;
            }
        }
    }
    if in_tok {
        out.push(cur);
    }
    out
}

#[allow(clippy::enum_variant_names)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Toggle {
    On,
    Off,
    Toggle,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum OnOff {
    #[value(alias = "true", alias = "yes", alias = "1")]
    On,
    #[value(alias = "false", alias = "no", alias = "0")]
    Off,
}

impl Toggle {
    pub fn apply(self, current: bool) -> bool {
        match self {
            Toggle::On => true,
            Toggle::Off => false,
            Toggle::Toggle => !current,
        }
    }
}

#[cfg(windows)]
/// Before starting a process that outlives us: make our stdin/stdout/stderr non-inheritable.
/// Otherwise the child holds e.g. an SSH session's output pipe open and whoever reads our output
/// (ssh, the agent, a script) waits until the child exits.
pub fn stdio_not_inheritable() {
    use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
    use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            if let Ok(h) = GetStdHandle(which)
                && !h.is_invalid()
            {
                let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            }
        }
    }
}

#[cfg(windows)]
/// Prompt on stderr and read a line without echoing it (falls back to a plain line from stdin
/// when input is piped).
pub fn read_password(prompt: &str) -> anyhow::Result<String> {
    use std::io::{BufRead, IsTerminal, Write};
    use windows::Win32::System::Console::*;
    let tty = std::io::stdin().is_terminal();
    let mut restore = None;
    if tty {
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        unsafe {
            if let Ok(h) = GetStdHandle(STD_INPUT_HANDLE) {
                let mut m = CONSOLE_MODE::default();
                if GetConsoleMode(h, &mut m).is_ok() {
                    let _ = SetConsoleMode(h, m & !ENABLE_ECHO_INPUT);
                    restore = Some((h, m));
                }
            }
        }
    }
    let mut line = String::new();
    let r = std::io::stdin().lock().read_line(&mut line);
    if let Some((h, m)) = restore {
        unsafe {
            let _ = SetConsoleMode(h, m);
        }
        eprintln!();
    }
    r?;
    let p = line.trim_end_matches(['\r', '\n']).to_string();
    if p.is_empty() {
        anyhow::bail!("no password given (or pass it with --password)");
    }
    Ok(p)
}

#[cfg(unix)]
/// Prompt on stderr and read a line without echoing it (a plain line when input is piped).
pub fn read_password(prompt: &str) -> anyhow::Result<String> {
    use std::io::{BufRead, IsTerminal};
    let p = if std::io::stdin().is_terminal() {
        rpassword::prompt_password(prompt)?
    } else {
        let mut l = String::new();
        std::io::stdin().lock().read_line(&mut l)?;
        l.trim_end_matches(['\r', '\n']).to_string()
    };
    if p.is_empty() {
        anyhow::bail!("no password given (or pass it with --password)");
    }
    Ok(p)
}

#[cfg(windows)]
/// Running with an elevated (administrator) token?
pub fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0;
        let ok = GetTokenInformation(tok, TokenElevation, Some(&mut e as *mut _ as *mut _), size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok();
        let _ = CloseHandle(tok);
        ok && e.TokenIsElevated != 0
    }
}

#[cfg(windows)]
pub fn dpi_awareness() -> String {
    use windows::Win32::UI::HiDpi::*;
    unsafe {
        let ctx = GetThreadDpiAwarenessContext();
        let a = GetAwarenessFromDpiAwarenessContext(ctx);
        let name = match a {
            DPI_AWARENESS_UNAWARE => "unaware",
            DPI_AWARENESS_SYSTEM_AWARE => "system",
            DPI_AWARENESS_PER_MONITOR_AWARE => "per-monitor",
            _ => "unknown",
        };
        let pmv2 = AreDpiAwarenessContextsEqual(ctx, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool();
        format!("{name}{} (system dpi {})", if pmv2 { " v2" } else { "" }, GetDpiForSystem())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_line_quotes() {
        assert_eq!(split_line(r#"win activate "My App"  'x y' z"#), ["win", "activate", "My App", "x y", "z"]);
        assert_eq!(split_line(r#"type "say \"hi\"""#), ["type", r#"say "hi""#]);
        assert_eq!(split_line(r#"clip set """#), ["clip", "set", ""]);
        assert!(split_line("   ").is_empty());
    }

    #[test]
    fn quote_arg_roundtrip_rules() {
        assert_eq!(quote_arg("plain"), "plain");
        assert_eq!(quote_arg(""), r#""""#);
        assert_eq!(quote_arg("a b"), r#""a b""#);
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);
    }

    #[test]
    fn norm_exe_and_toggle() {
        assert_eq!(norm_exe("Spotify.EXE"), "spotify");
        assert_eq!(norm_exe("chrome"), "chrome");
        assert!(Toggle::Toggle.apply(false));
        assert!(!Toggle::Off.apply(true));
    }
}

/// RGB multipliers for a colour temperature (Tanner Helland's approximation), 0..1.
pub fn kelvin_rgb(kelvin: u32) -> (f64, f64, f64) {
    let t = kelvin as f64 / 100.0;
    let r = if t <= 66.0 { 255.0 } else { 329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2) };
    let g = if t <= 66.0 { 99.470_802_586_1 * t.ln() - 161.119_568_166_1 } else { 288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2) };
    let b = if t >= 66.0 { 255.0 } else if t <= 19.0 { 0.0 } else { 138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7 };
    let c = |v: f64| (v.clamp(0.0, 255.0) / 255.0).max(0.1);
    (c(r), c(g), c(b))
}

/// "4000", "4000K", "on" (4000) or "off" (None).
pub fn parse_kelvin(value: &str) -> anyhow::Result<Option<u32>> {
    Ok(match value.to_lowercase().as_str() {
        "off" | "0" => None,
        "on" => Some(4000),
        v => {
            let k: u32 = v.trim_end_matches(['k', 'K']).parse().map_err(|_| anyhow::anyhow!("give a temperature like 4000 (warmer = lower), or on / off"))?;
            if !(1000..=10000).contains(&k) {
                anyhow::bail!("use 1000 – 10000 K (6500 is neutral, 3000 very warm)");
            }
            Some(k)
        }
    })
}
