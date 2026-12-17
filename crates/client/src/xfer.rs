//! `ncmd send <files…> @pc[:folder]` and `ncmd get @pc:<path> [folder]`: files and folders over the
//! encrypted channel. Same code on both ends and both OSes; the stream format is in ncmd_proto::Xfer.
//!
//! The receiving side writes each file under a temporary name and renames it when complete, never
//! leaves the target folder (no `..`, no absolute paths), and doesn't overwrite unless asked.

use std::fs::File;
use std::io::{IsTerminal, Read, Write};
use std::net::TcpStream;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ncmd_proto::{self as proto, FileHeader, Xfer};

const CHUNK: usize = 256 * 1024;

fn home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

/// The user's Downloads folder (XDG user-dirs on Linux).
pub fn downloads_dir() -> PathBuf {
    let h = home();
    if !cfg!(windows)
        && let Ok(s) = std::fs::read_to_string(h.join(".config/user-dirs.dirs"))
        && let Some(v) = s.lines().find_map(|l| l.strip_prefix("XDG_DOWNLOAD_DIR="))
    {
        let v = v.trim().trim_matches('"').replace("$HOME", &h.display().to_string());
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    h.join("Downloads")
}

/// A path given by the other side: "" = Downloads, `~/x` and relative paths = under the home folder.
fn resolve(p: &str) -> PathBuf {
    if p.is_empty() {
        return downloads_dir();
    }
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        return home().join(rest);
    }
    if p == "~" {
        return home();
    }
    let pb = PathBuf::from(p);
    if pb.is_absolute() { pb } else { home().join(pb) }
}

/// A header path as a safe relative path (no root, no `..`).
fn safe_rel(p: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in p.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => bail!("refusing path with '..': {p}"),
            x if x.contains(':') => bail!("refusing path: {p}"),
            x => out.push(x),
        }
    }
    if out.as_os_str().is_empty() || out.components().any(|c| !matches!(c, Component::Normal(_))) {
        bail!("bad path in transfer: {p}");
    }
    Ok(out)
}

// ------------------------------------------------------------------ stream

struct Progress {
    total: u64,
    done: u64,
    start: Instant,
    last: Instant,
    show: bool,
}

impl Progress {
    fn new(total: u64) -> Self {
        let now = Instant::now();
        Progress { total, done: 0, start: now, last: now, show: std::io::stderr().is_terminal() && total > 8 << 20 }
    }
    fn add(&mut self, n: u64, name: &str) {
        self.done += n;
        if self.show && self.last.elapsed() > Duration::from_millis(250) {
            self.last = Instant::now();
            let mbps = self.done as f64 / 1e6 / self.start.elapsed().as_secs_f64().max(0.001);
            eprint!("\r\x1b[K{name}  {}%  {mbps:.0} MB/s", self.done * 100 / self.total.max(1));
        }
    }
    fn finish(&self) {
        if self.show {
            eprint!("\r\x1b[K");
        }
    }
}

fn size_str(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{b} bytes"),
    }
}

/// Every file / folder to send: (header path, local path, is_dir). Symlinks are skipped.
fn walk(items: &[PathBuf]) -> Result<Vec<(String, PathBuf, bool)>> {
    fn rec(base: &str, p: &Path, out: &mut Vec<(String, PathBuf, bool)>) -> Result<()> {
        let md = std::fs::symlink_metadata(p).with_context(|| format!("{}", p.display()))?;
        if md.file_type().is_symlink() {
            eprintln!("skipped link {}", p.display());
            return Ok(());
        }
        if md.is_dir() {
            out.push((base.to_string(), p.to_path_buf(), true));
            let mut entries: Vec<_> = std::fs::read_dir(p)?.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                rec(&format!("{base}/{}", e.file_name().to_string_lossy()), &e.path(), out)?;
            }
        } else {
            out.push((base.to_string(), p.to_path_buf(), false));
        }
        Ok(())
    }
    let mut out = Vec::new();
    for it in items {
        let name = it
            .canonicalize()
            .ok()
            .and_then(|c| c.file_name().map(|n| n.to_string_lossy().to_string()))
            .with_context(|| format!("{}: no such file or folder", it.display()))?;
        rec(&name, it, &mut out)?;
    }
    Ok(out)
}

fn header(path: &str, local: &Path, dir: bool) -> Result<FileHeader> {
    let md = std::fs::metadata(local)?;
    #[cfg(unix)]
    let mode = std::os::unix::fs::PermissionsExt::mode(&md.permissions()) & 0o777;
    #[cfg(not(unix))]
    let mode = 0;
    let mtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
    Ok(FileHeader { path: path.to_string(), size: if dir { 0 } else { md.len() }, dir, mode, mtime })
}

/// Stream `items` through `send` (one DATA payload per call). Returns (files, bytes).
pub fn write_stream(items: &[PathBuf], send: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<(u64, u64)> {
    let list = walk(items)?;
    let total: u64 = list.iter().filter(|x| !x.2).filter_map(|x| std::fs::metadata(&x.1).ok()).map(|m| m.len()).sum();
    let mut prog = Progress::new(total);
    let (mut files, mut bytes) = (0u64, 0u64);
    let mut buf = vec![0u8; CHUNK + 1];
    for (path, local, dir) in &list {
        let h = header(path, local, *dir)?;
        let mut m = vec![b'H'];
        m.extend(serde_json::to_vec(&h)?);
        send(&m)?;
        if *dir {
            continue;
        }
        let mut f = File::open(local).with_context(|| format!("open {}", local.display()))?;
        let mut left = h.size;
        while left > 0 {
            buf[0] = b'D';
            let want = (left as usize).min(CHUNK);
            let n = f.read(&mut buf[1..=want])?;
            if n == 0 {
                bail!("{} got shorter while sending", local.display());
            }
            send(&buf[..=n])?;
            left -= n as u64;
            prog.add(n as u64, path);
        }
        files += 1;
        bytes += h.size;
    }
    send(b"E")?;
    prog.finish();
    Ok((files, bytes))
}

/// Receive a stream into `dest`; `next` yields DATA payloads. Returns (top-level names, files, bytes).
pub fn read_stream(next: &mut dyn FnMut() -> Result<Vec<u8>>, dest: &Path, overwrite: bool) -> Result<(Vec<String>, u64, u64)> {
    std::fs::create_dir_all(dest).with_context(|| format!("create {}", dest.display()))?;
    let (mut tops, mut files, mut bytes) = (Vec::<String>::new(), 0u64, 0u64);
    let mut prog = Progress::new(u64::MAX);
    prog.show = false;
    loop {
        let m = next()?;
        match m.first() {
            Some(b'E') => break,
            Some(b'H') => {
                let h: FileHeader = serde_json::from_slice(&m[1..]).context("bad file header")?;
                let rel = safe_rel(&h.path)?;
                let top = rel.components().next().map(|c| c.as_os_str().to_string_lossy().to_string()).unwrap_or_default();
                if !tops.contains(&top) {
                    tops.push(top);
                }
                let target = dest.join(&rel);
                if h.dir {
                    std::fs::create_dir_all(&target).with_context(|| format!("create {}", target.display()))?;
                    continue;
                }
                if target.exists() && !overwrite {
                    bail!("{} already exists (add --overwrite to replace it)", target.display());
                }
                if let Some(p) = target.parent() {
                    std::fs::create_dir_all(p)?;
                }
                let tmp = target.with_file_name(format!(".{}.ncmd-part", target.file_name().unwrap_or_default().to_string_lossy()));
                let r = (|| -> Result<()> {
                    let mut f = File::create(&tmp).with_context(|| format!("write {}", target.display()))?;
                    let mut left = h.size;
                    while left > 0 {
                        let d = next()?;
                        if d.first() != Some(&b'D') || (d.len() - 1) as u64 > left {
                            bail!("transfer stream out of order");
                        }
                        f.write_all(&d[1..])?;
                        left -= (d.len() - 1) as u64;
                        prog.add((d.len() - 1) as u64, &h.path);
                    }
                    f.flush()?;
                    if h.mtime > 0 {
                        let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs(h.mtime as u64));
                    }
                    #[cfg(unix)]
                    if h.mode != 0 {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = f.set_permissions(std::fs::Permissions::from_mode(h.mode & 0o777));
                    }
                    Ok(())
                })();
                if let Err(e) = r {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                if overwrite && target.is_file() {
                    let _ = std::fs::remove_file(&target); // Windows rename doesn't replace
                }
                std::fs::rename(&tmp, &target).with_context(|| format!("save {}", target.display()))?;
                files += 1;
                bytes += h.size;
            }
            _ => bail!("transfer stream out of order"),
        }
    }
    Ok((tops, files, bytes))
}

// ------------------------------------------------------------------ server side

/// Called by the remote-control server for a transfer request.
pub fn serve(x: Xfer, mut rx: proto::Receiver<TcpStream>, mut tx: proto::Sender<TcpStream>) -> Result<()> {
    let r = match x {
        Xfer::Upload { dest, overwrite } => {
            let dir = resolve(&dest);
            let mut next = || -> Result<Vec<u8>> {
                loop {
                    let f = rx.recv()?;
                    if f.first() == Some(&proto::DATA) {
                        return Ok(f[1..].to_vec());
                    }
                }
            };
            read_stream(&mut next, &dir, overwrite).map(|(tops, files, bytes)| {
                let what = if tops.len() == 1 { tops[0].clone() } else { format!("{} items", tops.len()) };
                format!("saved {what} ({files} file{}, {}) in {}\n", if files == 1 { "" } else { "s" }, size_str(bytes), dir.display())
            })
        }
        Xfer::Download { path } => {
            let p = resolve(&path);
            if !p.exists() {
                Err(anyhow::anyhow!("{}: no such file or folder", p.display()))
            } else {
                write_stream(&[p], &mut |d| tx.frame(proto::DATA, d)).map(|_| String::new())
            }
        }
    };
    match r {
        Ok(msg) => {
            if !msg.is_empty() {
                tx.frame(proto::OUT, msg.as_bytes())?;
            }
            tx.frame(proto::EXIT, &0i32.to_le_bytes())
        }
        Err(e) => {
            let _ = tx.frame(proto::ERR, format!("ncmd: {e:#}\n").as_bytes());
            tx.frame(proto::EXIT, &1i32.to_le_bytes())
        }
    }
}

// ------------------------------------------------------------------ client side

/// "@pc:folder" / "@pc" / "pc:folder" -> (pc, folder)
pub fn split_target(t: &str) -> (String, String) {
    let t = t.strip_prefix('@').unwrap_or(t);
    match t.split_once(':') {
        Some((pc, path)) => (pc.to_string(), path.to_string()),
        None => (t.to_string(), String::new()),
    }
}

/// Wait for the server's answer after a transfer: print OUT/ERR, return EXIT.
fn finish(rx: &mut proto::Receiver<TcpStream>) -> Result<i32> {
    loop {
        let f = rx.recv()?;
        match f.first() {
            Some(&proto::OUT) => print!("{}", String::from_utf8_lossy(&f[1..])),
            Some(&proto::ERR) => eprint!("{}", String::from_utf8_lossy(&f[1..])),
            Some(&proto::EXIT) if f.len() >= 5 => return Ok(i32::from_le_bytes(f[1..5].try_into()?)),
            Some(&proto::REFUSED) => bail!("{}", String::from_utf8_lossy(&f[1..])),
            _ => {}
        }
    }
}

pub fn send(items: &[String], target: &str, overwrite: bool) -> Result<i32> {
    let (pc, dest) = split_target(target);
    let paths: Vec<PathBuf> = items.iter().map(PathBuf::from).collect();
    for p in &paths {
        if !p.exists() {
            bail!("{}: no such file or folder", p.display());
        }
    }
    let req = proto::Request { xfer: Some(Xfer::Upload { dest, overwrite }), ..Default::default() };
    let (_, mut rx, mut tx) = crate::session(Some(&pc), &req)?;
    let sent = write_stream(&paths, &mut |d| tx.frame(proto::DATA, d));
    // the server may have stopped early (e.g. a file exists): its message says why
    let code = finish(&mut rx);
    match (sent, code) {
        (_, Ok(c)) => Ok(c),
        (Err(e), Err(_)) => Err(e),
        (Ok(_), Err(e)) => Err(e),
    }
}

pub fn get(source: &str, to: Option<&str>, overwrite: bool) -> Result<i32> {
    let (pc, path) = split_target(source);
    if path.is_empty() {
        bail!("say which file or folder: ncmd get @{pc}:<path> (relative paths are in its home folder)");
    }
    let dest = to.map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let req = proto::Request { xfer: Some(Xfer::Download { path }), ..Default::default() };
    let (_, mut rx, _tx) = crate::session(Some(&pc), &req)?;
    let mut err = String::new();
    let mut next = || -> Result<Vec<u8>> {
        loop {
            let f = rx.recv()?;
            match f.first() {
                Some(&proto::DATA) => return Ok(f[1..].to_vec()),
                Some(&proto::ERR) => err.push_str(&String::from_utf8_lossy(&f[1..])),
                Some(&proto::EXIT) => bail!("{}", if err.is_empty() { "transfer ended early".into() } else { err.trim().trim_start_matches("ncmd: ").to_string() }),
                Some(&proto::REFUSED) => bail!("{}", String::from_utf8_lossy(&f[1..])),
                _ => {}
            }
        }
    };
    let (tops, files, bytes) = read_stream(&mut next, &dest, overwrite)?;
    let what = if tops.len() == 1 { tops[0].clone() } else { format!("{} items", tops.len()) };
    eprintln!("got {what} ({files} file{}, {}) in {}", if files == 1 { "" } else { "s" }, size_str(bytes), dest.display());
    finish(&mut rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside() {
        assert_eq!(safe_rel("a/b/c.txt").unwrap(), PathBuf::from("a").join("b").join("c.txt"));
        assert_eq!(safe_rel("dir\\x.txt").unwrap(), PathBuf::from("dir").join("x.txt"));
        for bad in ["../x", "a/../../x", "/etc/passwd", "", "C:\\x", "a/C:/x", "..\\x"] {
            let r = safe_rel(bad);
            assert!(r.is_err() || !r.as_ref().unwrap().is_absolute() && !r.as_ref().unwrap().starts_with(".."), "{bad} -> {r:?}");
        }
        assert!(safe_rel("../x").is_err() && safe_rel("C:\\x").is_err() && safe_rel("").is_err());
        // "/etc/passwd" becomes the relative "etc/passwd" under the target folder
        assert_eq!(safe_rel("/etc/passwd").unwrap(), PathBuf::from("etc").join("passwd"));
    }

    #[test]
    fn targets() {
        assert_eq!(split_target("@pc"), ("pc".into(), "".into()));
        assert_eq!(split_target("@pc:Desktop"), ("pc".into(), "Desktop".into()));
        assert_eq!(split_target("@pc:C:\\temp"), ("pc".into(), "C:\\temp".into()));
    }
}
