//! The Linux implementation: what ncmd does on a Linux PC.
pub mod audio;
pub mod desktop;
pub mod files;
pub mod media;
pub mod power;
pub mod process;
pub mod service;
pub mod setup;
pub mod sys;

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

pub fn dispatch(cmd: Cmd, json: bool, args: &[String]) -> Result<i32> {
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
        Cmd::Clip(c) => match c {
            ClipCmd::Get => print!("{}", desktop::clip_get()?),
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
            if sh.window.is_some() || sh.monitor.is_some() {
                bail!("--window / --monitor screenshots aren't ported to Linux yet; use --region");
            }
            crate::util::sleep_ms(sh.delay);
            let png = desktop::capture_png(sh.region.as_ref().map(|r| (r[0], r[1], r[2], r[3])))?;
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
            let (Some(px), Some(py)) = (x, y) else { bail!("give x and y (reading the mouse position isn't ported to Linux yet)") };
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
        Cmd::Lock => power::lock()?,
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
        Cmd::Run { .. } => bail!("`ncmd run` is handled before parsing"),
        Cmd::Install { system, .. } => return setup::install(system),
        Cmd::Update { check, force } => return setup::update(check, force),
        Cmd::Uninstall { purge, .. } => return setup::uninstall(purge),
        Cmd::Wait { ms } => crate::util::sleep_ms(ms),
        Cmd::Reg(_) => return Err(windows_only("reg", args)),
        Cmd::Refresh { .. } => return Err(windows_only("refresh", args)),
        _ => bail!(
            "`{}` isn't ported to Linux yet (0.7 is in progress) — on a Windows PC: ncmd @<pc> {}",
            args.first().map_or("", |s| s.as_str()),
            args.join(" ")
        ),
    }
    Ok(0)
}
