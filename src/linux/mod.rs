//! The Linux implementation: what ncmd does on a Linux PC.
pub mod agent;
pub mod audio;
pub mod ddc;
pub mod extras;
pub mod desktop;
pub mod files;
pub mod input;
pub mod look;
pub mod media;
pub mod power;
pub mod process;
pub mod service;
pub mod setup;
pub mod sys;
pub mod updates;
pub mod wm;
pub mod xkb;

use anyhow::{Context, Result, bail};
use clap::Parser;

use crate::cli::args::*;
use crate::util::print_json;

/// Nested commands (script, repeat): parse and run like a top-level one.
pub fn run_args(args: &[String], json: bool) -> Result<i32> {
    let cli = Cli::try_parse_from(std::iter::once("ncmd".to_string()).chain(args.iter().cloned()))?;
    dispatch(cli.cmd, json || cli.json, args)
}

fn read_input(src: &str) -> Result<String> {
    use std::io::Read;
    let s = if src == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s
    } else {
        std::fs::read_to_string(src).with_context(|| format!("read {src}"))?
    };
    Ok(if s.contains('\u{feff}') { s.replace('\u{feff}', "") } else { s })
}

/// A command that only exists on Windows: say how to run it on a Windows PC instead of "not found".
fn windows_only(name: &str, args: &[String]) -> anyhow::Error {
    let rest = args.iter().skip_while(|a| a.starts_with('-')).cloned().collect::<Vec<_>>().join(" ");
    anyhow::anyhow!("`{name}` is a Windows command — to use it on a Windows PC: ncmd @<pc> {rest}")
}

/// Commands that need the graphical session (or, for power, its polkit rights). From SSH they go
/// to the agent in the desktop session.
fn needs_desktop(cmd: &Cmd) -> bool {
    // only changes a setting and restarts the agent (relaying it would cut its own connection)
    if let Cmd::Clip(ClipCmd::Sync { .. }) = cmd {
        return false;
    }
    matches!(
        cmd,
        Cmd::Win(_)
            | Cmd::Monitor(_)
            | Cmd::Brightness(_)
            | Cmd::SetDisplay(_)
            | Cmd::Lock
            | Cmd::Workspace { .. }
            | Cmd::Dnd { .. }
            | Cmd::Bluetooth { .. }
            | Cmd::DarkMode { .. }
            | Cmd::Wallpaper { .. }
            | Cmd::NightLight { .. }
            | Cmd::Drive(_)
            | Cmd::Unlock
            | Cmd::Sleep { .. }
            | Cmd::Hibernate { .. }
            | Cmd::Shutdown(_)
            | Cmd::Reboot(_)
            | Cmd::Logoff { .. }
            | Cmd::KeepAwake { .. }
            | Cmd::Key(_)
            | Cmd::Type { .. }
            | Cmd::Mouse(_)
            | Cmd::Clip(_)
            | Cmd::Msgbox(_)
            | Cmd::Confirm { .. }
            | Cmd::Notify { .. }
            | Cmd::Screenshot(_)
            | Cmd::GetPixel { .. }
            | Cmd::Exec(_)
            | Cmd::Media(_)
            | Cmd::Diag
    )
}

pub fn dispatch(cmd: Cmd, json: bool, args: &[String]) -> Result<i32> {
    if needs_desktop(&cmd) && !agent::relayed() && !agent::has_desktop() && std::env::var_os("NCMD_NO_RELAY").is_none() {
        if agent::running().is_some() {
            return agent::relay(args);
        }
        // no agent: borrow the desktop's variables and try here (works for most things but
        // power actions, which polkit only allows from inside the session)
        if !agent::import_desktop_env() {
            debug!("no desktop session found for {:?}", args.first());
        }
    }
    match cmd {
        Cmd::Vol(v) => match v {
            VolCmd::Get(d) => {
                let s = audio::get(d.mic, d.device.as_deref())?;
                if json { print_json(&s) } else { println!("{}% {}({})", s.volume, if s.muted { "muted " } else { "" }, s.device) }
            }
            VolCmd::Set { percent, dev } => audio::set(dev.mic, dev.device.as_deref(), percent)?,
            VolCmd::Change { delta, dev } => {
                audio::change(dev.mic, dev.device.as_deref(), delta)?;
            }
            VolCmd::Mute { state, dev } => {
                audio::mute(dev.mic, dev.device.as_deref(), state)?;
            }
            VolCmd::Devices => {
                let d = audio::devices()?;
                if json {
                    print_json(&d)
                } else {
                    for x in d {
                        println!("{} {:9} {}", if x.default { "*" } else { " " }, x.kind, x.name)
                    }
                }
            }
            VolCmd::Default { name, mic, .. } => {
                let n = audio::set_default(mic, &name)?;
                eprintln!("default {} device: {n}", if mic { "recording" } else { "playback" });
            }
            VolCmd::Apps { mic } => {
                let s = audio::sessions(mic)?;
                if json {
                    print_json(&s)
                } else {
                    for x in s {
                        println!("{:>6}  {:<28} {:>5.1}%{}  [{}]", x.pid, x.process, x.volume, if x.muted { " muted" } else { "" }, x.device)
                    }
                }
            }
            VolCmd::App { process, percent, relative, mic } => {
                audio::app(mic, &process, if relative { audio::AppOp::Change(percent) } else { audio::AppOp::Set(percent) })?
            }
            VolCmd::AppMute { process, state, mic } => audio::app(mic, &process, audio::AppOp::Mute(state))?,
        },
        Cmd::Media(m) => {
            use media::Action as A;
            let act = |a: MediaApp, x: A| media::control(a.app.as_deref(), x).map(|_| ());
            match m {
                MediaCmd::Play(a) => act(a, A::Play)?,
                MediaCmd::Pause(a) => act(a, A::Pause)?,
                MediaCmd::Toggle(a) => act(a, A::Toggle)?,
                MediaCmd::Next(a) => act(a, A::Next)?,
                MediaCmd::Prev(a) => act(a, A::Prev)?,
                MediaCmd::Stop(a) => act(a, A::Stop)?,
                MediaCmd::Info(a) => {
                    let i = media::info(a.app.as_deref())?;
                    if json {
                        print_json(&i)
                    } else {
                        let who = if i.artist.is_empty() { i.title.clone() } else { format!("{} — {}", i.artist, i.title) };
                        let fmt = |s: f64| format!("{}:{:02}", s as u64 / 60, s as u64 % 60);
                        let time = if i.duration_s > 0.0 { format!("  {}/{}", fmt(i.position_s), fmt(i.duration_s)) } else { String::new() };
                        println!("{} [{}] {}{}", i.app, i.status, who, time)
                    }
                }
                MediaCmd::List => {
                    let l = media::list()?;
                    if json {
                        print_json(&l)
                    } else if l.is_empty() {
                        println!("nothing is reporting media right now")
                    } else {
                        for i in l {
                            let who = if i.artist.is_empty() { i.title } else { format!("{} — {}", i.artist, i.title) };
                            println!("{:<16} {:<8} {who}", i.app, i.status)
                        }
                    }
                }
            }
        }
        Cmd::Proc(p) => {
            return match p {
                ProcCmd::List { filter } => {
                    let f = filter.map(|f| f.to_lowercase());
                    let mut l = process::list()?;
                    l.retain(|p| f.as_ref().is_none_or(|f| p.name.to_lowercase().contains(f.as_str())));
                    if json {
                        print_json(&l)
                    } else {
                        for p in l {
                            println!("{:>6} {:>6}  {}", p.pid, p.ppid, p.name)
                        }
                    }
                    Ok(0)
                }
                ProcCmd::Kill { targets, tree } => {
                    if targets.is_empty() {
                        bail!("no target given");
                    }
                    for t in &targets {
                        process::kill(t, tree)?;
                    }
                    Ok(0)
                }
                ProcCmd::Close { target } => process::close(&target).map(|_| 0),
                ProcCmd::Priority { target, level } => process::set_priority(&target, level).map(|_| 0),
                ProcCmd::Exists { target } => Ok(if process::resolve(&target)?.is_empty() { 1 } else { 0 }),
                ProcCmd::WaitClose { target, timeout } => Ok(if process::wait_close(&target, timeout)? { 0 } else { 1 }),
                ProcCmd::Suspend { target } => {
                    eprintln!("suspended {} process(es)", process::suspend(&target, true)?);
                    Ok(0)
                }
                ProcCmd::Resume { target } => {
                    eprintln!("resumed {} process(es)", process::suspend(&target, false)?);
                    Ok(0)
                }
                ProcCmd::Affinity { target, cpus: None } => {
                    for p in process::resolve(&target)? {
                        let c = process::get_affinity(p.pid)?;
                        println!("{:>6} {:<24} cpus {}", p.pid, p.name, c.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(","));
                    }
                    Ok(0)
                }
                ProcCmd::Affinity { target, cpus: Some(c) } => process::set_affinity(&target, process::parse_cpus(&c)?).map(|_| 0),
            };
        }
        Cmd::Exec(e) => {
            if e.as_user.is_some() {
                return Err(windows_only("exec --as", args));
            }
            let code = process::exec(&e.program, &e.args, e.cwd.as_deref(), e.elevate, e.wait)?;
            return Ok(code.unwrap_or(0));
        }
        Cmd::Win(w) => return win(w, json, args),
        Cmd::Key(k) => {
            let mode = if k.down {
                input::KeyMode::Down
            } else if k.up {
                input::KeyMode::Up
            } else {
                input::KeyMode::Press
            };
            for c in &k.combos {
                input::parse_combo(c)?; // validate everything before creating the device
            }
            let mut dev = input::Device::new()?;
            for r in 0..k.repeat.max(1) {
                for (i, c) in k.combos.iter().enumerate() {
                    if r > 0 || i > 0 {
                        crate::util::sleep_ms(k.delay);
                    }
                    input::key_combo(&mut dev, c, mode, k.hold)?;
                }
            }
        }
        Cmd::Type { text, delay } => input::type_text(&text, delay)?,
        Cmd::Mouse(m) => match m {
            MouseCmd::Pos => {
                let (x, y) = input::pos()?;
                if json { println!("{{\"x\":{x},\"y\":{y}}}") } else { println!("{x} {y}") }
            }
            MouseCmd::Move { x, y } => input::move_to(x, y)?,
            MouseCmd::MoveBy { dx, dy } => input::move_by(dx, dy)?,
            MouseCmd::Click { button, double, at, restore } => {
                let orig = if restore { input::pos().ok() } else { None };
                if let Some(p) = &at {
                    input::move_to(p[0], p[1])?;
                    crate::util::sleep_ms(30);
                }
                let mut dev = input::Device::new()?;
                input::button(&mut dev, button, input::KeyMode::Press, if double { 2 } else { 1 })?;
                drop(dev);
                if let Some((x, y)) = orig {
                    input::move_to(x, y)?;
                }
            }
            MouseCmd::Down { button } => input::button(&mut input::Device::new()?, button, input::KeyMode::Down, 1)?,
            MouseCmd::Up { button } => input::button(&mut input::Device::new()?, button, input::KeyMode::Up, 1)?,
            MouseCmd::Scroll { notches } => input::Device::new()?.wheel(notches, false)?,
            MouseCmd::Hscroll { notches } => input::Device::new()?.wheel(notches, true)?,
            MouseCmd::Drag { x1, y1, x2, y2, button, duration } => {
                input::move_to(x1, y1)?;
                let mut dev = input::Device::new()?;
                input::button(&mut dev, button, input::KeyMode::Down, 1)?;
                let steps = (duration / 15).max(2) as i32;
                for i in 1..=steps {
                    input::move_to(x1 + (x2 - x1) * i / steps, y1 + (y2 - y1) * i / steps)?;
                    crate::util::sleep_ms(15);
                }
                input::button(&mut dev, button, input::KeyMode::Up, 1)?;
            }
        },
        Cmd::Monitor(m) => match m {
            MonitorCmd::Off { delay } | MonitorCmd::Low { delay } => {
                crate::util::sleep_ms(delay);
                wm::power(false)?
            }
            MonitorCmd::On => wm::power(true)?,
            MonitorCmd::List => {
                let l = wm::monitors()?;
                if json {
                    print_json(&l)
                } else {
                    for m in l {
                        println!("{} {}{:<14} {}x{} @ {}Hz  pos {},{}", m.index, if m.primary { "*" } else { " " }, m.device, m.width, m.height, m.refresh_hz, m.x, m.y)
                    }
                }
            }
            MonitorCmd::Modes { monitor } => {
                let l = wm::modes(monitor)?;
                if json {
                    print_json(&l)
                } else {
                    for m in l {
                        println!("{}x{} @ {}Hz", m.width, m.height, m.refresh_hz)
                    }
                }
            }
            MonitorCmd::Input { input: None, monitor } => {
                let l = ddc::get_inputs(monitor)?;
                if json {
                    print_json(&l)
                } else {
                    for m in l {
                        println!("monitor {} {:<28} input {}", m.monitor, m.name, m.current)
                    }
                }
            }
            MonitorCmd::Input { input: Some(i), monitor } => eprintln!("{}", ddc::set_input(monitor, &i)?),
        },
        Cmd::Brightness(b) => match b {
            BrightnessCmd::Get { monitor } => {
                let l = ddc::get_brightness(monitor)?;
                if json {
                    print_json(&l)
                } else {
                    for x in l {
                        println!("{:>3}%  {}", x.percent, x.source)
                    }
                }
            }
            BrightnessCmd::Set { percent, monitor } => {
                ddc::set_brightness(monitor, percent, false)?;
            }
            BrightnessCmd::Change { delta, monitor } => {
                ddc::set_brightness(monitor, delta, true)?;
            }
        },
        Cmd::SetDisplay(s) => {
            let (w, h) = match &s.resolution {
                Some(r) => {
                    let (a, b) = r.split_once(['x', 'X']).context("resolution must look like 1920x1080")?;
                    (Some(a.trim().parse()?), Some(b.trim().parse()?))
                }
                None => (None, None),
            };
            wm::set_mode(s.monitor, w, h, s.hz)?;
        }
        Cmd::Clip(c) => match c {
            ClipCmd::Get { from: None } => print!("{}", desktop::clip_get()?),
            ClipCmd::Get { from: Some(pc) } => eprintln!("{}", crate::common::clipsync::fetch(&pc)?),
            ClipCmd::Send { to } => eprintln!("{}", crate::common::clipsync::send(&to)?),
            ClipCmd::Watch => crate::common::clipsync::watch()?,
            ClipCmd::Sync { pc: None, .. } => {
                let l = crate::common::clipsync::list();
                if l.is_empty() {
                    println!("clipboard sync is off — `ncmd clip sync @<pc> on` keeps text in sync with another PC");
                } else {
                    println!("clipboard in sync with: {}", l.join(", "));
                }
            }
            ClipCmd::Sync { pc: Some(pc), state } => {
                let on = state.is_none_or(|s| s == crate::util::OnOff::On);
                println!("{}", crate::common::clipsync::set(&pc, on)?);
                println!("{}", crate::common::remote::reload_agent());
            }
            ClipCmd::Set { text } => desktop::clip_set(&if text == "-" { read_input("-")? } else { text })?,
            ClipCmd::FromFile { path } => desktop::clip_set(&read_input(&path)?)?,
            ClipCmd::ToFile { path } => std::fs::write(&path, desktop::clip_get()?)?,
            ClipCmd::Clear => desktop::clip_clear()?,
        },
        Cmd::Notify { title, text, icon, timeout } => desktop::notify(&title, &text, icon, timeout)?,
        Cmd::Msgbox(m) => {
            let (name, code) = desktop::msgbox(&m.text, &m.title, m.icon, m.buttons)?;
            println!("{name}");
            return Ok(code);
        }
        Cmd::Confirm { text, title, cmd } => {
            let (name, _) = desktop::msgbox(&text, &title, crate::cli::types::Icon::Question, crate::cli::types::Buttons::YesNo)?;
            if name != "yes" {
                return Ok(7);
            }
            return run_args(&cmd, json);
        }
        Cmd::Speak { text, rate, volume, .. } => desktop::speak(&text, rate, volume)?,
        Cmd::Beep { freq, ms, sys } => match sys {
            Some(s) => desktop::sys_sound(s)?,
            None => desktop::beep(freq, ms)?,
        },
        Cmd::Play { file, volume, for_ms, repeat, background } => {
            if background {
                use std::os::unix::process::CommandExt;
                let mut a = vec!["play".to_string(), std::path::absolute(&file)?.display().to_string()];
                if let Some(v) = volume {
                    a.extend(["--volume".into(), v.to_string()]);
                }
                if let Some(ms) = for_ms {
                    a.extend(["--for".into(), ms.to_string()]);
                }
                if repeat {
                    a.push("--loop".into());
                }
                let mut c = std::process::Command::new(std::env::current_exe()?);
                c.args(&a).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
                unsafe {
                    c.pre_exec(|| {
                        libc::setsid();
                        Ok(())
                    });
                }
                c.spawn()?;
            } else {
                desktop::play(&desktop::Play { file: &file, volume, for_ms, repeat })?;
            }
        }
        Cmd::Screenshot(sh) => {
            if sh.file.is_none() && !sh.clipboard {
                bail!("give an output file and/or --clipboard");
            }
            crate::util::sleep_ms(sh.delay);
            let png = if let Some(sel) = &sh.window {
                let w = wm::resolve(sel)?.remove(0);
                // the window's area of the screen (bring it to the front first)
                let _ = wm::focus(&w);
                crate::util::sleep_ms(150);
                let w = wm::refresh(&w).unwrap_or(w);
                desktop::capture_png_area(desktop::Area::Region(w.x, w.y, w.width, w.height))?
            } else if let Some(i) = sh.monitor {
                let mons = wm::monitors()?;
                let m = mons.iter().find(|m| m.index == i).with_context(|| format!("no monitor {i} (see `ncmd monitor list`)"))?;
                desktop::capture_png_area(desktop::Area::Output(&m.device))?
            } else {
                desktop::capture_png(sh.region.as_ref().map(|r| (r[0], r[1], r[2], r[3])))?
            };
            if let Some(f) = &sh.file {
                let fp = std::path::absolute(f)?;
                if fp.extension().is_some_and(|e| !e.eq_ignore_ascii_case("png")) {
                    let tmp = fp.with_extension("ncmd-shot.png");
                    std::fs::write(&tmp, &png)?;
                    let r = files::convert_image(&tmp, &fp, None, None, None);
                    let _ = std::fs::remove_file(&tmp);
                    r?;
                } else {
                    std::fs::write(&fp, &png)?;
                }
            }
            if sh.clipboard {
                desktop::clip_image(&png)?;
            }
        }
        Cmd::GetPixel { x, y } => {
            let (px, py) = match (x, y) {
                (Some(x), Some(y)) => (x, y),
                _ => input::pos()?,
            };
            let (r, g, b) = desktop::get_pixel(px, py)?;
            if json {
                println!("{{\"x\":{px},\"y\":{py},\"r\":{r},\"g\":{g},\"b\":{b},\"hex\":\"#{r:02X}{g:02X}{b:02X}\"}}")
            } else {
                println!("#{r:02X}{g:02X}{b:02X}  rgb({r}, {g}, {b})")
            }
        }
        Cmd::EmptyBin { .. } => files::empty_trash()?,
        Cmd::Recycle { paths } => eprintln!("moved {} item(s) to the trash", files::recycle(&paths)?),
        Cmd::Shortcut(a) => {
            if a.hotkey.is_some() {
                bail!("shortcut hotkeys are a Windows feature — on Linux use `ncmd hotkey add <keys> <command>`");
            }
            let (target, sargs) = match &a.ncmd {
                Some(c) => (std::env::current_exe()?.display().to_string(), Some(c.clone())),
                None => (a.target.clone().unwrap_or_default(), a.args.clone()),
            };
            let location = match (&a.ncmd, &a.target) {
                (Some(_), Some(t)) => t.clone(),
                _ => a.location.clone(),
            };
            let name = a.name.clone().or_else(|| a.ncmd.as_ref().map(|c| format!("ncmd {c}")));
            let p = files::shortcut(&files::Shortcut {
                target: &target,
                args: sargs.as_deref(),
                where_: &location,
                name: name.as_deref(),
                icon: a.icon.as_deref(),
                workdir: a.workdir.as_deref(),
                description: a.description.as_deref(),
            })?;
            println!("{}", p.display());
        }
        Cmd::Ini(i) => match i {
            IniCmd::Get { file, section, key } => match files::ini_get(&file, &section, &key)? {
                Some(v) => println!("{v}"),
                None => return Ok(1),
            },
            IniCmd::Set { file, section, key, value } => files::ini_write(&file, &section, Some(&key), Some(&value))?,
            IniCmd::Del { file, section, key } => files::ini_write(&file, &section, key.as_deref(), None)?,
        },
        Cmd::File(FileCmd::Time { path, modified, created, accessed, all, from }) => {
            let p = std::path::absolute(&path)?;
            if created.is_some() {
                bail!("Linux can't set a file's creation time (the kernel doesn't allow it); --modified and --accessed work");
            }
            if let Some(src) = from {
                let m = std::fs::metadata(std::path::absolute(&src)?)?;
                let secs = |t: std::io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
                files::set(&p, secs(m.modified()), secs(m.accessed()))?;
            } else if all.is_some() || modified.is_some() || accessed.is_some() {
                let t = |o: &Option<String>| o.as_deref().or(all.as_deref()).map(files::parse_time).transpose();
                files::set(&p, t(&modified)?, t(&accessed)?)?;
            }
            let t = files::get(&p)?;
            if json { print_json(&t) } else { println!("modified {}\ncreated  {}\naccessed {}", t.modified, t.created, t.accessed) }
        }
        Cmd::Image(ImageCmd::Convert { files: fs, to, width, height, quality }) => {
            let pairs: Vec<(std::path::PathBuf, std::path::PathBuf)> = match (&to, fs.as_slice()) {
                (Some(ext), many) => many.iter().map(|f| {
                    let s = std::path::absolute(f).unwrap_or_else(|_| f.into());
                    let d = s.with_extension(ext.trim_start_matches('.'));
                    (s, d)
                }).collect(),
                (None, [a, b]) => vec![(std::path::absolute(a)?, std::path::absolute(b)?)],
                (None, _) => bail!("give an input and an output file, or several inputs and --to <type>"),
            };
            for (src, dst) in pairs {
                let (w, h) = files::convert_image(&src, &dst, width, height, quality)?;
                println!("{} ({w}x{h})", dst.display());
            }
        }
        Cmd::Cdrom { action, drive } => {
            let open = matches!(action, OpenClose::Open);
            let d = files::door(drive.as_deref(), open)?;
            eprintln!("{d}: {}", if open { "opened" } else { "closed" });
        }
        Cmd::Service(sc) => match sc {
            ServiceCmd::List { filter, running } => {
                let f = filter.map(|f| f.to_lowercase());
                let l: Vec<_> = service::list()?
                    .into_iter()
                    .filter(|x| !running || x.state == "running")
                    .filter(|x| f.as_ref().is_none_or(|f| x.name.to_lowercase().contains(f.as_str()) || x.display_name.to_lowercase().contains(f.as_str())))
                    .collect();
                if json {
                    print_json(&l)
                } else {
                    for x in l {
                        println!("{:<9} {:<32} {}", x.state, x.name, x.display_name)
                    }
                }
            }
            ServiceCmd::Status { name } => {
                let st = service::status(&name)?;
                if json {
                    print_json(&st)
                } else {
                    println!("{} ({}): {}, startup {}{}", st.display_name, st.name, st.state, st.startup, if st.pid > 0 { format!(", pid {}", st.pid) } else { String::new() })
                }
            }
            ServiceCmd::Start { name, .. } => eprintln!("{}", service::control(&name, service::Action::Start)?),
            ServiceCmd::Stop { name, .. } => eprintln!("{}", service::control(&name, service::Action::Stop)?),
            ServiceCmd::Restart { name, .. } => eprintln!("{}", service::control(&name, service::Action::Restart)?),
            ServiceCmd::Pause { name, .. } => eprintln!("{}", service::control(&name, service::Action::Pause)?),
            ServiceCmd::Continue { name, .. } => eprintln!("{}", service::control(&name, service::Action::Continue)?),
            ServiceCmd::Startup { name, kind } => eprintln!("{}", service::set_startup(&name, kind)?),
        },
        Cmd::Shell { set_default: Some(_), .. } => bail!("on Linux `ncmd shell` uses $SHELL; pick another with --using bash|zsh|fish|<path>"),
        Cmd::Shell { command, using, .. } => {
            if command.is_empty() {
                println!("shell: {}  (ncmd shell \"<command>\", or `-` to read a script from stdin)", std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()));
                return Ok(0);
            }
            let script = if command.len() == 1 && command[0] == "-" { read_input("-")? } else { command.join(" ") };
            return service::shell(&script, using.as_deref());
        }
        Cmd::Admin { .. } => bail!("on Linux use sudo (or `ncmd exec --elevate <program>` for a polkit prompt); `ncmd admin` is for Windows PCs (ncmd @<pc> admin …)"),
        Cmd::Workspace { name: None, window: None, .. } => {
            let l = wm::workspaces()?;
            if json {
                print_json(&l)
            } else {
                for w in l {
                    println!("{} {:<10} {:>2} window{}  {}", if w.active { "*" } else { " " }, w.name, w.windows, if w.windows == 1 { " " } else { "s" }, w.monitor);
                }
            }
        }
        Cmd::Workspace { name: Some(n), window: None, .. } => wm::switch_workspace(&n)?,
        Cmd::Workspace { name: Some(n), window: Some(sel), follow } => {
            for w in wm::resolve(&sel)?.into_iter().take(1) {
                wm::move_to_workspace(&w, &n, follow)?;
            }
        }
        Cmd::Workspace { name: None, window: Some(_), .. } => bail!("say which workspace: ncmd workspace 3 --move active"),
        Cmd::Dnd { state } => println!("{}", extras::dnd(state)?),
        Cmd::Bluetooth { state } => println!("{}", look::bluetooth(state)?),
        Cmd::DarkMode { state } => println!("{}", look::dark_mode(state)?),
        Cmd::Wallpaper { image, fit, monitor } => println!("{}", look::wallpaper(image.as_deref(), fit, monitor)?),
        Cmd::NightLight { value } => eprintln!("{}", extras::night_light(&value)?),
        Cmd::Drive(d) => match d {
            DriveCmd::List => {
                let l = extras::drives()?;
                if json {
                    print_json(&l)
                } else if l.is_empty() {
                    println!("no USB / removable drives");
                } else {
                    for x in l {
                        println!("{:<12} {:<16} {:>7} {:<6} {}", x.device, if x.label.is_empty() { "-" } else { &x.label }, x.size, x.fstype, if x.mountpoint.is_empty() { "(not mounted)" } else { &x.mountpoint });
                    }
                }
            }
            DriveCmd::Mount { name } => println!("{}", extras::mount(name.as_deref())?),
            DriveCmd::Unmount { name } => eprintln!("{}", extras::unmount(name.as_deref())?),
            DriveCmd::Eject { name } => eprintln!("{}", extras::eject(name.as_deref())?),
        },
        Cmd::Lock => power::lock()?,
        Cmd::Unlock => {
            let pw = ncmd_client::secret_for(args, "this PC")?.context("no password given")?;
            eprintln!("{}", power::unlock(&pw)?);
        }
        Cmd::Sleep { force } => power::sleep(force)?,
        Cmd::Hibernate { force } => power::hibernate(force)?,
        Cmd::Shutdown(a) => power::exit(power::Exit::Shutdown, a.force, a.delay, a.message.as_deref())?,
        Cmd::Reboot(a) => power::exit(power::Exit::Reboot, a.force, a.delay, a.message.as_deref())?,
        Cmd::Logoff { .. } => power::logoff()?,
        Cmd::AbortShutdown => power::abort_shutdown()?,
        Cmd::KeepAwake { seconds, display } => power::keep_awake(seconds, display)?,
        Cmd::Repeat { count, interval, cmd } => {
            let mut i = 0u64;
            while count == 0 || i < count {
                if i > 0 {
                    crate::util::sleep_ms(interval);
                }
                run_args(&cmd, json)?;
                i += 1;
            }
        }
        Cmd::Script { file } => {
            let text = read_input(&file)?;
            for (n, line) in text.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                    continue;
                }
                let a = crate::util::split_line(line);
                let a: Vec<String> = match a.first().map(|s| s.to_lowercase()) {
                    Some(f) if f == "ncmd" => a[1..].to_vec(),
                    _ => a,
                };
                run_args(&a, json).with_context(|| format!("{file}:{}: {line}", n + 1))?;
            }
        }
        Cmd::Log(l) => match l {
            LogCmd::Show { lines } => match crate::log::tail(lines) {
                Ok(s) => println!("{s}"),
                Err(_) => println!("(no log yet at {})", crate::log::path().display()),
            },
            LogCmd::Path => println!("{}", crate::log::path().display()),
            LogCmd::Open => {
                process::exec(&crate::log::path().display().to_string(), &[], None, false, false)?;
            }
            LogCmd::Clear => crate::log::clear()?,
        },
        Cmd::Diag => {
            println!("ncmd {}", env!("CARGO_PKG_VERSION"));
            println!("os: {}", crate::log::os_version());
            println!("session: {} ({})", std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "?".into()), std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "?".into()));
            println!("log: {}", crate::log::path().display());
            println!("\naudio:");
            match audio::devices() {
                Ok(l) => l.iter().for_each(|d| println!("  {} {:9} {}", if d.default { "*" } else { " " }, d.kind, d.name)),
                Err(e) => println!("  {e:#}"),
            }
        }
        Cmd::Help { topic } => crate::help::help(&topic),
        Cmd::Completions { shell } => crate::cli::print_completions(shell)?,
        Cmd::Settings { name, value } => crate::common::settings::run(name.as_deref(), value.as_deref(), json)?,
        Cmd::Discover => return ncmd_client::cmd_discover(),
        Cmd::Login { target, key, password } => {
            let cred = match (key, password) {
                (Some(k), _) => ncmd_client::Cred::Key(k),
                (None, Some(p)) => ncmd_client::Cred::Password(p),
                (None, None) => ncmd_client::Cred::Ask,
            };
            return ncmd_client::cmd_login(&target, cred);
        }
        Cmd::Logout { target } => return ncmd_client::cmd_logout(&target),
        Cmd::Hosts => return ncmd_client::cmd_hosts(),
        Cmd::Default { target: Some(t) } => return ncmd_client::cmd_default(&t),
        Cmd::Default { target: None } => return ncmd_client::cmd_hosts(),
        Cmd::Root { target } => return ncmd_client::root(target.as_deref()),
        Cmd::Send { mut items, overwrite } => {
            let target = items.pop().unwrap_or_default();
            if !target.starts_with('@') {
                bail!("put the PC last, with an @: ncmd send {} @<pc>", items.join(" "));
            }
            return ncmd_client::xfer::send(&items, &target, overwrite);
        }
        Cmd::Get { source, to, overwrite } => return ncmd_client::xfer::get(&source, to.as_deref(), overwrite),
        Cmd::Wake { target, wait } => return ncmd_client::wake::cmd_wake(&target, wait),
        Cmd::Run { .. } => bail!("`ncmd run` is handled before parsing"),
        Cmd::Install { system, no_agent, agent_only, .. } => return setup::install(system, no_agent, agent_only),
        Cmd::Update { what: Some(w), check, yes, select, .. } => {
            use crate::common::updates as u;
            let scope = if w == UpdateWhat::Drivers { u::Scope::Drivers } else { u::Scope::All };
            return u::run(scope, &u::Options { check, yes, select, json }, updates::gather, updates::install);
        }
        Cmd::Update { what: None, check, force, everywhere, .. } => {
            return crate::common::updates::update_self(check, everywhere, || {
                let r = setup::update(check, force)?;
                crate::common::updates::restart_agent_after_update();
                Ok(r)
            });
        }
        Cmd::Uninstall { purge, agent_only } => return setup::uninstall(purge, agent_only),
        Cmd::Remote(r) => match r {
            RemoteCmd::On { password, name } => agent::remote::on(password, name)?,
            RemoteCmd::Off => agent::remote::off()?,
            RemoteCmd::Password { password, clear } => agent::remote::password(password, clear)?,
            RemoteCmd::Key { clear } => agent::remote::key(clear)?,
            RemoteCmd::Name { name } => agent::remote::set_name(&name)?,
            RemoteCmd::Status => {
                let st = agent::remote::status();
                if json {
                    print_json(&st)
                } else {
                    println!(
                        "remote {} — '{}' port {}, login by {}, firewall {}, {}",
                        if st.enabled { "on" } else { "off" },
                        st.name,
                        st.port,
                        if st.auth.is_empty() { "nothing (set a password or key)".into() } else { st.auth.join(" or ") },
                        if st.firewall { "not blocking" } else { "active (see `ncmd remote on` for the rule to add)" },
                        if st.listening { "listening" } else { "not listening (agent running?)" }
                    )
                }
            }
        },
        Cmd::Agent(a) => match a {
            AgentCmd::Run { logon } => agent::serve(logon)?,
            AgentCmd::Status => {
                let (running, text) = agent::status();
                println!("{text}");
                return Ok(if running { 0 } else { 1 });
            }
            AgentCmd::Autostart { state: None } => println!("autostart at login: {}", if agent::autostart() { "on" } else { "off" }),
            AgentCmd::Autostart { state: Some(st) } => {
                let on = st == crate::util::OnOff::On;
                agent::set_autostart(on)?;
                println!(
                    "the agent will {}start at login{}",
                    if on { "" } else { "not " },
                    if on { "" } else { " (still running now; `ncmd agent stop` stops it)" }
                );
                if on && let Some((wm, file, line)) = agent::compositor_autostart_hint() {
                    println!("{wm} doesn't read autostart entries — add this line to {}:\n  {line}", file.display());
                }
            }
            AgentCmd::Stop => agent::stop()?,
            AgentCmd::Restart { delay } => {
                crate::util::sleep_ms(delay * 1000);
                if !agent::restart_from(&agent::agent_exe()) {
                    println!("{}", agent::start()?);
                } else {
                    println!("agent restarted");
                }
            }
            AgentCmd::Service { .. } | AgentCmd::Refresh | AgentCmd::ServiceRun | AgentCmd::UnlockHelper => {
                bail!("Linux doesn't need the ncmd service: `ncmd unlock` works without it (for admin rights use sudo)")
            }
            AgentCmd::Start => match agent::status() {
                (true, st) => println!("{st}"),
                _ => println!("{}", agent::start()?),
            },
        },
        Cmd::Hotkey(hk) => {
            use agent::hotkey;
            let reload = |what: &str| match agent::reload_hotkeys() {
                Some(r) => print!("{r}"),
                None => println!("{what} — the agent isn't running, so hotkeys aren't active yet (`ncmd agent start`)"),
            };
            match hk {
                HotkeyCmd::Add { keys, command } => {
                    let k = hotkey::add(&keys, &command)?;
                    reload(&format!("saved {k}"));
                }
                HotkeyCmd::Remove { keys } => {
                    if !hotkey::remove(&keys)? {
                        bail!("no hotkey {keys} (see `ncmd hotkey list`)");
                    }
                    reload(&format!("removed {keys}"));
                }
                HotkeyCmd::List => {
                    let l = hotkey::list()?;
                    if json {
                        print_json(&l)
                    } else if l.is_empty() {
                        println!("no hotkeys yet — e.g. `ncmd hotkey add ctrl+alt+m vol mute`  ({})", hotkey::config_path())
                    } else {
                        for h in l {
                            println!("{:<18} ncmd {}", h.keys, h.command)
                        }
                    }
                }
                HotkeyCmd::Reload => reload("config is fine"),
            }
        }
        Cmd::Wait { ms } => crate::util::sleep_ms(ms),
        Cmd::Reg(_) => return Err(windows_only("reg", args)),
        Cmd::Refresh { .. } => return Err(windows_only("refresh", args)),
        Cmd::Screensaver { .. } => {
            let e = windows_only("screensaver", args);
            bail!("{e} (on Linux: `ncmd lock` or `ncmd monitor off`)")
        }
    }
    Ok(0)
}

fn win(w: WinCmd, json: bool, args: &[String]) -> Result<i32> {
    let pick = |t: &Target| -> Result<Vec<wm::Win>> {
        let mut v = wm::resolve(&t.target)?;
        if !t.all {
            v.truncate(1);
        }
        Ok(v)
    };
    let each = |t: &Target, f: &dyn Fn(&wm::Win) -> Result<()>| -> Result<i32> {
        for x in pick(t)? {
            f(&x)?;
        }
        Ok(0)
    };
    match w {
        WinCmd::List { .. } => {
            let l = wm::windows()?;
            if json {
                print_json(&l)
            } else {
                for i in l {
                    println!("{:<16} {:>6} {:<22} {:>5},{:<5} {:>5}x{:<5} {}", i.hwnd, i.pid, i.process, i.x, i.y, i.width, i.height, i.title)
                }
            }
            Ok(0)
        }
        WinCmd::Info(t) => {
            print_json(&pick(&t)?);
            Ok(0)
        }
        WinCmd::Exists(t) => Ok(if wm::resolve(&t.target).is_ok() { 0 } else { 1 }),
        WinCmd::Activate(t) => each(&t, &|x| wm::focus(x)),
        WinCmd::Close(t) => each(&t, &|x| wm::close(x)),
        WinCmd::Kill(t) => each(&t, &|x| process::kill_pid(x.pid)),
        WinCmd::Min(t) | WinCmd::Hide(t) => each(&t, &|x| wm::minimize(x)),
        WinCmd::Max(t) => each(&t, &|x| wm::maximize(x)),
        WinCmd::Restore(t) | WinCmd::Show(t) => each(&t, &|x| wm::restore(x)),
        WinCmd::ToggleHide(t) => each(&t, &|x| if x.minimized { wm::restore(x) } else { wm::minimize(x) }),
        WinCmd::Flash { .. } => bail!("flashing a window isn't possible on {}", wm::name(wm::detect())),
        WinCmd::Top { t, state } => each(&t, &|x| wm::set_topmost(x, state.apply(x.topmost))),
        WinCmd::Float { t, state } => each(&t, &|x| wm::set_floating(x, state.apply(x.floating))),
        WinCmd::Pin { t, state } => each(&t, &|x| wm::set_pinned(x, state.apply(x.topmost))),
        WinCmd::Opacity { t, percent } => each(&t, &|x| wm::set_opacity(x, percent)),
        WinCmd::Move { t, x, y } => each(&t, &|w| wm::set_frame_checked(w, Some(x), Some(y), None, None)),
        WinCmd::Resize { t, width, height } | WinCmd::ClientSize { t, width, height } => {
            each(&t, &|w| wm::set_frame_checked(w, None, None, Some(width), Some(height)))
        }
        WinCmd::SetPos { t, x, y, width, height } => each(&t, &|w| wm::set_frame_checked(w, Some(x), Some(y), Some(width), Some(height))),
        WinCmd::Center(t) => each(&t, &|x| wm::center(x)),
        WinCmd::SetTitle { t, title } => each(&t, &|x| wm::set_title(x, &title)),
        WinCmd::ClickButton { .. } => Err(windows_only("win click-button", args)),
        WinCmd::SendMsg { .. } => Err(windows_only("win send-msg", args)),
        WinCmd::PostMsg { .. } => Err(windows_only("win post-msg", args)),
        WinCmd::Wait { t, timeout } => {
            let start = std::time::Instant::now();
            loop {
                if wm::resolve(&t.target).is_ok() {
                    return Ok(0);
                }
                if timeout.is_some_and(|ms| start.elapsed().as_millis() as u64 >= ms) {
                    return Ok(1);
                }
                crate::util::sleep_ms(200);
            }
        }
    }
}
