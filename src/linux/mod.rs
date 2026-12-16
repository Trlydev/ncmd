//! The Linux implementation: what ncmd does on a Linux PC.
pub mod audio;
pub mod media;
pub mod power;
pub mod process;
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
