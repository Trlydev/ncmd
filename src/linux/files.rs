//! Files on Linux: trash (freedesktop spec), .desktop shortcuts, INI files, file times, images,
//! optical drive tray.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::sys;

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).context("$HOME not set")
}

fn data_home() -> Result<PathBuf> {
    Ok(std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or(home()?.join(".local/share")))
}

// ------------------------------------------------------------------ trash

fn trash_dir() -> Result<PathBuf> {
    Ok(data_home()?.join("Trash"))
}

fn now_iso() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

/// Percent-encode a path for .trashinfo (the spec uses URL escaping).
fn url_path(p: &Path) -> String {
    p.display().to_string().bytes().map(|b| if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn dev_of(p: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(p).ok().map(|m| m.dev())
}

/// The trash for `abs`: the home trash if it's on the same drive, else `<top of that drive>/.Trash-<uid>`
/// (freedesktop trash spec, what file managers use). Returns (trash dir, path to record in .trashinfo).
fn trash_for(abs: &Path) -> Result<(PathBuf, String)> {
    let home_trash = trash_dir()?;
    std::fs::create_dir_all(&home_trash)?;
    let dev = dev_of(abs.parent().unwrap_or(abs));
    if dev.is_some() && dev == dev_of(&home_trash) {
        return Ok((home_trash, url_path(abs)));
    }
    // walk up to the mount point (where the device changes)
    let mut top = abs.parent().unwrap_or(abs).to_path_buf();
    while let Some(up) = top.parent() {
        if dev_of(up) != dev {
            break;
        }
        top = up.to_path_buf();
    }
    let uid = unsafe { libc::getuid() };
    let t = top.join(format!(".Trash-{uid}"));
    std::fs::create_dir_all(&t).with_context(|| format!("{} has no trash and one can't be created there — not moved (nothing deleted)", top.display()))?;
    // on a drive's own trash the path is stored relative to the drive's top
    let rel = abs.strip_prefix(&top).map(|r| url_path(r)).unwrap_or_else(|_| url_path(abs));
    Ok((t, rel))
}

/// Move to the trash — the home trash, or that drive's own trash. Never deletes for good.
pub fn recycle(paths: &[String]) -> Result<usize> {
    let mut n = 0;
    for p in paths {
        let abs = std::path::absolute(p)?;
        if std::fs::symlink_metadata(&abs).is_err() {
            bail!("{}: no such file or folder", abs.display());
        }
        let (t, recorded) = trash_for(&abs)?;
        std::fs::create_dir_all(t.join("files"))?;
        std::fs::create_dir_all(t.join("info"))?;
        let base = abs.file_name().context("can't trash /")?.to_string_lossy().to_string();
        // unique name in the trash
        let mut name = base.clone();
        let mut i = 1;
        while t.join("files").join(&name).exists() || t.join("info").join(format!("{name}.trashinfo")).exists() {
            i += 1;
            name = format!("{base}.{i}");
        }
        let info = t.join("info").join(format!("{name}.trashinfo"));
        std::fs::write(&info, format!("[Trash Info]\nPath={recorded}\nDeletionDate={}\n", now_iso()))?;
        if let Err(e) = std::fs::rename(&abs, t.join("files").join(&name)) {
            let _ = std::fs::remove_file(&info);
            if e.raw_os_error() == Some(libc::EXDEV) {
                bail!("{} couldn't be moved to a trash on its drive — not moved (nothing deleted)", abs.display());
            }
            return Err(e).with_context(|| format!("move {} to the trash", abs.display()));
        }
        n += 1;
    }
    Ok(n)
}

pub fn empty_trash() -> Result<()> {
    let t = trash_dir()?;
    for sub in ["files", "info"] {
        let d = t.join(sub);
        if d.is_dir() {
            std::fs::remove_dir_all(&d)?;
            std::fs::create_dir_all(&d)?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ shortcuts (.desktop)

fn user_dir(key: &str, fallback: &str) -> Result<PathBuf> {
    // ~/.config/user-dirs.dirs: XDG_DESKTOP_DIR="$HOME/Desktop"
    let h = home()?;
    if let Ok(s) = std::fs::read_to_string(h.join(".config/user-dirs.dirs"))
        && let Some(v) = s.lines().find_map(|l| l.strip_prefix(&format!("{key}=")))
    {
        return Ok(PathBuf::from(v.trim_matches('"').replace("$HOME", &h.display().to_string())));
    }
    Ok(h.join(fallback))
}

pub struct Shortcut<'a> {
    pub target: &'a str,
    pub args: Option<&'a str>,
    pub where_: &'a str,
    pub name: Option<&'a str>,
    pub icon: Option<&'a str>,
    pub workdir: Option<&'a str>,
    pub description: Option<&'a str>,
}

/// Quote for a .desktop Exec line.
fn exec_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/-_.=:,+".contains(c)) {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`"))
    }
}

pub fn shortcut(s: &Shortcut) -> Result<PathBuf> {
    let dir = match s.where_.to_lowercase().as_str() {
        "desktop" => user_dir("XDG_DESKTOP_DIR", "Desktop")?,
        "startmenu" | "start" | "programs" => data_home()?.join("applications"),
        "startup" | "autostart" => std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or(home()?.join(".config")).join("autostart"),
        other => std::path::absolute(other)?,
    };
    let (dir, file_name) = if dir.extension().is_some_and(|e| e == "desktop") {
        (dir.parent().unwrap().to_path_buf(), Some(dir.file_stem().unwrap().to_string_lossy().to_string()))
    } else {
        (dir, None)
    };
    std::fs::create_dir_all(&dir)?;
    let url = s.target.contains("://");
    let name = s.name.map(str::to_string).or(file_name).unwrap_or_else(|| {
        Path::new(s.target).file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "shortcut".into())
    });
    let mut body = String::from("[Desktop Entry]\n");
    body.push_str(&format!("Name={name}\n"));
    if url {
        body.push_str(&format!("Type=Link\nURL={}\n", s.target));
    } else {
        let target = if Path::new(s.target).exists() { std::path::absolute(s.target)?.display().to_string() } else { s.target.to_string() };
        let mut exec = exec_quote(&target);
        if let Some(a) = s.args {
            exec.push(' ');
            exec.push_str(a);
        }
        body.push_str(&format!("Type=Application\nExec={exec}\nTerminal=false\n"));
        if let Some(w) = s.workdir {
            body.push_str(&format!("Path={}\n", std::path::absolute(w)?.display()));
        }
    }
    if let Some(i) = s.icon {
        body.push_str(&format!("Icon={i}\n"));
    }
    if let Some(d) = s.description {
        body.push_str(&format!("Comment={d}\n"));
    }
    let safe: String = name.chars().map(|c| if "/\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let path = dir.join(format!("{safe}.desktop"));
    std::fs::write(&path, body)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?; // desktops want it executable
    Ok(path)
}

// ------------------------------------------------------------------ INI

/// Value of `key` in `[section]` (case-insensitive, like Windows' INI functions).
pub fn ini_get(file: &str, section: &str, key: &str) -> Result<Option<String>> {
    let s = std::fs::read_to_string(file).with_context(|| format!("{file}: no such file"))?;
    let mut in_sec = false;
    for line in s.lines() {
        let l = line.trim();
        if l.starts_with('[') && l.ends_with(']') {
            in_sec = l[1..l.len() - 1].trim().eq_ignore_ascii_case(section);
        } else if in_sec
            && let Some((k, v)) = l.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            return Ok(Some(v.trim().to_string()));
        }
    }
    Ok(None)
}

/// value None = delete key; key None = delete section. Keeps everything else as it was.
pub fn ini_write(file: &str, section: &str, key: Option<&str>, value: Option<&str>) -> Result<()> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let (mut in_sec, mut seen_sec, mut done) = (false, false, false);
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') && l.ends_with(']') {
            if in_sec && !done && key.is_some() && value.is_some() {
                out.push(format!("{}={}", key.unwrap(), value.unwrap()));
                done = true;
            }
            in_sec = l[1..l.len() - 1].trim().eq_ignore_ascii_case(section);
            seen_sec |= in_sec;
            if in_sec && key.is_none() {
                continue; // dropping the whole section
            }
        } else if in_sec {
            if key.is_none() {
                continue;
            }
            if let Some((k, _)) = l.split_once('=')
                && k.trim().eq_ignore_ascii_case(key.unwrap())
            {
                if let Some(v) = value {
                    out.push(format!("{}={v}", k.trim()));
                }
                done = true;
                continue;
            }
        }
        out.push(line.to_string());
    }
    if let (Some(k), Some(v)) = (key, value)
        && !done
    {
        if !seen_sec {
            if out.last().is_some_and(|l| !l.trim().is_empty()) {
                out.push(String::new());
            }
            out.push(format!("[{section}]"));
        }
        out.push(format!("{k}={v}"));
    }
    std::fs::write(file, out.join("\n") + "\n").with_context(|| format!("write {file}"))
}

// ------------------------------------------------------------------ file times

#[derive(Serialize)]
pub struct Times {
    pub path: String,
    pub created: String,
    pub modified: String,
    pub accessed: String,
}

fn fmt(t: std::io::Result<std::time::SystemTime>) -> String {
    let Ok(t) = t else { return "?".into() };
    let secs = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as libc::time_t).unwrap_or(0);
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&secs, &mut tm);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

pub fn get(p: &Path) -> Result<Times> {
    let m = std::fs::metadata(p).with_context(|| format!("{}: no such file", p.display()))?;
    Ok(Times { path: p.display().to_string(), created: fmt(m.created()), modified: fmt(m.modified()), accessed: fmt(m.accessed()) })
}

/// "now", "2026-12-16", "2026-12-16 15:30[:05]" (local time) → Unix seconds.
pub fn parse_time(s: &str) -> Result<i64> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("now") {
        return Ok(unsafe { libc::time(std::ptr::null_mut()) } as i64);
    }
    let bad = || anyhow::anyhow!("'{s}': use a time like 2026-12-16, \"2026-12-16 15:30\" or now");
    let (date, time) = s.split_once([' ', 'T']).unwrap_or((s, "00:00:00"));
    let d: Vec<i32> = date.split('-').map(|x| x.parse().map_err(|_| bad())).collect::<Result<_>>()?;
    let t: Vec<i32> = time.split(':').map(|x| x.parse().map_err(|_| bad())).collect::<Result<_>>()?;
    if d.len() != 3 || t.is_empty() || t.len() > 3 || !(1..=12).contains(&d[1]) || !(1..=31).contains(&d[2]) {
        return Err(bad());
    }
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = d[0] - 1900;
        tm.tm_mon = d[1] - 1;
        tm.tm_mday = d[2];
        tm.tm_hour = t[0];
        tm.tm_min = *t.get(1).unwrap_or(&0);
        tm.tm_sec = *t.get(2).unwrap_or(&0);
        tm.tm_isdst = -1;
        let v = libc::mktime(&mut tm);
        if v == -1 {
            return Err(bad());
        }
        Ok(v as i64)
    }
}

/// Set modified / accessed (Linux can't set the creation time — the kernel doesn't allow it).
pub fn set(p: &Path, modified: Option<i64>, accessed: Option<i64>) -> Result<()> {
    let ts = |v: Option<i64>| libc::timespec { tv_sec: v.unwrap_or(0) as libc::time_t, tv_nsec: if v.is_some() { 0 } else { libc::UTIME_OMIT } };
    let times = [ts(accessed), ts(modified)];
    let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes())?;
    if unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), 0) } != 0 {
        bail!("set times of {}: {}", p.display(), std::io::Error::last_os_error());
    }
    Ok(())
}

// ------------------------------------------------------------------ images

pub fn convert_image(src: &Path, dst: &Path, width: Option<u32>, height: Option<u32>, quality: Option<u32>) -> Result<(u32, u32)> {
    let img = image::open(src).with_context(|| format!("{}: not an image this can read", src.display()))?;
    let (w0, h0) = (img.width(), img.height());
    let (tw, th) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, ((h0 as u64 * w as u64) / w0.max(1) as u64).max(1) as u32),
        (None, Some(h)) => (((w0 as u64 * h as u64) / h0.max(1) as u64).max(1) as u32, h),
        (None, None) => (w0, h0),
    };
    let img = if (tw, th) != (w0, h0) { img.resize_exact(tw, th, image::imageops::FilterType::CatmullRom) } else { img };
    let ext = dst.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let tmp = dst.with_extension(format!("{ext}.ncmd-tmp"));
    match ext.as_str() {
        "jpg" | "jpeg" => {
            let f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
            image::codecs::jpeg::JpegEncoder::new_with_quality(f, quality.unwrap_or(90).clamp(1, 100) as u8).encode_image(&img.to_rgb8())?;
        }
        "png" | "bmp" | "gif" | "tif" | "tiff" => {
            let fmt = image::ImageFormat::from_extension(&ext).context("unknown image type")?;
            img.save_with_format(&tmp, fmt)?;
        }
        "" => bail!("{}: give the output file an extension (.png .jpg .bmp .tif .gif)", dst.display()),
        e => bail!("can't write .{e} files (use .png .jpg .bmp .tif .gif)"),
    }
    std::fs::rename(&tmp, dst)?;
    Ok((tw, th))
}

// ------------------------------------------------------------------ optical drive

pub fn door(drive: Option<&str>, open: bool) -> Result<String> {
    let dev = match drive {
        Some(d) if d.starts_with('/') => d.to_string(),
        Some(d) => format!("/dev/{d}"),
        None => ["/dev/cdrom", "/dev/sr0"].iter().find(|p| Path::new(p).exists()).map(|s| s.to_string()).context("this PC has no CD/DVD drive")?,
    };
    sys::run("eject", &if open { vec![dev.as_str()] } else { vec!["-t", dev.as_str()] })?;
    Ok(dev)
}
