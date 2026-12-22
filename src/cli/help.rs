//! `ncmd help` — task-oriented overview, per-command help with examples, keyword search, and a
//! NirCmd → ncmd lookup (also used to explain NirCmd command names typed by mistake).

use std::io::IsTerminal;

use clap::CommandFactory;

struct Ex {
    topic: &'static str,
    /// Example invocation, without the leading "ncmd ".
    cmd: &'static str,
    desc: &'static str,
    /// NirCmd commands this replaces (lowercase; "win activate" style for win sub-commands).
    nircmd: &'static [&'static str],
    /// Shown when looked up by NirCmd name: what's different.
    note: &'static str,
    /// Example written for one OS (e.g. `exec notepad.exe`): shown only there.
    flavor: Flavor,
}

#[derive(Clone, Copy, PartialEq)]
enum Flavor {
    Any,
    Win,
    Linux,
}

const fn ex(topic: &'static str, cmd: &'static str, desc: &'static str) -> Ex {
    Ex { topic, cmd, desc, nircmd: &[], note: "", flavor: Flavor::Any }
}
const fn nx(topic: &'static str, cmd: &'static str, desc: &'static str, nircmd: &'static [&'static str], note: &'static str) -> Ex {
    Ex { topic, cmd, desc, nircmd, note, flavor: Flavor::Any }
}
impl Ex {
    /// A Windows-flavored example (its Linux counterpart is a separate entry).
    const fn win(self) -> Ex {
        Ex { flavor: Flavor::Win, ..self }
    }
    const fn linux(self) -> Ex {
        Ex { flavor: Flavor::Linux, ..self }
    }
}

/// Commands that exist only on Windows. On Linux they explain how to run them on a Windows PC
/// (`ncmd @<pc> …`), and help lists them at the bottom in that form.
const WINDOWS_ONLY: &[&str] = &["admin", "agent service", "reg", "refresh", "screensaver", "exec --as", "win click-button", "win send-msg", "win post-msg", "win flash", "shell --set-default"];

/// Commands that exist only on Linux (listed on Windows in `ncmd @<pc> …` form).
const LINUX_ONLY: &[&str] = &["win float"];

fn linux_only(cmd: &str) -> bool {
    LINUX_ONLY.iter().any(|w| cmd == *w || cmd.starts_with(&format!("{w} ")))
}

fn windows_only(cmd: &str) -> bool {
    WINDOWS_ONLY.iter().any(|w| cmd == *w || cmd.starts_with(&format!("{w} "))) || (cmd.starts_with("shortcut ") && cmd.contains("--hotkey"))
}

/// Does this example work on the OS we run on?
fn here(e: &Ex) -> bool {
    if cfg!(windows) { e.flavor != Flavor::Linux && !linux_only(e.cmd) } else { e.flavor != Flavor::Win && !windows_only(e.cmd) }
}

const AUDIO: &str = "Audio";
const WIN: &str = "Windows";
const PROC: &str = "Programs & processes";
const DISP: &str = "Display & power";
const INPUT: &str = "Keyboard & mouse";
const CLIP: &str = "Clipboard";
const UI: &str = "Messages, sound & screen";
const SCRIPT: &str = "Scripting";
const DIAG: &str = "Troubleshooting";
const SETUP: &str = "Setup";
const SYS: &str = "Registry, services & files";
const HOTKEYS: &str = "Hotkeys & media";
const REMOTE: &str = "Remote control (other PCs, no SSH)";

/// Topics in overview order, with how many examples the overview shows for each.
const TOPICS: &[(&str, usize)] =
    &[(AUDIO, 6), (HOTKEYS, 4), (WIN, 7), (PROC, 5), (DISP, 7), (SYS, 6), (INPUT, 5), (CLIP, 3), (UI, 5), (SCRIPT, 3), (REMOTE, 7), (SETUP, 4), (DIAG, 3)];

#[rustfmt::skip]
static EXAMPLES: &[Ex] = &[
    nx(AUDIO, "vol set 50", "set the volume to 50%", &["setsysvolume", "setsysvolume2", "setvolume"], "ncmd uses percent (0-100), not NirCmd's 0-65535: 32768 = 50%."),
    nx(AUDIO, "vol change -5", "turn the volume down 5%", &["changesysvolume", "changesysvolume2", "changevolume"], "ncmd uses percent: NirCmd's 2000 is about 3%."),
    nx(AUDIO, "vol mute", "toggle mute (add on / off to force)", &["mutesysvolume", "mutevolume"], "NirCmd 1 = on, 0 = off, 2 = toggle. Add --mic for the microphone."),
    nx(AUDIO, "vol default headphones", "switch the default output device", &["setdefaultsounddevice"], "Any part of the device name works. Add --mic for recording devices."),
    nx(AUDIO, "vol app spotify 40", "set one app's volume", &["setappvolume", "changeappvolume"], "Percent; add --relative to change by an amount. Works on every device, not just the default."),
    nx(AUDIO, "vol app-mute discord", "mute / unmute one app", &["muteappvolume"], ""),
    nx(AUDIO, "play alarm.mp3", "play a sound file (--volume 50, --for 5000, --background)", &["mediaplay"], "NirCmd's duration argument is --for <ms> here."),
    ex(AUDIO, "vol get", "show the volume and mute state"),
    ex(AUDIO, "vol devices", "list playback and recording devices"),
    ex(AUDIO, "vol apps", "list apps that are playing audio"),
    ex(AUDIO, "vol mute on --mic", "mute the microphone"),

    ex(HOTKEYS, "hotkey add ctrl+alt+m vol mute", "a global hotkey that runs any ncmd command"),
    ex(HOTKEYS, "media next", "next track in whatever is playing (pause, toggle, prev, stop)"),
    ex(HOTKEYS, "media info", "what's playing: app, title, artist, position"),
    ex(HOTKEYS, "media pause --app spotify", "control one app, not whichever Windows picks"),
    ex(HOTKEYS, "hotkey list", "show your hotkeys"),
    ex(HOTKEYS, "hotkey remove ctrl+alt+m", "delete a hotkey"),
    nx(WIN, "win activate chrome", "bring a window to the front", &["win activate"], "Windows are picked by title text, class:, process:, pid:, hwnd:, active or cursor."),
    nx(WIN, "win close notepad", "close a window", &["win close"], ""),
    nx(WIN, "win min process:chrome --all", "minimize every Chrome window", &["win min"], ""),
    nx(WIN, "win max active", "maximize the current window", &["win max"], ""),
    nx(WIN, "win top active on", "keep a window always on top", &["win settopmost"], "on / off / toggle instead of 1 / 0."),
    nx(WIN, "win set-pos active 0 0 1280 720", "move and resize a window", &["win setsize", "win move"], "Positions the visible frame, so there is no 7-pixel gap on Windows 10/11."),
    nx(WIN, "win center active", "center a window on its screen", &["win center"], ""),
    nx(WIN, "win opacity active 80", "make a window 80% opaque", &["win trans", "win settrans"], "Percent instead of 0-255."),
    nx(WIN, "win set-title active \"New title\"", "rename a window", &["win settext"], ""),
    nx(WIN, "win hide title:Calculator", "hide a window (win show brings it back)", &["win hide", "win show"], ""),
    nx(WIN, "win restore notepad", "restore a minimized/maximized window", &["win normal"], ""),
    nx(WIN, "win flash chrome", "flash a window's taskbar button", &["win flash"], ""),
    ex(WIN, "win list", "list open windows"),
    nx(WIN, "win click-button \"Save changes\" \"Don't save\"", "press a button in a dialog by its text", &["dlg", "dlgany"], "Works on classic dialogs (message boxes, most Win32 apps)."),
    nx(WIN, "win toggle-hide notepad", "hide a window, or show it if hidden", &["win togglehide"], ""),
    nx(WIN, "win client-size active 1280 720", "make the inside of a window exactly this size", &["win setclientsize"], ""),
    nx(WIN, "win send-msg active close", "send a window message (or post-msg)", &["win sendmsg", "win postmsg"], "Message names like close, or numbers like 0x10."),
    ex(WIN, "win wait notepad --timeout 5000", "wait for a window to appear"),
    ex(WIN, "win info active", "details about a window (position, process, class)"),

    nx(PROC, "exec notepad.exe", "run a program, open a file or a URL", &["exec", "shexec", "exec2", "execmd"], "").win(),
    ex(PROC, "exec firefox", "run a program, open a file or a URL").linux(),
    nx(PROC, "exec --elevate regedit", "run as administrator", &["elevate", "elevatecmd"], "").win(),
    ex(PROC, "exec --elevate gparted", "run as root (asks through polkit)").linux(),
    nx(PROC, "exec --show hidden backup.bat", "run without a window", &["exec hide"], "").win(),
    nx(PROC, "proc kill chrome", "force-quit a program (--tree for its children too)", &["killprocess"], "Name with or without .exe, or a process id."),
    nx(PROC, "proc close notepad", "ask a program to close", &["closeprocess"], ""),
    nx(PROC, "proc priority obs high", "change a program's priority", &["setprocesspriority"], ""),
    nx(PROC, "proc suspend game", "freeze a program (proc resume unfreezes it)", &["suspendprocess", "resumeprocess"], ""),
    nx(PROC, "proc affinity game 0-3", "limit a program to some CPUs", &["setprocessaffinity"], "CPU list like 0,2-3 instead of a bit mask."),
    nx(PROC, "exec --as admin2 notepad.exe", "run a program as another user (asks for the password)", &["runas"], ""),
    ex(PROC, "exec --wait setup.exe", "run and wait; exit code is the program's").win(),
    ex(PROC, "exec --wait ./install.sh", "run and wait; exit code is the program's").linux(),
    ex(PROC, "proc list", "list running processes"),
    ex(PROC, "proc wait-close setup --timeout 60000", "wait until a program exits"),

    nx(DISP, "monitor off", "turn the screens off", &["monitor"], "monitor off / on / low."),
    nx(DISP, "brightness set 50", "set screen brightness (laptops and external monitors)", &["setbrightness"], "External monitors work too (DDC/CI)."),
    nx(DISP, "lock", "lock the PC", &["lockws"], ""),
    ex(DISP, "unlock", "unlock the screen (asks for your password every time)"),
    ex(DISP, "night-light 4000", "warmer screen colours (off turns it off)"),
    ex(DISP, "dark-mode toggle", "switch dark / light mode (on, off; nothing = show)"),
    ex(DISP, "wallpaper beach.jpg", "set the wallpaper (--fit fill|fit|center|tile, -m 1 for one monitor)"),
    ex(SYS, "bluetooth off", "turn Bluetooth off (on, toggle; nothing = show)"),
    ex(WIN, "workspace 3", "switch workspace (no number: list them)"),
    ex(WIN, "workspace 2 --move active", "send a window to another workspace (--follow goes along)"),
    ex(WIN, "win float active", "float / tile a window (on, off, toggle)"),
    ex(WIN, "win pin active on", "show a window on every workspace"),
    ex(UI, "dnd on", "do-not-disturb: hold notifications (off, toggle; nothing = show)"),
    ex(SYS, "drive eject", "unmount and power off the USB drive (list, mount, unmount)"),
    nx(DISP, "sleep", "put the PC to sleep", &["standby"], ""),
    nx(DISP, "shutdown", "shut down (reboot / logoff work the same way)", &["exitwin"], "exitwin poweroff = shutdown, exitwin reboot = reboot, exitwin logoff = logoff; add --force."),
    nx(DISP, "set-display 1920x1080 --hz 144", "change resolution / refresh rate", &["setdisplay"], ""),
    nx(DISP, "brightness change -10", "dim the screen by 10%", &["changebrightness"], ""),
    nx(DISP, "hibernate", "hibernate", &["hibernate"], ""),
    nx(DISP, "reboot", "restart the PC", &[], ""),
    nx(DISP, "shutdown --delay 60 --message \"Saving...\"", "shut down after a countdown", &["initshutdown"], ""),
    nx(DISP, "abort-shutdown", "cancel a pending shutdown", &["abortshutdown"], ""),
    nx(DISP, "screensaver", "start the screensaver", &["screensaver"], ""),
    nx(DISP, "screensaver --timeout 600", "start the screensaver after 10 minutes (--off / --on)", &["screensavertimeout"], ""),
    nx(DISP, "cdrom open", "open the CD/DVD tray (close closes it)", &["cdrom"], ""),
    ex(DISP, "keep-awake 3600 --display", "keep the PC and screen awake for an hour"),
    ex(DISP, "monitor list", "list monitors"),
    ex(DISP, "monitor input hdmi1", "switch the monitor's input (DDC/CI): hdmi1, dp1, usbc …"),
    ex(DISP, "monitor input", "show the current input and the ones the monitor supports"),

    nx(SYS, "reg set HKCU\\Software\\MyApp Count 5 --type dword", "write a registry value", &["regsetval"], "Types: sz (default), expand, dword, qword, multi, binary."),
    nx(SYS, "reg get HKCU\\Software\\MyApp Count", "read a registry value (no value name = list the key)", &[], ""),
    nx(SYS, "service restart spooler", "restart a service (start, stop, pause …)", &["service"], "Name or display name; waits until the service is up. Needs an elevated terminal.").win(),
    ex(SYS, "service restart cups", "restart a systemd service (start, stop, status …)").linux(),
    nx(SYS, "shortcut notepad.exe desktop", "create a shortcut (desktop, startmenu, startup, a folder)", &["urlshortcut"], "A URL target makes a .url web shortcut."),
    nx(SYS, "recycle old.txt", "move files to the recycle bin", &["moverecyclebin"], ""),
    nx(SYS, "ini set app.ini General Theme dark", "write an INI file value", &["inisetval"], ""),
    nx(SYS, "reg del HKCU\\Software\\MyApp Count", "delete a value (--tree deletes a whole key)", &["regdelkey"], "regdelkey = ncmd reg del <key> --tree."),
    nx(SYS, "reg open HKLM\\SOFTWARE\\Microsoft", "open regedit at a key", &["regedit"], ""),
    nx(SYS, "ini get app.ini General Theme", "read an INI value (exit 1 if missing)", &[], ""),
    nx(SYS, "ini del app.ini General Theme", "delete an INI key (no key = the whole section)", &["inidelsec"], ""),
    nx(SYS, "service startup wsearch disabled", "change how a service starts", &[], "").win(),
    ex(SYS, "service startup bluetooth disabled", "change whether a service starts at boot").linux(),
    nx(SYS, "service list --running", "list services", &[], ""),
    nx(SYS, "shortcut --ncmd \"vol mute\" desktop --hotkey ctrl+alt+m", "a desktop shortcut / hotkey that runs an ncmd command", &["cmdshortcutkey"], ""),
    nx(SYS, "file time report.docx --modified \"2026-12-16 15:30\"", "change a file's dates (no option = show them)", &["setfiletime", "setfilefoldertime"], "Times are local: now, 2026-12-16, \"2026-12-16 15:30\"; works on folders too."),
    nx(SYS, "file time copy.txt --from original.txt", "copy all dates from another file", &["clonefiletime"], ""),
    nx(SYS, "image convert photo.png photo.jpg --width 800", "convert / resize an image (png jpg bmp tif gif)", &["convertimage"], ""),
    nx(SYS, "image convert *.png --to jpg", "convert many images at once", &["convertimages"], ""),
    nx(SYS, "refresh", "reload environment variables, policy, icons", &["shellrefresh"], ""),
    nx(INPUT, "key ctrl+shift+esc", "press a key combination", &["sendkeypress"], "Combos like ctrl+alt+del, win+d, f5, volup, playpause."),
    nx(INPUT, "type \"Grüße, 世界\"", "type any text into the focused window", &[], ""),
    nx(INPUT, "mouse move 100 200", "move the mouse", &["setcursor", "setcursorwin"], "Physical pixels, correct on high-DPI screens."),
    nx(INPUT, "mouse click right", "click (--double, --at X Y)", &["sendmouse"], "Wheel: ncmd mouse scroll 1 (notches, not 120ths)."),
    nx(INPUT, "mouse scroll -3", "scroll down three notches", &[], ""),
    nx(INPUT, "key volup --repeat 5", "press a key several times", &["sendkey"], "Hold with --down / --up."),
    nx(INPUT, "mouse move-by 10 0", "move the mouse relative to where it is", &["movecursor"], ""),
    ex(INPUT, "mouse pos", "print the mouse position"),
    ex(INPUT, "mouse drag 100 100 400 300", "drag with the mouse"),

    nx(CLIP, "clip set \"some text\"", "copy text to the clipboard (- reads stdin)", &["clipboard"], "clipboard set / readfile / writefile / clear = clip set / from-file / to-file / clear."),
    ex(CLIP, "clip get", "print the clipboard text"),
    ex(CLIP, "clip from-file notes.txt", "copy a file's text to the clipboard"),
    ex(CLIP, "clip to-file out.txt", "save the clipboard text to a file"),
    ex(CLIP, "clip clear", "empty the clipboard"),
    ex(CLIP, "clip send @gamingpc", "put this PC's clipboard text on another PC"),
    ex(CLIP, "clip get @gamingpc", "copy another PC's clipboard into this one"),
    ex(CLIP, "clip sync @gamingpc on", "keep the clipboard in sync with another PC, both ways"),

    nx(UI, "msgbox \"Done!\"", "show a message (exit code = button clicked)", &["infobox", "infoboxtop"], "Add --buttons yesno, --icon warning, --topmost."),
    nx(UI, "confirm \"Shut down?\" -- shutdown", "ask first, run the command after -- on Yes", &["qbox", "qboxcom", "qboxtop", "qboxcomtop"], ""),
    nx(UI, "notify \"Backup\" \"Finished\"", "show a notification", &["trayballoon"], ""),
    nx(UI, "screenshot shot.png", "save a screenshot (--window active, --monitor 1, --clipboard)", &["savescreenshot", "savescreenshotfull", "savescreenshotwin"], ""),
    nx(UI, "speak \"Hello\"", "read text aloud", &["speak"], ""),
    nx(UI, "beep 750 300", "beep (or --sys warning for a system sound)", &["beep", "stdbeep"], ""),
    nx(UI, "empty-bin", "empty the recycle bin", &["emptybin"], ""),
    ex(UI, "get-pixel", "color of the pixel under the mouse"),

    nx(SCRIPT, "wait 500", "pause 500 ms", &["wait"], ""),
    nx(SCRIPT, "repeat 5 -- key volup", "repeat a command (--interval ms)", &["loop"], ""),
    nx(SCRIPT, "script tasks.txt", "run commands from a file, one per line", &["script"], ""),
    ex(SCRIPT, "win list --json", "machine-readable output for any list/query"),

    ex(REMOTE, "remote on --password <something>", "let other PCs' ncmd (Linux or Windows) control this one over the LAN"),
    ex(REMOTE, "remote key", "make a shared key instead of / besides a password"),
    ex(REMOTE, "shell \"Get-Process | select -first 5\"", "run a shell command and see its output (works remotely)").win(),
    ex(REMOTE, "shell \"df -h | head -5\"", "run a shell command and see its output (works remotely)").linux(),
    ex(REMOTE, "discover", "find PCs on the LAN with remote control on"),
    ex(REMOTE, "login gamingpc", "log in to another PC once (asks its password; --key for a shared key)"),
    ex(REMOTE, "@gamingpc vol mute", "run any command on a PC you logged in to"),
    ex(REMOTE, "root gamingpc", "interactive shell on that PC, like SSH (`exit` leaves)"),
    ex(REMOTE, "send report.pdf photos @gamingpc", "send files / folders (to its Downloads; @gamingpc:Desktop for another folder)"),
    ex(REMOTE, "get @gamingpc:Documents/notes.txt", "copy a file or folder from that PC to this folder"),
    ex(REMOTE, "@all vol mute", "run a command on every PC you're logged in to"),
    ex(REMOTE, "wake gamingpc --wait", "wake a sleeping PC over the network (Wake-on-LAN)"),
    ex(REMOTE, "hosts", "PCs you're logged in to"),
    ex(REMOTE, "remote status", "on? listening? firewall? which login methods?"),
    ex(REMOTE, "remote off", "stop accepting commands from the LAN"),
    ex(REMOTE, "shell --set-default cmd", "pick the shell (default: PowerShell 7, then 5.1, then cmd)"),
    ex(REMOTE, "@linuxbox win list", "Windows and Linux PCs control each other the same way"),
    ex(SETUP, "install", "put ncmd on PATH; makes it work over SSH too (no prompts)"),
    ex(SETUP, "uninstall", "remove everything install set up"),
    ex(SETUP, "agent status", "is the desktop agent (used by SSH sessions) running?"),
    ex(SETUP, "update", "update ncmd to the latest release (checksum-verified)"),
    ex(SETUP, "update drivers", "driver / firmware / kernel updates: pick from a numbered list (0 = all)"),
    ex(SETUP, "update all", "everything: system packages or Windows Update, apps, firmware, ncmd"),
    ex(SETUP, "@all update all --yes", "update every PC you're logged in to"),
    ex(SETUP, "agent start", "start the agent now (it normally starts at logon)"),
    ex(SETUP, "agent autostart off", "don't start the agent at logon (on turns it back on)"),
    ex(SETUP, "settings", "ncmd's settings and what they're set to"),
    ex(SETUP, "settings auto-elevate on", "commands that need admin rights get them by themselves (no prompt; needs `ncmd admin`)"),
    ex(SETUP, "agent service on", "Windows: the service behind `unlock` (and `admin` with --allow-admin); elevated"),
    ex(SETUP, "admin reg set HKLM\\Software\\X Y 1", "run a command as administrator without a prompt (Windows, opt-in)"),

    ex(DIAG, "diag", "system info to paste into a bug report"),
    ex(DIAG, "log show", "recent runs and errors"),
    ex(DIAG, "-v vol default headphones", "trace every step"),
];

/// NirCmd commands without an ncmd equivalent yet.
static PLANNED: &[&str] = &[
    "runassystem", "setprimarydisplay", "setsubunitvolumedb", "win setstyle", "win setexstyle",
    "win removestyle", "win child", "win iconize", "win activatelast",
];
/// NirCmd commands ncmd deliberately leaves out.
static DROPPED: &[(&str, &str)] = &[
    ("rasdial", "dial-up networking is obsolete"),
    ("rasdialdlg", "dial-up networking is obsolete"),
    ("rashangup", "dial-up networking is obsolete"),
    ("setdialuplogon", "dial-up networking is obsolete"),
    ("remote", "use PowerShell remoting or SSH"),
    ("multiremote", "use PowerShell remoting or SSH"),
    ("setconsolecolor", "use your terminal's settings"),
    ("setconsolemode", "use your terminal's settings"),
    ("consolewrite", "use echo"),
    ("debugwrite", "use ncmd -v and ncmd log"),
    ("cmdwait", "use ncmd wait, or chain commands in a script"),
    ("paramsfile", "use ncmd script"),
    ("filldelete", "overwriting a file doesn't erase it on SSDs (wear levelling), so it would give a false sense of security; use full-disk encryption (BitLocker)"),
];

// ------------------------------------------------------------------ output

struct Out {
    color: bool,
}

impl Out {
    fn new() -> Self {
        let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() && enable_vt();
        Out { color }
    }
    fn paint(&self, code: &str, s: &str) -> String {
        if self.color { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
    }
    fn head(&self, s: &str) -> String {
        self.paint("1;36", s)
    }
    fn cmd(&self, s: &str) -> String {
        self.paint("1", s)
    }
    fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    fn example(&self, e: &Ex) {
        let c = format!("ncmd {}", e.cmd);
        let pad = 40usize.saturating_sub(display_width(&c)).max(2);
        println!("  {}{}{}", self.cmd(&c), " ".repeat(pad), e.desc);
    }
}

/// Terminal columns: East-Asian wide characters and emoji take two.
fn display_width(s: &str) -> usize {
    s.chars()
        .map(|c| match c as u32 {
            0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1FAFF | 0x20000..=0x3FFFD => 2,
            _ => 1,
        })
        .sum()
}

#[cfg(unix)]
fn enable_vt() -> bool {
    std::env::var("TERM").is_ok_and(|t| t != "dumb")
}

/// Classic conhost needs VT processing switched on for ANSI colors (Windows Terminal has it already).
#[cfg(windows)]
fn enable_vt() -> bool {
    use windows::Win32::System::Console::*;
    unsafe {
        let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE) else { return false };
        let mut mode = CONSOLE_MODE::default();
        if GetConsoleMode(h, &mut mode).is_err() {
            return false;
        }
        mode.contains(ENABLE_VIRTUAL_TERMINAL_PROCESSING)
            || SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_ok()
    }
}

pub fn overview() {
    let o = Out::new();
    let what = if cfg!(windows) { "Windows" } else { "Linux" };
    println!("{} — control {what} (and your other PCs) from the command line (a modern NirCmd)\n", o.head("ncmd"));
    for &(topic, n) in TOPICS {
        println!("{}", o.head(&topic.to_uppercase()));
        for e in EXAMPLES.iter().filter(|e| e.topic == topic && here(e)).take(n) {
            o.example(e);
        }
        println!();
    }
    other_os_section(&o);
    println!("{}", o.head("MORE HELP"));
    println!("  {}{}every option of a command", o.cmd("ncmd help win"), " ".repeat(27));
    println!("  {}{}find commands by keyword", o.cmd("ncmd help brightness"), " ".repeat(20));
    println!("  {}{}what to use instead of a NirCmd command", o.cmd("ncmd help setsysvolume"), " ".repeat(18));
    println!("  {}{}all commands and options", o.cmd("ncmd --help"), " ".repeat(29));
}

/// The other OS's exclusive commands, in the form that runs them on such a PC.
fn other_os_section(o: &Out) {
    let (title, only): (&str, fn(&str) -> bool) = if cfg!(windows) {
        ("LINUX ONLY — run on a Linux PC you logged in to", linux_only)
    } else {
        ("WINDOWS ONLY — run on a Windows PC you logged in to", windows_only)
    };
    println!("{}", o.head(title));
    for e in EXAMPLES.iter().filter(|e| only(e.cmd)) {
        o.example(&Ex { cmd: Box::leak(format!("@<pc> {}", e.cmd).into_boxed_str()), ..ex(e.topic, e.cmd, e.desc) });
    }
    println!();
}

/// Where a NirCmd command went. `words` are the first one or two args, lowercase.
enum Nir {
    Mapped(Vec<&'static Ex>),
    Planned(String),
    Dropped(&'static str, &'static str),
}

fn lookup_nircmd(words: &[String]) -> Option<Nir> {
    let first = words.first()?.to_lowercase();
    let two = words.get(1).map(|w| format!("{first} {}", w.to_lowercase()));
    for key in two.iter().chain(std::iter::once(&first)) {
        let hits: Vec<&Ex> = EXAMPLES.iter().filter(|e| e.nircmd.contains(&key.as_str())).collect();
        if !hits.is_empty() {
            return Some(Nir::Mapped(hits));
        }
        if PLANNED.contains(&key.as_str()) {
            return Some(Nir::Planned(key.clone()));
        }
        if let Some(&(name, why)) = DROPPED.iter().find(|(n, _)| n == key) {
            return Some(Nir::Dropped(name, why));
        }
    }
    None
}

fn print_nircmd(o: &Out, name: &str, n: &Nir) {
    match n {
        Nir::Mapped(hits) => {
            println!("NirCmd {} in ncmd:\n", o.cmd(name));
            for e in hits {
                o.example(e);
            }
            let notes: Vec<&str> = hits.iter().map(|e| e.note).filter(|n| !n.is_empty()).collect();
            if !notes.is_empty() {
                println!();
                for n in notes {
                    println!("  {}", o.dim(n));
                }
            }
        }
        Nir::Planned(k) => println!("NirCmd {} is not in ncmd yet — it's planned.", o.cmd(k)),
        Nir::Dropped(k, why) => println!("NirCmd {} isn't in ncmd: {why}.", o.cmd(k)),
    }
}

/// Called when the first argument isn't an ncmd command: explain NirCmd names. True if handled.
pub fn explain_unknown(args: &[String]) -> bool {
    let Some(n) = lookup_nircmd(args) else { return false };
    let o = Out { color: false };
    eprint!("ncmd: '{}' is a NirCmd command. ", args[0]);
    match &n {
        Nir::Mapped(hits) => {
            eprintln!("Use:\n");
            for e in hits {
                eprintln!("  ncmd {:<36} {}", e.cmd, e.desc);
            }
            for note in hits.iter().map(|e| e.note).filter(|n| !n.is_empty()) {
                eprintln!("\n  {note}");
            }
        }
        _ => {
            eprintln!();
            print_nircmd(&o, &args[0], &n);
        }
    }
    true
}

pub fn help(topic: &[String]) {
    if topic.is_empty() {
        return overview();
    }
    let o = Out::new();

    // 1. an ncmd command path: `help vol`, `help win move`
    let mut root = crate::Cli::command();
    root.build();
    let mut cur = &root;
    let mut path = Vec::new();
    for w in topic {
        match cur.find_subcommand(w) {
            Some(sc) => {
                path.push(sc.get_name().to_string());
                cur = sc;
            }
            None => break,
        }
    }
    if !path.is_empty() && path.len() == topic.len() {
        println!("{}", cur.clone().render_long_help());
        let prefix = path.join(" ");
        let exs: Vec<&Ex> = EXAMPLES
            .iter()
            .filter(|e| (e.cmd == prefix || e.cmd.starts_with(&format!("{prefix} "))) && (here(e) || ((windows_only(e.cmd) || linux_only(e.cmd)) && e.flavor == Flavor::Any)))
            .collect();
        if !exs.is_empty() {
            println!("{}", o.head("Examples:"));
            for e in exs {
                if here(e) {
                    o.example(e);
                } else {
                    let os = if cfg!(windows) { "Linux" } else { "Windows" };
                    o.example(&Ex { cmd: Box::leak(format!("@<pc> {}", e.cmd).into_boxed_str()), ..ex(e.topic, e.cmd, Box::leak(format!("{os} only: runs on a {os} PC").into_boxed_str())) });
                }
            }
        }
        return;
    }

    // 2. a NirCmd command name
    if let Some(n) = lookup_nircmd(topic) {
        let name = if matches!(n, Nir::Mapped(_)) && topic.len() > 1 && topic[0].eq_ignore_ascii_case("win") {
            format!("{} {}", topic[0], topic[1])
        } else {
            topic[0].clone()
        };
        return print_nircmd(&o, &name, &n);
    }

    // 3. keyword search over examples, descriptions, topics and NirCmd names
    let words: Vec<String> = topic.iter().map(|w| w.to_lowercase()).collect();
    let hits: Vec<&Ex> = EXAMPLES
        .iter()
        .filter(|e| here(e))
        .filter(|e| {
            let hay = format!("{} {} {} {}", e.cmd, e.desc, e.topic, e.nircmd.join(" ")).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect();
    if hits.is_empty() {
        println!("Nothing found for '{}'. Try {} for an overview.", topic.join(" "), o.cmd("ncmd help"));
        return;
    }
    for e in hits {
        o.example(e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Every example must parse with the real CLI definition.
    #[test]
    fn examples_parse() {
        for e in EXAMPLES {
            let mut args = crate::util::split_line(e.cmd);
            // `@pc <command>` runs <command> on another PC: check the command itself
            if args.first().is_some_and(|a| a.starts_with('@')) {
                args.remove(0);
            }
            let r = crate::Cli::try_parse_from(std::iter::once("ncmd".to_string()).chain(args));
            assert!(r.is_ok(), "example `ncmd {}` does not parse: {}", e.cmd, r.err().unwrap());
        }
    }

    #[test]
    fn topics_cover_examples() {
        for e in EXAMPLES {
            assert!(TOPICS.iter().any(|(t, _)| *t == e.topic), "{} has unknown topic", e.cmd);
        }
    }

    #[test]
    fn nircmd_lookup() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(matches!(lookup_nircmd(&s(&["SetSysVolume", "32768"])), Some(Nir::Mapped(h)) if h[0].cmd == "vol set 50"));
        assert!(matches!(lookup_nircmd(&s(&["win", "settopmost"])), Some(Nir::Mapped(h)) if h[0].cmd.starts_with("win top")));
        assert!(matches!(lookup_nircmd(&s(&["regsetval"])), Some(Nir::Mapped(h)) if h[0].cmd.starts_with("reg set")));
        assert!(matches!(lookup_nircmd(&s(&["setfiletime"])), Some(Nir::Mapped(_))));
        assert!(matches!(lookup_nircmd(&s(&["setprimarydisplay"])), Some(Nir::Planned(_))));
        assert!(matches!(lookup_nircmd(&s(&["filldelete"])), Some(Nir::Dropped(..))));
        assert!(matches!(lookup_nircmd(&s(&["rasdial"])), Some(Nir::Dropped(..))));
        assert!(lookup_nircmd(&s(&["vol"])).is_none());
    }
}
