//! Windows: run a parsed command.

use std::io::Read;

use anyhow::{Context, Result, bail};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::cli::args::*;
use crate::util::{self, print_json};
use crate::{agent, audio, cdrom, display, files, help, hotkey, image, input, install, log, media, misc, power, process, reg, service, shell, update, window, winshell};

// ------------------------------------------------------------------ dispatch

fn targets(t: &Target, hidden: bool) -> Result<Vec<windows::Win32::Foundation::HWND>> {
    let sel = window::parse_sel(&t.target)?;
    let mut v = window::resolve(&sel, hidden)?;
    if !t.all {
        v.truncate(1);
    }
    Ok(v)
}

fn each(t: &Target, f: impl Fn(windows::Win32::Foundation::HWND) -> Result<()>) -> Result<i32> {
    for w in targets(t, false)? {
        f(w)?;
    }
    Ok(0)
}

fn win_msg(t: &Target, msg: &str, wparam: &str, lparam: &str, post: bool) -> Result<i32> {
    let m = window::parse_msg(msg)?;
    let (wp, lp) = (window::parse_num(wparam)? as usize, window::parse_num(lparam)?);
    for w in targets(t, false)? {
        let r = window::send_msg(w, m, wp, lp, post)?;
        if !post {
            println!("{r}");
        }
    }
    Ok(0)
}

fn read_input(src: &str) -> Result<String> {
    let s = if src == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s
    } else {
        std::fs::read_to_string(src).with_context(|| format!("read {src}"))?
    };
    // PowerShell 5.1 writes a byte-order mark before each write it pipes to a program (Notepad puts
    // one in front of files); it would break the first line of a script. U+FEFF is invisible and
    // never meaningful in a command, so drop every one.
    Ok(if s.contains('\u{feff}') { s.replace('\u{feff}', "") } else { s })
}

pub fn run_args(args: &[String], json: bool) -> Result<i32> {
    debug!("nested command: {args:?}");
    let cli = <Cli as clap::Parser>::try_parse_from(std::iter::once("ncmd".to_string()).chain(args.iter().cloned()))?;
    let r = dispatch(cli.cmd, json || cli.json, args);
    match &r {
        Ok(c) => debug!("nested command {args:?} -> exit {c}"),
        Err(e) => error!("nested command {args:?} failed: {e:#}"),
    }
    r
}

/// Commands that only work with an interactive desktop; from SSH they are relayed to the agent.
fn needs_desktop(c: &Cmd) -> bool {
    // only changes a setting and restarts the agent (relaying it would cut its own connection)
    if let Cmd::Clip(ClipCmd::Sync { .. }) = c {
        return false;
    }
    matches!(
        c,
        Cmd::Win(_)
            | Cmd::Workspace { .. }
            | Cmd::Dnd { .. }
            | Cmd::NightLight { .. }
            | Cmd::Logoff { .. }
            | Cmd::Bluetooth { .. }
            | Cmd::DarkMode { .. }
            | Cmd::Wallpaper { .. }
            | Cmd::Exec(_)
            | Cmd::Play { .. }
            | Cmd::Media(_)
            | Cmd::Refresh { .. }
            | Cmd::Reg(RegCmd::Open { .. })
            | Cmd::Monitor(_)
            | Cmd::Brightness(_)
            | Cmd::SetDisplay(_)
            | Cmd::Lock
            | Cmd::Screensaver { .. }
            | Cmd::Key(_)
            | Cmd::Type { .. }
            | Cmd::Mouse(_)
            | Cmd::Clip(_)
            | Cmd::Speak { .. }
            | Cmd::Msgbox(_)
            | Cmd::Confirm { .. }
            | Cmd::Notify { .. }
            | Cmd::Beep { .. }
            | Cmd::Screenshot(_)
            | Cmd::GetPixel { .. }
            | Cmd::Diag
    )
}

pub fn dispatch(cmd: Cmd, json: bool, args: &[String]) -> Result<i32> {
    if needs_desktop(&cmd) && !agent::relayed() && std::env::var_os("NCMD_NO_RELAY").is_none() && !agent::has_desktop() {
        return agent::relay(args);
    }
    match cmd {
        Cmd::Install { system, user, no_agent, agent_only } => {
            // the service first: restarting the agent can cut the connection this runs through
            agent::service::refresh(&std::env::current_exe()?);
            install::install(system || (!user && util::is_elevated()), no_agent, agent_only)?;
        }
        Cmd::Uninstall { agent_only: true, .. } => install::uninstall_agent()?,
        Cmd::Uninstall { agent_only: false, .. } => {
            install::uninstall()?;
            if util::is_elevated() {
                let _ = agent::service::disable().map(|m| println!("{m}"));
            }
        }
        Cmd::Run { .. } => bail!("`ncmd run` is handled before parsing"),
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
        Cmd::Hosts => {
            if json {
                print_json(&ncmd_client::host_list());
                return Ok(0);
            }
            return ncmd_client::cmd_hosts();
        }
        Cmd::Default { target: Some(t) } => return ncmd_client::cmd_default(&t),
        Cmd::Default { target: None } => return ncmd_client::cmd_hosts(),
        Cmd::Update { what: Some(w), check, yes, select, .. } => {
            use crate::common::updates as u;
            let scope = if w == UpdateWhat::Drivers { u::Scope::Drivers } else { u::Scope::All };
            return u::run(scope, &u::Options { check, yes, select, json }, crate::win::updates::gather, crate::win::updates::install);
        }
        Cmd::Update { what: None, check, force, everywhere, .. } => {
            return crate::common::updates::update_self(check, everywhere, || {
                let r = update::run(check, force)?;
                // also when ncmd itself was up to date: an earlier update may have left these behind
                if !check && r == 0 {
                    let new = update::newest_exe()?;
                    let running = agent::running_exe().and_then(|p| std::fs::read(p).ok());
                    agent::service::refresh(&new);
                    update::refresh_agent(&new, running);
                }
                Ok(r)
            });
        }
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
                        if st.firewall { "allowed" } else { "not set up" },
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
            AgentCmd::Autostart { state: None } => {
                println!("autostart at logon: {}", if install::autostart() { "on" } else { "off" })
            }
            AgentCmd::Autostart { state: Some(st) } => {
                let on = st == util::OnOff::On;
                install::set_autostart(on)?;
                println!(
                    "the agent will {}start at logon{}",
                    if on { "" } else { "not " },
                    if on { "" } else { " (still running now; `ncmd agent stop` stops it; hotkeys and SSH need it running)" }
                );
            }
            AgentCmd::Stop => agent::stop()?,
            AgentCmd::Restart { delay } => {
                util::sleep_ms(delay * 1000);
                let exe = update::newest_exe()?;
                if agent::restart_from(&exe) {
                    println!("agent restarted");
                } else {
                    bail!("no agent running — `ncmd agent start`");
                }
            }
            AgentCmd::Service { state: None, .. } => println!("{}", agent::service::status()),
            AgentCmd::Service { state: Some(st), allow_admin } => {
                if st == util::OnOff::On {
                    println!("{}", agent::service::enable(allow_admin)?)
                } else {
                    println!("{}", agent::service::disable()?)
                }
            }
            AgentCmd::Refresh => {
                util::sleep_ms(500); // let the service finish answering before it's stopped
                agent::service::refresh_here()?
            }
            AgentCmd::ServiceRun => agent::service::run()?,
            AgentCmd::UnlockHelper => agent::service::unlock_helper()?,
            AgentCmd::Start => {
                if let (true, st) = agent::status() {
                    println!("{st}");
                    return Ok(0);
                }
                let exe = update::newest_exe()?;
                if agent::has_desktop() {
                    agent::spawn_detached(&exe)?;
                    println!("agent started ({})", exe.display());
                } else {
                    let s = agent::start_in_desktop(&exe)?;
                    println!("agent started in desktop session {s} ({})", exe.display());
                }
            }
        },
        Cmd::Help { topic } => help::help(&topic),
        Cmd::Completions { shell } => crate::cli::print_completions(shell)?,
        Cmd::Settings { name, value } => crate::common::settings::run(name.as_deref(), value.as_deref(), json)?,
        Cmd::Bluetooth { state } => println!("{}", crate::win::desktop::look::bluetooth(state)?),
        Cmd::DarkMode { state } => println!("{}", crate::win::desktop::look::dark_mode(state)?),
        Cmd::Wallpaper { image, fit, monitor } => println!("{}", crate::win::desktop::look::wallpaper(image.as_deref(), fit, monitor)?),
        Cmd::Workspace { name: None, window: None, .. } => {
            let l = crate::win::desktop::vdesk::list()?;
            if json {
                print_json(&l)
            } else {
                for w in l {
                    println!("{} {:<16} {:>2} window{}", if w.active { "*" } else { " " }, w.name, w.windows, if w.windows == 1 { "" } else { "s" });
                }
            }
        }
        Cmd::Workspace { name: Some(n), window: None, .. } => crate::win::desktop::vdesk::switch(&n)?,
        Cmd::Workspace { name: Some(n), window: Some(sel), follow } => {
            let w = window::resolve(&window::parse_sel(&sel)?, false)?[0];
            crate::win::desktop::vdesk::move_window(w, &n, follow)?;
        }
        Cmd::Workspace { name: None, window: Some(_), .. } => bail!("say which desktop: ncmd workspace 2 --move active"),
        Cmd::Dnd { state } => println!("{}", crate::win::desktop::look::dnd(state)?),
        Cmd::NightLight { value } => eprintln!("{}", crate::win::desktop::look::night_light(&value)?),
        Cmd::Drive(d) => {
            use crate::win::system::drive;
            match d {
                DriveCmd::List => {
                    let l = drive::drives()?;
                    if json {
                        print_json(&l)
                    } else if l.is_empty() {
                        println!("no USB / removable drives");
                    } else {
                        for x in l {
                            println!("{:<12} {:<16} {:>7} {:<6} {}", x.device, if x.label.is_empty() { "-" } else { &x.label }, x.size, x.fstype, if x.mountpoint.is_empty() { "(no drive letter)" } else { &x.mountpoint });
                        }
                    }
                }
                DriveCmd::Mount { name } => println!("{}", drive::mount(name.as_deref())?),
                DriveCmd::Unmount { name } => eprintln!("{}", drive::unmount(name.as_deref())?),
                DriveCmd::Eject { name } => eprintln!("{}", drive::eject(name.as_deref())?),
            }
        }
        Cmd::Unlock => {
            let pw = ncmd_client::secret_for(args, "this PC")?.context("no password given")?;
            return crate::agent::service::unlock(pw);
        }
        Cmd::Admin { command } => return crate::agent::service::admin(command),
        Cmd::Vol(v) => match v {
            VolCmd::Get(d) => {
                let s = audio::get(d.mic, d.device.as_deref())?;
                if json {
                    print_json(&s)
                } else {
                    println!("{}% {}({})", s.volume, if s.muted { "muted " } else { "" }, s.device)
                }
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
            VolCmd::Default { name, mic, role } => {
                use windows::Win32::Media::Audio::{eCommunications, eConsole, eMultimedia};
                let r = role.map(|r| match r {
                    Role::Console => eConsole,
                    Role::Multimedia => eMultimedia,
                    Role::Communications => eCommunications,
                });
                let n = audio::set_default(mic, &name, r)?;
                eprintln!("default {} device: {n}", if mic { "recording" } else { "playback" });
            }
            VolCmd::Apps { mic } => {
                let s = audio::sessions(mic)?;
                if json {
                    print_json(&s)
                } else {
                    for x in s {
                        println!(
                            "{:>6}  {:<28} {:>5.1}%{}  [{}]",
                            x.pid,
                            x.process,
                            x.volume,
                            if x.muted { " muted" } else { "" },
                            x.device
                        )
                    }
                }
            }
            VolCmd::App { process, percent, relative, mic } => audio::app(
                mic,
                &process,
                if relative { audio::AppOp::Change(percent) } else { audio::AppOp::Set(percent) },
            )?,
            VolCmd::AppMute { process, state, mic } => audio::app(mic, &process, audio::AppOp::Mute(state))?,
        },

        Cmd::Win(w) => {
            return match w {
                WinCmd::List { hidden } => {
                    let l = window::list(hidden);
                    if json {
                        print_json(&l)
                    } else {
                        for i in l {
                            println!(
                                "{:<12} {:>6} {:<22} {:>5},{:<5} {:>5}x{:<5} {}",
                                i.hwnd, i.pid, i.process, i.x, i.y, i.width, i.height, i.title
                            )
                        }
                    }
                    Ok(0)
                }
                WinCmd::Info(t) => {
                    let names = process::name_map();
                    let v: Vec<_> = targets(&t, true)?.into_iter().map(|w| window::info(w, &names)).collect();
                    print_json(&v);
                    Ok(0)
                }
                WinCmd::Exists(t) => Ok(if targets(&t, false).is_ok() { 0 } else { 1 }),
                WinCmd::Activate(t) => each(&t, |w| {
                    let how = window::force_foreground(w)?;
                    debug!("win: activated via {how}");
                    Ok(())
                }),
                WinCmd::Close(t) => each(&t, window::close),
                WinCmd::Kill(t) => each(&t, |w| process::kill_pid(window::pid(w))),
                WinCmd::Min(t) => each(&t, |w| window::show(w, SW_MINIMIZE)),
                WinCmd::Max(t) => each(&t, |w| window::show(w, SW_MAXIMIZE)),
                WinCmd::Restore(t) => each(&t, |w| window::show(w, SW_RESTORE)),
                WinCmd::Hide(t) => each(&t, |w| window::show(w, SW_HIDE)),
                WinCmd::Show(t) => {
                    for w in targets(&t, true)? {
                        window::show(w, SW_SHOW)?
                    }
                    Ok(0)
                }
                WinCmd::Flash { t, count } => each(&t, |w| window::flash(w, count)),
                WinCmd::Top { t, state } => each(&t, |w| window::set_topmost(w, state).map(|_| ())),
                WinCmd::Float { .. } => bail!("Windows has no tiling: every window already floats (`win float` is for Linux tiling desktops; ncmd @<pc> win float …)"),
                WinCmd::Pin { t, state } => each(&t, |w| crate::win::desktop::vdesk::pin(w, state).map(|_| ())),
                WinCmd::Opacity { t, percent } => each(&t, |w| window::set_opacity(w, percent)),
                WinCmd::Move { t, x, y } => each(&t, |w| window::set_frame(w, Some(x), Some(y), None, None)),
                WinCmd::Resize { t, width, height } => {
                    each(&t, |w| window::set_frame(w, None, None, Some(width), Some(height)))
                }
                WinCmd::SetPos { t, x, y, width, height } => {
                    each(&t, |w| window::set_frame(w, Some(x), Some(y), Some(width), Some(height)))
                }
                WinCmd::Center(t) => each(&t, window::center),
                WinCmd::SetTitle { t, title } => each(&t, |w| window::set_title(w, &title)),
                WinCmd::ClickButton { t, button } => {
                    for w in targets(&t, false)? {
                        let b = window::click_button(w, &button)?;
                        eprintln!("clicked '{b}'");
                    }
                    Ok(0)
                }
                WinCmd::ToggleHide(t) => {
                    for w in targets(&t, true)? {
                        let shown = window::toggle_hide(w)?;
                        eprintln!("{}", if shown { "shown" } else { "hidden" });
                    }
                    Ok(0)
                }
                WinCmd::ClientSize { t, width, height } => each(&t, |w| window::set_client_size(w, width, height)),
                WinCmd::SendMsg { t, msg, wparam, lparam } => win_msg(&t, &msg, &wparam, &lparam, false),
                WinCmd::PostMsg { t, msg, wparam, lparam } => win_msg(&t, &msg, &wparam, &lparam, true),
                WinCmd::Wait { t, timeout } => {
                    let start = std::time::Instant::now();
                    loop {
                        if targets(&t, false).is_ok() {
                            return Ok(0);
                        }
                        if timeout.is_some_and(|ms| start.elapsed().as_millis() as u64 >= ms) {
                            return Ok(1);
                        }
                        util::sleep_ms(200);
                    }
                }
            };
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
                ProcCmd::Close { target } => {
                    let procs = process::resolve(&target)?;
                    if procs.is_empty() {
                        bail!("no process matching '{target}'");
                    }
                    for p in procs {
                        if let Ok(ws) = window::resolve(&window::Sel::Pid(p.pid), false) {
                            for w in ws {
                                window::close(w)?;
                            }
                        }
                    }
                    Ok(0)
                }
                ProcCmd::Priority { target, level } => process::set_priority(&target, level).map(|_| 0),
                ProcCmd::Exists { target } => Ok(if process::resolve(&target)?.is_empty() { 1 } else { 0 }),
                ProcCmd::Suspend { target } => {
                    let n = process::suspend(&target, true)?;
                    eprintln!("suspended {n} process(es)");
                    Ok(0)
                }
                ProcCmd::Resume { target } => {
                    let n = process::suspend(&target, false)?;
                    eprintln!("resumed {n} process(es)");
                    Ok(0)
                }
                ProcCmd::Affinity { target, cpus: None } => {
                    for p in process::resolve(&target)? {
                        let c = process::get_affinity(p.pid)?;
                        println!("{:>6} {:<24} cpus {}", p.pid, p.name, c.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(","));
                    }
                    Ok(0)
                }
                ProcCmd::Affinity { target, cpus: Some(c) } => {
                    process::set_affinity(&target, process::parse_cpus(&c)?)?;
                    Ok(0)
                }
                ProcCmd::WaitClose { target, timeout } => {
                    Ok(if process::wait_close(&target, timeout)? { 0 } else { 1 })
                }
            };
        }

        Cmd::Exec(e) if e.as_user.is_some() => {
            let user = e.as_user.unwrap();
            let pw = match e.password {
                Some(p) => p,
                None => util::read_password(&format!("Password for {user}: "))?,
            };
            let code = process::exec_as(&user, &pw, &e.program, &e.args, e.cwd.as_deref(), e.wait)?;
            return Ok(code.map(|c| c as i32).unwrap_or(0));
        }
        Cmd::Exec(e) => {
            let code = process::exec(&process::ExecOpts {
                program: &e.program,
                args: &e.args,
                cwd: e.cwd.as_deref(),
                show: e.show,
                elevate: e.elevate,
                wait: e.wait,
            })?;
            return Ok(code.map(|c| c as i32).unwrap_or(0));
        }

        Cmd::Monitor(m) => match m {
            MonitorCmd::Off { delay } => display::monitor_power(display::MonPower::Off, delay)?,
            MonitorCmd::Low { delay } => display::monitor_power(display::MonPower::Low, delay)?,
            MonitorCmd::On => display::monitor_power(display::MonPower::On, 0)?,
            MonitorCmd::List => {
                let l = display::monitors();
                if json {
                    print_json(&l)
                } else {
                    for m in l {
                        println!(
                            "{} {}{:<14} {}x{} @ {}Hz  pos {},{}",
                            m.index,
                            if m.primary { "*" } else { " " },
                            m.device,
                            m.width,
                            m.height,
                            m.refresh_hz,
                            m.x,
                            m.y
                        )
                    }
                }
            }
            MonitorCmd::Input { input: None, monitor } => {
                let l = display::get_inputs(monitor)?;
                if json {
                    print_json(&l)
                } else {
                    for m in l {
                        println!(
                            "monitor {} {:<28} input {}{}",
                            m.monitor,
                            m.name,
                            m.current,
                            if m.supported.is_empty() { String::new() } else { format!("   (supports {})", m.supported.join(", ")) }
                        )
                    }
                }
            }
            MonitorCmd::Input { input: Some(i), monitor } => eprintln!("{}", display::set_input(monitor, &i)?),
            MonitorCmd::Modes { monitor } => {
                let l = display::modes(monitor)?;
                if json {
                    print_json(&l)
                } else {
                    for m in l {
                        println!("{}x{} @ {}Hz {}bpp", m.width, m.height, m.refresh_hz, m.bits)
                    }
                }
            }
        },

        Cmd::Brightness(b) => match b {
            BrightnessCmd::Get { monitor } => {
                let l = display::get_brightness(monitor)?;
                if json {
                    print_json(&l)
                } else {
                    for x in l {
                        println!("{:>3}%  {}", x.percent, x.source)
                    }
                }
            }
            BrightnessCmd::Set { percent, monitor } => {
                display::set_brightness(monitor, percent, false)?;
            }
            BrightnessCmd::Change { delta, monitor } => {
                display::set_brightness(monitor, delta, true)?;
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
            display::set_display(&display::SetDisplay {
                monitor: s.monitor,
                width: w,
                height: h,
                hz: s.hz,
                bits: s.bits,
                temporary: s.temp,
            })?;
        }

        Cmd::Lock => power::lock()?,
        Cmd::Sleep { force } => power::sleep(force)?,
        Cmd::Hibernate { force } => power::hibernate(force)?,
        Cmd::Shutdown(a) => power::exit_windows(power::Exit::Shutdown, a.force, a.delay, a.message.as_deref())?,
        Cmd::Reboot(a) => power::exit_windows(power::Exit::Reboot, a.force, a.delay, a.message.as_deref())?,
        Cmd::Logoff { force } => power::exit_windows(power::Exit::Logoff, force, 0, None)?,
        Cmd::AbortShutdown => power::abort_shutdown()?,
        Cmd::Screensaver { timeout: None, off: false, on: false, status: false } => power::screensaver()?,
        Cmd::Screensaver { timeout, off, on, .. } => {
            let active = if off { Some(false) } else if on { Some(true) } else { None };
            let (t, a) = power::screensaver_settings(timeout, active)?;
            if json {
                println!("{{\"active\":{a},\"timeout_s\":{t}}}")
            } else {
                println!("screensaver {}, starts after {} s idle", if a { "on" } else { "off" }, t)
            }
        }
        Cmd::Cdrom { action, drive } => {
            let d = cdrom::door(drive.as_deref(), matches!(action, OpenClose::Open))?;
            eprintln!("{d}: {}", if matches!(action, OpenClose::Open) { "opened" } else { "closed" });
        }
        Cmd::File(FileCmd::Time { path, modified, created, accessed, all, from }) => {
            let p = std::path::absolute(&path)?;
            if let Some(src) = from {
                files::copy(&std::path::absolute(&src)?, &p)?;
            } else if all.is_some() || modified.is_some() || created.is_some() || accessed.is_some() {
                let t = |o: &Option<String>| o.as_deref().or(all.as_deref()).map(files::parse_time).transpose();
                files::set(&p, t(&created)?, t(&modified)?, t(&accessed)?)?;
            }
            let t = files::get(&p)?;
            if json {
                print_json(&t)
            } else {
                println!("modified {}\ncreated  {}\naccessed {}", t.modified, t.created, t.accessed)
            }
        }
        Cmd::Image(ImageCmd::Convert { files, to, width, height, quality }) => {
            let o = image::Convert { width, height, quality };
            let pairs: Vec<(std::path::PathBuf, std::path::PathBuf)> = match (&to, files.as_slice()) {
                (Some(ext), many) => many
                    .iter()
                    .map(|f| {
                        let s = std::path::absolute(f).unwrap_or_else(|_| f.into());
                        let d = s.with_extension(ext.trim_start_matches('.'));
                        (s, d)
                    })
                    .collect(),
                (None, [a, b]) => vec![(std::path::absolute(a)?, std::path::absolute(b)?)],
                (None, _) => bail!("give an input and an output file, or several inputs and --to <type>"),
            };
            for (src, dst) in pairs {
                let (w, h) = image::convert(&src, &dst, &o)?;
                println!("{} ({w}x{h})", dst.display());
            }
        }
        Cmd::Shell { set_default: Some(s), .. } => println!("default shell: {}", winshell::set_default(&s)?),
        Cmd::Shell { command, using, .. } => {
            if command.is_empty() {
                println!("default shell: {}  (ncmd shell \"<command>\", or `-` to read a script from stdin)", winshell::default_label());
                return Ok(0);
            }
            let script = if command.len() == 1 && command[0] == "-" { read_input("-")? } else { command.join(" ") };
            return winshell::run(&script, using.as_deref());
        }
        Cmd::KeepAwake { seconds, display } => power::keep_awake(seconds, display),

        Cmd::Key(k) => {
            let mode = if k.down {
                input::KeyMode::Down
            } else if k.up {
                input::KeyMode::Up
            } else {
                input::KeyMode::Press
            };
            for r in 0..k.repeat.max(1) {
                for (i, c) in k.combos.iter().enumerate() {
                    if r > 0 || i > 0 {
                        util::sleep_ms(k.delay);
                    }
                    input::key_combo(c, mode, k.hold)?;
                }
            }
        }
        Cmd::Type { text, delay } => input::type_text(&text, delay)?,
        Cmd::Mouse(m) => match m {
            MouseCmd::Pos => {
                let (x, y) = input::pos()?;
                if json {
                    println!("{{\"x\":{x},\"y\":{y}}}")
                } else {
                    println!("{x} {y}")
                }
            }
            MouseCmd::Move { x, y } => input::move_to(x, y)?,
            MouseCmd::MoveBy { dx, dy } => input::move_by(dx, dy)?,
            MouseCmd::Click { button, double, at, restore } => {
                let orig = input::pos()?;
                if let Some(p) = &at {
                    input::move_to(p[0], p[1])?;
                    util::sleep_ms(15);
                }
                input::button(button, input::KeyMode::Press, if double { 2 } else { 1 })?;
                if restore {
                    util::sleep_ms(15);
                    input::move_to(orig.0, orig.1)?;
                }
            }
            MouseCmd::Down { button } => input::button(button, input::KeyMode::Down, 1)?,
            MouseCmd::Up { button } => input::button(button, input::KeyMode::Up, 1)?,
            MouseCmd::Scroll { notches } => input::scroll(notches, false)?,
            MouseCmd::Hscroll { notches } => input::scroll(notches, true)?,
            MouseCmd::Drag { x1, y1, x2, y2, button, duration } => input::drag((x1, y1), (x2, y2), button, duration)?,
        },

        Cmd::Clip(c) => match c {
            ClipCmd::Get { from: None } => print!("{}", misc::clip_get()?),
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
            ClipCmd::Set { text } => misc::clip_set(&if text == "-" { read_input("-")? } else { text })?,
            ClipCmd::FromFile { path } => misc::clip_set(&read_input(&path)?)?,
            ClipCmd::ToFile { path } => std::fs::write(&path, misc::clip_get()?)?,
            ClipCmd::Clear => misc::clip_clear()?,
        },

        Cmd::Play { file, volume, for_ms, repeat, background } => {
            if background {
                // a detached copy of ourselves keeps playing after we return
                use std::os::windows::process::CommandExt;
                let mut a = vec!["play".to_string(), file];
                if let Some(v) = volume {
                    a.extend(["--volume".into(), v.to_string()]);
                }
                if let Some(ms) = for_ms {
                    a.extend(["--for".into(), ms.to_string()]);
                }
                if repeat {
                    a.push("--loop".into());
                }
                util::stdio_not_inheritable();
                std::process::Command::new(std::env::current_exe()?)
                    .args(&a)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .creation_flags(0x0800_0000 | 0x0000_0008)
                    .spawn()?;
            } else {
                shell::play(&shell::Play { file: &file, volume, for_ms, repeat })?;
            }
        }
        Cmd::Reg(r) => match r {
            RegCmd::Get { key, value: Some(v) } => {
                let x = reg::get(&key, &v)?;
                if json { print_json(&x) } else { println!("{}", x.text()) }
            }
            RegCmd::Get { key, value: None } | RegCmd::List { key } => {
                let l = reg::list(&key)?;
                if json {
                    print_json(&l)
                } else {
                    for k in &l.subkeys {
                        println!("{k}\\");
                    }
                    for v in &l.values {
                        println!("{:<28} {:<7} {}", v.name, v.kind, v.text().replace('\n', " | "));
                    }
                }
            }
            RegCmd::Set { key, value, data, kind } => reg::set(&key, &value, &data, kind)?,
            RegCmd::Del { key, value: Some(v), .. } => reg::delete_value(&key, &v)?,
            RegCmd::Del { key, value: None, tree: true } => reg::delete_key(&key)?,
            RegCmd::Del { key, value: None, tree: false } => {
                bail!("give a value name to delete, or --tree to delete the key '{key}' with everything under it")
            }
            RegCmd::Exists { key, value } => return Ok(if reg::exists(&key, value.as_deref()) { 0 } else { 1 }),
            RegCmd::Open { key } => reg::open_in_regedit(&key)?,
        },
        Cmd::Ini(i) => match i {
            IniCmd::Get { file, section, key } => match reg::ini_get(&file, &section, &key)? {
                Some(v) => println!("{v}"),
                None => return Ok(1),
            },
            IniCmd::Set { file, section, key, value } => reg::ini_write(&file, &section, Some(&key), Some(&value))?,
            IniCmd::Del { file, section, key } => reg::ini_write(&file, &section, key.as_deref(), None)?,
        },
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
            ServiceCmd::Start { name, timeout } => eprintln!("{}", service::control(&name, service::Action::Start, timeout)?),
            ServiceCmd::Stop { name, timeout } => eprintln!("{}", service::control(&name, service::Action::Stop, timeout)?),
            ServiceCmd::Restart { name, timeout } => eprintln!("{}", service::control(&name, service::Action::Restart, timeout)?),
            ServiceCmd::Pause { name, timeout } => eprintln!("{}", service::control(&name, service::Action::Pause, timeout)?),
            ServiceCmd::Continue { name, timeout } => eprintln!("{}", service::control(&name, service::Action::Continue, timeout)?),
            ServiceCmd::Startup { name, kind } => eprintln!("{}", service::set_startup(&name, kind)?),
        },
        Cmd::Shortcut(a) => {
            // with --ncmd there is no target: `shortcut --ncmd "vol mute" desktop` -> location = desktop
            let location = match (&a.ncmd, &a.target) {
                (Some(_), Some(t)) => t.clone(),
                _ => a.location.clone(),
            };
            let (target, args) = match &a.ncmd {
                Some(c) => {
                    let (t, x) = shell::ncmd_command_target(c)?;
                    (t, Some(x))
                }
                None => (a.target.clone().unwrap_or_default(), a.args.clone()),
            };
            let name = a.name.clone().or_else(|| a.ncmd.as_ref().map(|c| format!("ncmd {c}")));
            let p = shell::shortcut(&shell::Shortcut {
                target: &target,
                args: args.as_deref(),
                where_: &location,
                name: name.as_deref(),
                icon: a.icon.as_deref(),
                workdir: a.workdir.as_deref(),
                hotkey: a.hotkey.as_deref(),
                show: a.show,
                description: a.description.as_deref(),
            })?;
            println!("{}", p.display());
        }
        Cmd::Recycle { paths } => {
            let n = shell::recycle(&paths)?;
            eprintln!("moved {n} item(s) to the recycle bin");
        }
        Cmd::Refresh { what } => shell::refresh(what),
        Cmd::Hotkey(hk) => {
            let reload = |what: &str| match agent::reload_hotkeys() {
                Some(r) => print!("{r}"),
                None => println!(
                    "{what} — the agent isn't running, so hotkeys aren't active yet (`ncmd agent start`{})",
                    if install::autostart() { "; it also starts at logon" } else { "; autostart at logon is off" }
                ),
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
        Cmd::Media(m) => {
            use media::Action as A;
            let act = |a: MediaApp, x: A| -> Result<()> {
                let app = media::control(a.app.as_deref(), x)?;
                debug!("media: {app} ok");
                Ok(())
            };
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
                        let time = if i.duration_s > 0.0 { format!("  {}/{}", media::fmt_time(i.position_s), media::fmt_time(i.duration_s)) } else { String::new() };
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
        Cmd::Speak { text, rate, volume, xml } => misc::speak(&text, rate, volume, xml)?,
        Cmd::Msgbox(m) => {
            let (name, code) = misc::msgbox(&m.text, &m.title, m.icon, m.buttons, m.topmost);
            println!("{name}");
            return Ok(code);
        }
        Cmd::Confirm { text, title, cmd } => {
            let (name, _) = misc::msgbox(&text, &title, misc::Icon::Question, misc::Buttons::YesNo, true);
            if name != "yes" {
                return Ok(7);
            }
            return run_args(&cmd, json);
        }
        Cmd::Notify { title, text, icon, timeout } => misc::notify(&title, &text, icon, timeout)?,
        Cmd::Beep { freq, ms, sys } => match sys {
            Some(s) => misc::sys_sound(s)?,
            None => misc::beep(freq, ms)?,
        },
        Cmd::Screenshot(s) => {
            if s.file.is_none() && !s.clipboard {
                bail!("give an output file and/or --clipboard");
            }
            util::sleep_ms(s.delay);
            let (x, y, w, h) = if let Some(r) = &s.region {
                (r[0], r[1], r[2], r[3])
            } else if let Some(sel) = &s.window {
                let w = window::resolve(&window::parse_sel(sel)?, false)?[0];
                let r = window::frame_rect(w);
                (r.left, r.top, r.right - r.left, r.bottom - r.top)
            } else if let Some(i) = s.monitor {
                let m = display::monitors().into_iter().nth(i).with_context(|| format!("no monitor {i}"))?;
                (m.x, m.y, m.width, m.height)
            } else {
                misc::virtual_screen()
            };
            let shot = misc::capture(x, y, w, h)?;
            if let Some(f) = &s.file {
                let fp = std::path::absolute(f)?;
                if fp.extension().is_some_and(|e| !e.eq_ignore_ascii_case("png")) {
                    // other formats: write a PNG, then let WIC convert it
                    let tmp = fp.with_extension("ncmd-shot.png");
                    misc::save_png(&shot, &tmp.display().to_string())?;
                    let r = image::convert(&tmp, &fp, &image::Convert { width: None, height: None, quality: None });
                    let _ = std::fs::remove_file(&tmp);
                    r?;
                } else {
                    misc::save_png(&shot, f)?;
                }
            }
            if s.clipboard {
                misc::shot_to_clipboard(&shot)?;
            }
        }
        Cmd::GetPixel { x, y } => {
            let (px, py) = match (x, y) {
                (Some(x), Some(y)) => (x, y),
                _ => input::pos()?,
            };
            let (r, g, b) = misc::get_pixel(px, py)?;
            if json {
                println!("{{\"x\":{px},\"y\":{py},\"r\":{r},\"g\":{g},\"b\":{b},\"hex\":\"#{r:02X}{g:02X}{b:02X}\"}}")
            } else {
                println!("#{r:02X}{g:02X}{b:02X}  rgb({r}, {g}, {b})")
            }
        }
        Cmd::EmptyBin { drive } => misc::empty_recycle_bin(drive.as_deref())?,
        Cmd::Wait { ms } => util::sleep_ms(ms),
        Cmd::Script { file } => {
            let text = read_input(&file)?;
            for (n, line) in text.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                    continue;
                }
                let args = util::split_line(line);
                let args: Vec<String> = match args.first().map(|s| s.to_lowercase()) {
                    Some(f) if f == "ncmd" || f == "ncmd.exe" => args[1..].to_vec(),
                    _ => args,
                };
                run_args(&args, json).with_context(|| format!("{file}:{}: {line}", n + 1))?;
            }
        }
        Cmd::Log(l) => match l {
            LogCmd::Show { lines } => match log::tail(lines) {
                Ok(s) => println!("{s}"),
                Err(_) => println!("(no log yet at {})", log::path().display()),
            },
            LogCmd::Path => println!("{}", log::path().display()),
            LogCmd::Open => {
                let p = log::path().display().to_string();
                process::exec(&process::ExecOpts {
                    program: &p,
                    args: &[],
                    cwd: None,
                    show: process::Show::Normal,
                    elevate: false,
                    wait: false,
                })?;
            }
            LogCmd::Clear => log::clear()?,
        },
        Cmd::Diag => {
            println!("ncmd {}", env!("CARGO_PKG_VERSION"));
            println!("os: {}", log::os_version());
            println!("dpi awareness: {}", util::dpi_awareness());
            println!("log: {}", log::path().display());
            println!("\nmonitors:");
            for m in display::monitors() {
                println!(
                    "  {} {}{} {}x{} @{}Hz pos {},{}",
                    m.index, if m.primary { "*" } else { " " }, m.device, m.width, m.height, m.refresh_hz, m.x, m.y
                );
            }
            println!("\nbrightness:");
            match display::get_brightness(None) {
                Ok(l) => l.iter().for_each(|b| println!("  {:>3}% {}", b.percent, b.source)),
                Err(e) => println!("  {e:#}"),
            }
            println!("\naudio:");
            match audio::devices() {
                Ok(l) => l.iter().for_each(|d| println!("  {} {:9} {}", if d.default { "*" } else { " " }, d.kind, d.name)),
                Err(e) => println!("  {e:#}"),
            }
            println!("\nmodern standby (S0ix): {}", power::modern_standby());
        }
        Cmd::Repeat { count, interval, cmd } => {
            let mut i = 0u64;
            while count == 0 || i < count {
                if i > 0 {
                    util::sleep_ms(interval);
                }
                run_args(&cmd, json)?;
                i += 1;
            }
        }
    }
    Ok(0)
}

