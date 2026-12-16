#![doc = "ncmd — a modern NirCmd replacement for Windows."]

#[macro_use]
mod common;
mod agent;
mod cli;
mod desktop;
mod devices;
mod system;
mod update;

// Flat aliases so every module can say crate::util, crate::window, … regardless of folder.
use agent::install;
use cli::help;
use common::{com, log, util};
use desktop::{hotkey, image, misc, shell, window};
use devices::{audio, cdrom, display, input, media};
use system::{files, power, process, reg, service, winshell};

use std::io::Read;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use windows::Win32::UI::WindowsAndMessaging::*;

use util::{Toggle, print_json};

#[derive(Parser)]
#[command(
    name = "ncmd",
    version,
    about = "A modern NirCmd replacement for Windows",
    after_help = "Window selectors: active | cursor | title:<text> | exact:<title> | class:<name> | \
                  process:<exe> | pid:<n> | hwnd:<0x..> | <text> (= title substring)\n\
                  Exit code: 0 ok, 1 error; `msgbox`/`proc exists`/`win exists` use it as a result.",
    allow_negative_numbers = true,
    disable_help_subcommand = true
)]
struct Cli {
    /// JSON output for list/query commands
    #[arg(long, global = true)]
    json: bool,
    /// Trace every Windows API step to stderr and the log file (or set NCMD_VERBOSE=1)
    #[arg(short, long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Examples by topic; `help <command>`, `help <keyword>`, `help <nircmd command>`
    Help {
        /// Command (`vol`, `win move`), keyword (`brightness`) or NirCmd command (`setsysvolume`)
        topic: Vec<String>,
    },
    /// Install ncmd: copy it, add it to PATH, start the desktop agent at logon (no prompts).
    /// From an elevated terminal (e.g. SSH as admin) it installs for all users — needed for SSH,
    /// which only sees the system PATH; otherwise just for you, without admin rights.
    Install {
        /// Force an all-users install (Program Files, system PATH); needs an elevated terminal
        #[arg(long, conflicts_with = "user")]
        system: bool,
        /// Force a per-user install (no admin needed, but not on PATH for SSH sessions)
        #[arg(long)]
        user: bool,
        /// Don't install the agent (ncmd then only works in desktop sessions)
        #[arg(long, conflicts_with = "agent_only")]
        no_agent: bool,
        /// Only set up the agent (ncmd is already on PATH, e.g. via Scoop / winget — detected automatically)
        #[arg(long)]
        agent_only: bool,
    },
    /// Remove what `ncmd install` set up (every install found; all-users needs an elevated terminal)
    Uninstall {
        /// Only stop and unregister the agent (used by Scoop on uninstall)
        #[arg(long)]
        agent_only: bool,
    },
    /// Find PCs on the LAN that have `ncmd remote on`
    Discover,
    /// Log in to another PC's ncmd once: `ncmd login gamingpc` (asks for its password; or --key)
    Login {
        /// PC name from `ncmd discover`, or an IP address
        target: String,
        /// Shared key from `ncmd remote key` on that PC
        #[arg(long, conflicts_with = "password")]
        key: Option<String>,
        /// Password (for scripts; it lands in your shell history)
        #[arg(long)]
        password: Option<String>,
    },
    /// Forget a PC you logged in to
    Logout { target: String },
    /// PCs you're logged in to (* = default)
    Hosts,
    /// Set the default PC for `ncmd @` (no name: list your PCs)
    Default { target: Option<String> },
    /// Interactive shell on another PC, like SSH: `ncmd root gamingpc` (or `ncmd @gamingpc root`)
    Root {
        /// PC you logged in to (default: your default PC)
        target: Option<String>,
    },
    /// Update ncmd to the latest release (checksum-verified; Scoop installs: `scoop update ncmd`)
    Update {
        /// Only say whether an update exists
        #[arg(long)]
        check: bool,
        /// Reinstall even if already up to date
        #[arg(long)]
        force: bool,
    },
    /// Let other PCs' ncmd (Linux or Windows) control this PC over the LAN (password or shared key)
    #[command(subcommand)]
    Remote(RemoteCmd),
    /// The desktop agent that runs commands for SSH sessions: status / stop
    #[command(subcommand)]
    Agent(AgentCmd),
    /// System / device / per-app volume (replaces setsysvolume, mutesysvolume, setappvolume, setdefaultsounddevice …)
    #[command(subcommand, visible_alias = "audio")]
    Vol(VolCmd),
    /// Window control (replaces `win …`)
    #[command(subcommand)]
    Win(WinCmd),
    /// Process control (replaces killprocess, closeprocess, setprocesspriority)
    #[command(subcommand, visible_alias = "process")]
    Proc(ProcCmd),
    /// Run a program, document or URL (replaces exec, exec2, elevate)
    #[command(allow_hyphen_values = true)]
    Exec(ExecArgs),
    /// Monitor power, list, modes (replaces `monitor off/on/low`)
    #[command(subcommand)]
    Monitor(MonitorCmd),
    /// Brightness for laptop panels (WMI) AND external monitors (DDC/CI)
    #[command(subcommand)]
    Brightness(BrightnessCmd),
    /// Change resolution / refresh rate / bit depth (replaces setdisplay)
    SetDisplay(SetDisplayArgs),
    /// Lock the workstation
    Lock,
    /// Sleep (handles Modern Standby machines)
    Sleep {
        #[arg(long)]
        force: bool,
    },
    /// Hibernate
    Hibernate {
        #[arg(long)]
        force: bool,
    },
    /// Shut down and power off (replaces exitwin poweroff)
    Shutdown(ExitArgs),
    /// Reboot (replaces exitwin reboot)
    Reboot(ExitArgs),
    /// Log off (replaces exitwin logoff)
    Logoff {
        #[arg(long)]
        force: bool,
    },
    /// Abort a pending delayed shutdown/reboot
    AbortShutdown,
    /// Start the screensaver; or change its settings: --timeout 600, --off, --on
    /// (replaces screensaver, screensavertimeout)
    Screensaver {
        /// Minutes of idle time before it starts, in seconds
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u32>,
        /// Disable the screensaver
        #[arg(long, conflicts_with = "on")]
        off: bool,
        /// Enable the screensaver
        #[arg(long)]
        on: bool,
        /// Show the current settings
        #[arg(long)]
        status: bool,
    },
    /// Open or close the CD/DVD tray (replaces cdrom)
    Cdrom {
        #[arg(value_enum)]
        action: OpenClose,
        /// Drive letter (default: the first optical drive)
        drive: Option<String>,
    },
    /// File timestamps: show, set, or copy from another file (replaces setfiletime, clonefiletime)
    #[command(subcommand)]
    File(FileCmd),
    /// Convert / resize images (replaces convertimage, convertimages)
    #[command(subcommand)]
    Image(ImageCmd),
    /// Run a command line in a shell and show its output (PowerShell 7 → 5.1 → cmd); works from Linux
    Shell {
        /// The command line; `-` reads a script from stdin
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
        /// Use this shell for this run: pwsh, powershell, cmd, or a path
        #[arg(long)]
        using: Option<String>,
        /// Make this the default shell: pwsh, powershell, cmd, or a path
        #[arg(long, value_name = "SHELL")]
        set_default: Option<String>,
    },
    /// Keep the PC (and optionally the display) awake. 0 = until killed
    KeepAwake {
        #[arg(default_value_t = 0)]
        seconds: u64,
        #[arg(long)]
        display: bool,
    },
    /// Press key combos: `ncmd key ctrl+shift+esc`, `ncmd key win+d`, `ncmd key volup --repeat 5`
    Key(KeyArgs),
    /// Type Unicode text into the focused window
    Type {
        text: String,
        /// Delay between characters (ms)
        #[arg(long, default_value_t = 0)]
        delay: u64,
    },
    /// Mouse control (replaces setcursor, movecursor, sendmouse)
    #[command(subcommand)]
    Mouse(MouseCmd),
    /// Clipboard (replaces clipboard set/readfile/writefile/clear)
    #[command(subcommand)]
    Clip(ClipCmd),
    /// Play an audio file (mp3, wav, wma, m4a, mid …): `ncmd play song.mp3 --volume 50` (replaces mediaplay)
    Play {
        file: String,
        /// 0-100 (this playback only; the system volume is unchanged)
        #[arg(long)]
        volume: Option<u32>,
        /// Stop after this many milliseconds
        #[arg(long = "for", value_name = "MS")]
        for_ms: Option<u64>,
        /// Start over when it ends (until --for or Ctrl+C)
        #[arg(long = "loop")]
        repeat: bool,
        /// Return immediately; keep playing in the background
        #[arg(long)]
        background: bool,
    },
    /// Read / write / delete registry values and keys (replaces regsetval, regdelval, regdelkey, regedit)
    #[command(subcommand)]
    Reg(RegCmd),
    /// Read / write INI files (replaces inisetval, inidelval, inidelsec)
    #[command(subcommand)]
    Ini(IniCmd),
    /// Start / stop / configure Windows services (replaces `service …`)
    #[command(subcommand, visible_alias = "svc")]
    Service(ServiceCmd),
    /// Create a shortcut (.lnk, or .url for web links): `ncmd shortcut notepad.exe desktop`
    /// (replaces shortcut, urlshortcut, cmdshortcut)
    Shortcut(ShortcutArgs),
    /// Move files or folders to the recycle bin (replaces moverecyclebin)
    Recycle {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Make Windows reload settings: environment variables, policy, regional settings, icons
    /// (replaces sysrefresh, shellrefresh)
    Refresh {
        #[arg(value_enum, default_value = "all")]
        what: shell::Refresh,
    },
    /// Global hotkeys that run ncmd commands: `ncmd hotkey add ctrl+alt+m vol mute` (needs the agent)
    #[command(subcommand)]
    Hotkey(HotkeyCmd),
    /// Control what's playing (Spotify, browser, players): `ncmd media next`, `ncmd media info`
    #[command(subcommand)]
    Media(MediaCmd),
    /// Text to speech (SAPI)
    Speak {
        text: String,
        /// -10..10
        #[arg(long, default_value_t = 0)]
        rate: i32,
        /// 0..100
        #[arg(long, default_value_t = 100)]
        volume: u16,
        /// Treat text as SAPI XML
        #[arg(long)]
        xml: bool,
    },
    /// Message box; exit code = button (1 ok, 2 cancel, 6 yes, 7 no …) (replaces infobox, qbox)
    Msgbox(MsgboxArgs),
    /// Ask yes/no; on Yes run the ncmd command after `--` (replaces qbox/qboxcom)
    Confirm {
        text: String,
        #[arg(long, default_value = "ncmd")]
        title: String,
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
    /// Show a notification/toast (replaces trayballoon)
    Notify {
        title: String,
        text: String,
        #[arg(long, value_enum, default_value = "info")]
        icon: misc::Icon,
        /// How long the tray icon stays (ms)
        #[arg(long, default_value_t = 6000)]
        timeout: u64,
    },
    /// Beep: `ncmd beep 750 300`, or a system sound: `ncmd beep --sys warning`
    Beep {
        #[arg(default_value_t = 750)]
        freq: u32,
        #[arg(default_value_t = 200)]
        ms: u32,
        #[arg(long, value_enum)]
        sys: Option<misc::SysSound>,
    },
    /// Screenshot to PNG and/or clipboard (replaces savescreenshot*)
    Screenshot(ShotArgs),
    /// Print the color of a screen pixel (default: under the cursor)
    GetPixel { x: Option<i32>, y: Option<i32> },
    /// Empty the recycle bin
    EmptyBin { drive: Option<String> },
    /// Sleep for N milliseconds
    Wait { ms: u64 },
    /// Run ncmd commands from a file (one per line, # comments). `-` = stdin
    Script { file: String },
    /// Show / locate / clear the log file (%LOCALAPPDATA%\\ncmd\\ncmd.log)
    #[command(subcommand)]
    Log(LogCmd),
    /// Print OS version, monitors, audio devices and DPI info (paste this into bug reports)
    Diag,
    /// Repeat an ncmd command: `ncmd repeat 5 --interval 1000 -- key volup`  (0 = forever)
    Repeat {
        count: u64,
        #[arg(long, default_value_t = 0)]
        interval: u64,
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
}

#[derive(Subcommand)]
enum RemoteCmd {
    /// Accept commands from the LAN (asks for a password if none is set yet)
    On {
        #[arg(long)]
        password: Option<String>,
        /// Name shown to `ncmd discover` (default: the computer name)
        #[arg(long)]
        name: Option<String>,
    },
    /// Stop accepting commands from the LAN
    Off,
    /// Set or change the password (Linux machines log in again); --clear disables password login
    Password {
        password: Option<String>,
        #[arg(long, conflicts_with = "password")]
        clear: bool,
    },
    /// Generate a shared key (printed once) for `ncmd login <pc> --key …`; --clear disables it
    Key {
        #[arg(long)]
        clear: bool,
    },
    /// Name shown to `ncmd discover`
    Name { name: String },
    /// Is remote control on, listening, allowed through the firewall?
    Status,
}

#[derive(Subcommand)]
enum AgentCmd {
    /// Run the agent in this desktop session (started by `ncmd install` at logon)
    #[command(hide = true)]
    Run {
        /// Started by the logon entry: exit if autostart is off
        #[arg(long)]
        logon: bool,
    },
    /// Start the agent at logon: on / off (no argument = show)
    Autostart {
        #[arg(value_enum)]
        state: Option<util::OnOff>,
    },
    /// Is an agent reachable from here?
    Status,
    /// Stop your agent
    Stop,
    /// Start the agent now (it normally starts at logon)
    Start,
}

// ------------------------------------------------------------------ reg / ini / service / shortcut

#[derive(Subcommand)]
enum RegCmd {
    /// Print a value (or all values of the key): `ncmd reg get HKCU\Software\X Name`
    Get {
        key: String,
        /// Value name; `@` = the key's default value
        value: Option<String>,
    },
    /// Set a value (creates the key): `ncmd reg set HKCU\Software\X Count 5 --type dword`
    #[command(allow_negative_numbers = true)]
    Set {
        key: String,
        /// Value name; `@` = the key's default value
        value: String,
        /// Data; several words for --type multi (one string each). Data starting with - : put it after --
        #[arg(required = true)]
        data: Vec<String>,
        #[arg(long = "type", short, value_enum, default_value = "sz")]
        kind: reg::RegType,
    },
    /// Delete a value, or with --tree the key and everything under it
    #[command(alias = "delete")]
    Del {
        key: String,
        value: Option<String>,
        /// Delete the whole key with all subkeys
        #[arg(long, conflicts_with = "value")]
        tree: bool,
    },
    /// List subkeys and values
    #[command(alias = "ls")]
    List { key: String },
    /// Exit 0 if the key (or value) exists, 1 if not
    Exists { key: String, value: Option<String> },
    /// Open regedit at this key
    Open { key: String },
}

#[derive(Subcommand)]
enum IniCmd {
    /// Print a value: `ncmd ini get settings.ini General Theme` (exit 1 if missing)
    Get { file: String, section: String, key: String },
    /// Set a value (creates file / section as needed)
    Set { file: String, section: String, key: String, value: String },
    /// Delete a key, or the whole section if no key is given
    #[command(alias = "delete")]
    Del { file: String, section: String, key: Option<String> },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// List services (optional name filter)
    List {
        filter: Option<String>,
        /// Only running services
        #[arg(long)]
        running: bool,
    },
    /// State, startup type and pid of a service
    Status { name: String },
    /// Start (waits until running)
    Start {
        name: String,
        #[arg(long, default_value_t = 30000)]
        timeout: u64,
    },
    /// Stop (waits until stopped)
    Stop {
        name: String,
        #[arg(long, default_value_t = 30000)]
        timeout: u64,
    },
    /// Stop, then start
    Restart {
        name: String,
        #[arg(long, default_value_t = 30000)]
        timeout: u64,
    },
    Pause {
        name: String,
        #[arg(long, default_value_t = 30000)]
        timeout: u64,
    },
    /// Resume a paused service
    #[command(alias = "resume")]
    Continue {
        name: String,
        #[arg(long, default_value_t = 30000)]
        timeout: u64,
    },
    /// Startup type: auto, delayed, manual, disabled
    Startup {
        name: String,
        #[arg(value_enum)]
        kind: service::Startup,
    },
}

#[derive(Args)]
struct ShortcutArgs {
    /// Program, file, folder or URL (omit with --ncmd)
    #[arg(required_unless_present = "ncmd")]
    target: Option<String>,
    /// desktop (default), startmenu, startup, a folder, or a full path ending in .lnk
    #[arg(default_value = "desktop")]
    location: String,
    /// Shortcut name (default: the target's name)
    #[arg(long, short)]
    name: Option<String>,
    /// Make the shortcut run an ncmd command, e.g. --ncmd "vol mute" (no console window flashes);
    /// then the first argument is the location
    #[arg(long)]
    ncmd: Option<String>,
    /// Arguments for the target
    #[arg(long, allow_hyphen_values = true)]
    args: Option<String>,
    /// Icon file, optionally with index: shell32.dll,4
    #[arg(long)]
    icon: Option<String>,
    /// Working directory (default: the target's folder)
    #[arg(long)]
    workdir: Option<String>,
    /// Global hotkey (desktop / start menu shortcuts): ctrl+alt+m
    #[arg(long)]
    hotkey: Option<String>,
    #[arg(long, value_enum, default_value = "normal")]
    show: process::Show,
    /// Tooltip text
    #[arg(long)]
    description: Option<String>,
}

#[derive(Copy, Clone, clap::ValueEnum)]
enum OpenClose {
    #[value(alias = "eject")]
    Open,
    Close,
}

#[derive(Subcommand)]
enum FileCmd {
    /// Show or set created / modified / accessed: `ncmd file time a.txt --modified "2026-12-16 15:30"`
    Time {
        path: String,
        /// now, 2026-12-16, "2026-12-16 15:30" (local time)
        #[arg(long)]
        modified: Option<String>,
        #[arg(long)]
        created: Option<String>,
        #[arg(long)]
        accessed: Option<String>,
        /// Set all three
        #[arg(long, conflicts_with_all = ["modified", "created", "accessed", "from"])]
        all: Option<String>,
        /// Copy all three from this file (clonefiletime)
        #[arg(long)]
        from: Option<String>,
    },
}

#[derive(Subcommand)]
enum ImageCmd {
    /// `ncmd image convert in.png out.jpg`, or many: `ncmd image convert *.png --to jpg`
    Convert {
        /// Input file(s); with --to, every input gets the new extension
        #[arg(required = true)]
        files: Vec<String>,
        /// Output type for many files: jpg, png, bmp, tif, gif
        #[arg(long)]
        to: Option<String>,
        /// Resize to this width (keeps aspect ratio unless --height is given too)
        #[arg(long)]
        width: Option<u32>,
        #[arg(long)]
        height: Option<u32>,
        /// JPEG quality 1-100
        #[arg(long)]
        quality: Option<u32>,
    },
}

#[derive(Subcommand)]
enum HotkeyCmd {
    /// Add or replace: `ncmd hotkey add ctrl+alt+m vol mute`
    Add {
        /// Key combo: ctrl+alt+m, win+shift+f1, f13, playpause …
        keys: String,
        /// The ncmd command to run
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Remove a hotkey
    #[command(alias = "rm", alias = "del")]
    Remove { keys: String },
    /// List configured hotkeys
    #[command(alias = "ls")]
    List,
    /// Re-read the config and show which keys registered (e.g. after editing hotkeys.json)
    Reload,
}

#[derive(Subcommand)]
enum MediaCmd {
    Play(MediaApp),
    Pause(MediaApp),
    /// Play / pause
    #[command(alias = "playpause")]
    Toggle(MediaApp),
    Next(MediaApp),
    #[command(alias = "previous")]
    Prev(MediaApp),
    Stop(MediaApp),
    /// Title, artist, position of what's playing
    #[command(alias = "now")]
    Info(MediaApp),
    /// Every app currently reporting media
    List,
}

#[derive(Args)]
struct MediaApp {
    /// Only this app (part of its name: spotify, chrome, firefox, vlc …)
    #[arg(long, short)]
    app: Option<String>,
}

// ------------------------------------------------------------------ vol

#[derive(Args)]
struct Dev {
    /// Device name substring or id (default: current default device)
    #[arg(long, short)]
    device: Option<String>,
    /// Operate on the recording (microphone) side
    #[arg(long, short)]
    mic: bool,
}

#[derive(Subcommand)]
enum VolCmd {
    /// Print volume and mute state
    Get(Dev),
    /// Set volume in percent: `ncmd vol set 35`
    Set {
        percent: f32,
        #[command(flatten)]
        dev: Dev,
    },
    /// Change volume by percent: `ncmd vol change -5`
    #[command(allow_negative_numbers = true)]
    Change {
        delta: f32,
        #[command(flatten)]
        dev: Dev,
    },
    /// Mute on/off/toggle (default toggle)
    Mute {
        #[arg(value_enum, default_value = "toggle")]
        state: Toggle,
        #[command(flatten)]
        dev: Dev,
    },
    /// List playback & recording devices
    Devices,
    /// Set the default device (all roles unless --role)
    Default {
        name: String,
        #[arg(long, short)]
        mic: bool,
        #[arg(long, value_enum)]
        role: Option<Role>,
    },
    /// List per-application audio sessions
    Apps {
        #[arg(long, short)]
        mic: bool,
    },
    /// Per-app volume: `ncmd vol app spotify 40`, `ncmd vol app chrome -10 --relative`
    #[command(allow_negative_numbers = true)]
    App {
        /// Process name (with or without .exe), pid, or "system"
        process: String,
        percent: f32,
        #[arg(long, short)]
        relative: bool,
        #[arg(long, short)]
        mic: bool,
    },
    /// Per-app mute: `ncmd vol app-mute discord toggle`
    AppMute {
        process: String,
        #[arg(value_enum, default_value = "toggle")]
        state: Toggle,
        #[arg(long, short)]
        mic: bool,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Role {
    Console,
    Multimedia,
    Communications,
}

// ------------------------------------------------------------------ win

#[derive(Args, Clone)]
struct Target {
    /// Window selector (see --help footer)
    target: String,
    /// Apply to every matching window, not just the topmost
    #[arg(long, short)]
    all: bool,
}

#[derive(Subcommand)]
enum WinCmd {
    /// List windows
    List {
        /// Include hidden windows
        #[arg(long)]
        hidden: bool,
    },
    /// Show details for a window
    Info(Target),
    /// Exit 0 if a matching window exists, 1 otherwise
    Exists(Target),
    /// Bring to front and focus (works around foreground-lock)
    Activate(Target),
    /// Politely close (WM_CLOSE)
    Close(Target),
    /// Kill the owning process
    Kill(Target),
    /// Minimize
    Min(Target),
    /// Maximize
    Max(Target),
    /// Restore from minimized / maximized
    Restore(Target),
    /// Hide (stays running; `win show` brings it back)
    Hide(Target),
    /// Show a hidden window
    Show(Target),
    /// Flash the taskbar button
    Flash {
        #[command(flatten)]
        t: Target,
        #[arg(long, default_value_t = 5)]
        count: u32,
    },
    /// Always-on-top on/off/toggle
    Top {
        #[command(flatten)]
        t: Target,
        #[arg(value_enum, default_value = "toggle")]
        state: Toggle,
    },
    /// Opacity in percent (100 = opaque)
    #[command(allow_negative_numbers = true)]
    Opacity {
        #[command(flatten)]
        t: Target,
        percent: u8,
    },
    /// Move visible frame to x,y (border-corrected)
    #[command(allow_negative_numbers = true)]
    Move {
        #[command(flatten)]
        t: Target,
        x: i32,
        y: i32,
    },
    /// Resize visible frame
    #[command(allow_negative_numbers = true)]
    Resize {
        #[command(flatten)]
        t: Target,
        width: i32,
        height: i32,
    },
    /// Move + resize
    #[command(allow_negative_numbers = true)]
    SetPos {
        #[command(flatten)]
        t: Target,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    /// Center on its monitor's work area
    Center(Target),
    /// Change the title text
    SetTitle {
        #[command(flatten)]
        t: Target,
        title: String,
    },
    /// Press a button in a dialog by its text: `ncmd win click-button "Save changes" "Don't save"`
    /// (replaces dlg / dlgany)
    ClickButton {
        #[command(flatten)]
        t: Target,
        /// Button text (case-insensitive, & ignored; a prefix works)
        button: String,
    },
    /// Hide if visible, show if hidden
    ToggleHide(Target),
    /// Resize so the inside (client area) is exactly W x H
    ClientSize {
        #[command(flatten)]
        t: Target,
        width: i32,
        height: i32,
    },
    /// SendMessage (prints the result): `ncmd win send-msg active close`, or a number like 0x10
    SendMsg {
        #[command(flatten)]
        t: Target,
        msg: String,
        #[arg(default_value = "0", allow_hyphen_values = true)]
        wparam: String,
        #[arg(default_value = "0", allow_hyphen_values = true)]
        lparam: String,
    },
    /// PostMessage (doesn't wait)
    PostMsg {
        #[command(flatten)]
        t: Target,
        msg: String,
        #[arg(default_value = "0", allow_hyphen_values = true)]
        wparam: String,
        #[arg(default_value = "0", allow_hyphen_values = true)]
        lparam: String,
    },
    /// Wait until a matching window appears (exit 1 on timeout)
    Wait {
        #[command(flatten)]
        t: Target,
        #[arg(long)]
        timeout: Option<u64>,
    },
}

// ------------------------------------------------------------------ proc / exec

#[derive(Subcommand)]
enum ProcCmd {
    /// List processes (optional name filter)
    List { filter: Option<String> },
    /// Kill by name or pid
    Kill {
        targets: Vec<String>,
        /// Also kill child processes
        #[arg(long)]
        tree: bool,
    },
    /// Close the process' windows politely (WM_CLOSE) — like NirCmd closeprocess
    Close { target: String },
    /// Set priority class
    Priority {
        target: String,
        #[arg(value_enum)]
        level: process::Priority,
    },
    /// Exit 0 if running, 1 if not
    Exists { target: String },
    /// Freeze a process (all its threads) until `proc resume`
    Suspend { target: String },
    /// Unfreeze a suspended process
    Resume { target: String },
    /// Which CPUs a process may use: `ncmd proc affinity game 0-3` (no CPUs given = show)
    Affinity { target: String, cpus: Option<String> },
    /// Wait until the process exits (exit 1 on timeout)
    WaitClose {
        target: String,
        #[arg(long)]
        timeout: Option<u64>,
    },
}

#[derive(Args)]
struct ExecArgs {
    /// Window state
    #[arg(long, value_enum, default_value = "normal")]
    show: process::Show,
    /// Run elevated (UAC prompt)
    #[arg(long)]
    elevate: bool,
    /// Wait for exit and return its exit code
    #[arg(long)]
    wait: bool,
    /// Working directory
    #[arg(long)]
    cwd: Option<String>,
    /// Run as another user (replaces runas): PC\\name, name@domain or name
    #[arg(long = "as", value_name = "USER", conflicts_with = "elevate")]
    as_user: Option<String>,
    /// Password for --as (asked for if missing)
    #[arg(long, requires = "as_user")]
    password: Option<String>,
    program: String,
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

// ------------------------------------------------------------------ display / power

#[derive(Subcommand)]
enum MonitorCmd {
    /// Turn displays off (delay avoids the triggering keypress waking them)
    Off {
        #[arg(long, default_value_t = 500)]
        delay: u64,
    },
    /// Low-power mode
    Low {
        #[arg(long, default_value_t = 500)]
        delay: u64,
    },
    /// Wake displays
    On,
    /// List monitors with index, position and mode
    List,
    /// Switch input (DDC/CI): `ncmd monitor input hdmi1`; no argument = show current and supported
    Input {
        /// hdmi1, hdmi2, dp1, dp2, usbc, dvi, vga … or a number (MCCS code)
        input: Option<String>,
        #[arg(long, short)]
        monitor: Option<usize>,
    },
    /// List supported modes for a monitor
    Modes {
        #[arg(long, short)]
        monitor: Option<usize>,
    },
}

#[derive(Subcommand)]
enum BrightnessCmd {
    /// Print brightness of each controllable display
    Get {
        #[arg(long, short)]
        monitor: Option<usize>,
    },
    /// Set 0-100
    #[command(allow_negative_numbers = true)]
    Set {
        percent: i32,
        #[arg(long, short)]
        monitor: Option<usize>,
    },
    /// Change by delta: `ncmd brightness change -10`
    #[command(allow_negative_numbers = true)]
    Change {
        delta: i32,
        #[arg(long, short)]
        monitor: Option<usize>,
    },
}

#[derive(Args)]
struct SetDisplayArgs {
    /// e.g. 2560x1440 (optional if only changing refresh)
    resolution: Option<String>,
    #[arg(long)]
    hz: Option<u32>,
    #[arg(long)]
    bits: Option<u32>,
    /// Monitor index from `ncmd monitor list` (default primary)
    #[arg(long, short)]
    monitor: Option<usize>,
    /// Don't persist to registry
    #[arg(long)]
    temp: bool,
}

#[derive(Args)]
struct ExitArgs {
    /// Force-close apps (may lose unsaved work)
    #[arg(long)]
    force: bool,
    /// Delay in seconds (shows the Windows countdown; cancel with abort-shutdown)
    #[arg(long, default_value_t = 0)]
    delay: u32,
    #[arg(long)]
    message: Option<String>,
}

// ------------------------------------------------------------------ input

#[derive(Args)]
struct KeyArgs {
    /// One or more combos pressed in sequence
    #[arg(required = true)]
    combos: Vec<String>,
    /// Only press down
    #[arg(long, conflicts_with = "up")]
    down: bool,
    /// Only release
    #[arg(long)]
    up: bool,
    /// Hold duration (ms)
    #[arg(long, default_value_t = 0)]
    hold: u64,
    /// Repeat the whole sequence N times
    #[arg(long, default_value_t = 1)]
    repeat: u32,
    /// Delay between combos (ms)
    #[arg(long, default_value_t = 30)]
    delay: u64,
}

#[derive(Subcommand)]
enum MouseCmd {
    /// Print cursor position
    Pos,
    /// Absolute move (physical pixels, virtual desktop)
    #[command(allow_negative_numbers = true)]
    Move { x: i32, y: i32 },
    /// Relative move
    #[command(allow_negative_numbers = true)]
    MoveBy { dx: i32, dy: i32 },
    /// Click: `ncmd mouse click right --at 100 200`
    #[command(allow_negative_numbers = true)]
    Click {
        #[arg(value_enum, default_value = "left")]
        button: input::Button,
        #[arg(long)]
        double: bool,
        #[arg(long, num_args = 2, value_names = ["X", "Y"])]
        at: Option<Vec<i32>>,
        /// Put the cursor back afterwards
        #[arg(long)]
        restore: bool,
    },
    /// Press a button without releasing it
    Down {
        #[arg(value_enum, default_value = "left")]
        button: input::Button,
    },
    /// Release a button
    Up {
        #[arg(value_enum, default_value = "left")]
        button: input::Button,
    },
    /// Wheel notches (+up / -down), fractions allowed
    #[command(allow_negative_numbers = true)]
    Scroll { notches: f32 },
    /// Horizontal wheel (+right / -left)
    #[command(allow_negative_numbers = true)]
    Hscroll { notches: f32 },
    /// Drag from (x1,y1) to (x2,y2)
    #[command(allow_negative_numbers = true)]
    Drag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        #[arg(long, value_enum, default_value = "left")]
        button: input::Button,
        #[arg(long, default_value_t = 200)]
        duration: u64,
    },
}

// ------------------------------------------------------------------ misc

#[derive(Subcommand)]
enum LogCmd {
    /// Print the last N lines (default 60)
    Show {
        #[arg(short = 'n', long, default_value_t = 60)]
        lines: usize,
    },
    /// Print the log file path
    Path,
    /// Open the log in the default editor
    Open,
    /// Delete the log
    Clear,
}

#[derive(Subcommand)]
enum ClipCmd {
    /// Print clipboard text
    Get,
    /// Set clipboard text (`-` reads stdin)
    Set { text: String },
    /// Copy a text file's contents to the clipboard
    FromFile { path: String },
    /// Write clipboard text to a file
    ToFile { path: String },
    /// Empty the clipboard
    Clear,
}

#[derive(Args)]
struct MsgboxArgs {
    text: String,
    #[arg(long, default_value = "ncmd")]
    title: String,
    #[arg(long, value_enum, default_value = "info")]
    icon: misc::Icon,
    #[arg(long, value_enum, default_value = "ok")]
    buttons: misc::Buttons,
    #[arg(long)]
    topmost: bool,
}

#[derive(Args)]
struct ShotArgs {
    /// Output PNG path (omit with --clipboard)
    file: Option<String>,
    /// Copy to clipboard
    #[arg(long, short)]
    clipboard: bool,
    /// Region x y w h
    #[arg(long, num_args = 4, value_names = ["X", "Y", "W", "H"], allow_negative_numbers = true)]
    region: Option<Vec<i32>>,
    /// Monitor index
    #[arg(long, short)]
    monitor: Option<usize>,
    /// Window selector (captures its visible frame)
    #[arg(long, short)]
    window: Option<String>,
    /// Delay before capture (ms)
    #[arg(long, default_value_t = 0)]
    delay: u64,
}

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

/// Does this parse as an ncmd command line? (used to validate hotkey commands)
pub fn check_args(args: &[String]) -> Result<()> {
    Cli::try_parse_from(std::iter::once("ncmd".to_string()).chain(args.iter().cloned()))?;
    Ok(())
}

pub fn run_args(args: &[String], json: bool) -> Result<i32> {
    debug!("nested command: {args:?}");
    let cli = Cli::try_parse_from(std::iter::once("ncmd".to_string()).chain(args.iter().cloned()))?;
    let r = dispatch(cli.cmd, json || cli.json, args);
    match &r {
        Ok(c) => debug!("nested command {args:?} -> exit {c}"),
        Err(e) => error!("nested command {args:?} failed: {e:#}"),
    }
    r
}

/// Commands that only work with an interactive desktop; from SSH they are relayed to the agent.
fn needs_desktop(c: &Cmd) -> bool {
    matches!(
        c,
        Cmd::Win(_)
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

fn dispatch(cmd: Cmd, json: bool, args: &[String]) -> Result<i32> {
    if needs_desktop(&cmd) && !agent::relayed() && std::env::var_os("NCMD_NO_RELAY").is_none() && !agent::has_desktop() {
        return agent::relay(args);
    }
    match cmd {
        Cmd::Install { system, user, no_agent, agent_only } => {
            install::install(system || (!user && util::is_elevated()), no_agent, agent_only)?
        }
        Cmd::Uninstall { agent_only: true } => install::uninstall_agent()?,
        Cmd::Uninstall { agent_only: false } => install::uninstall()?,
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
        Cmd::Update { check, force } => return update::run(check, force),
        Cmd::Root { target } => return ncmd_client::root(target.as_deref()),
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
            AgentCmd::Start => {
                if let (true, st) = agent::status() {
                    println!("{st}");
                    return Ok(0);
                }
                let exe = install::installed_exe().unwrap_or(std::env::current_exe()?);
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
            ClipCmd::Get => print!("{}", misc::clip_get()?),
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

fn main() -> ExitCode {
    // Manifest already declares PMv2; this covers the case where the exe is run without it.
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() {
        help::overview();
        return ExitCode::SUCCESS;
    }
    // `ncmd @gamingpc vol mute`: run on another PC you logged in to
    if let Some(t) = raw[0].strip_prefix('@') {
        log::init(false);
        let r = if raw.len() < 2 { Err(anyhow::anyhow!("ncmd @{t} <command…>")) } else { ncmd_client::run(Some(t), raw[1..].to_vec()) };
        return match r {
            Ok(c) => ExitCode::from(c.clamp(0, 255) as u8),
            Err(e) => {
                eprintln!("ncmd: {e:#}");
                ExitCode::from(1)
            }
        };
    }
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            log::init(false);
            if e.kind() == clap::error::ErrorKind::InvalidSubcommand && help::explain_unknown(&raw) {
                error!("bad arguments {raw:?}: NirCmd command name");
                return ExitCode::from(2);
            }
            if e.use_stderr() {
                error!("bad arguments {raw:?}: {}", e.to_string().lines().next().unwrap_or(""));
            }
            e.exit();
        }
    };
    log::init(cli.verbose);
    debug!("ncmd {} on {}", env!("CARGO_PKG_VERSION"), log::os_version());
    debug!("dpi awareness: {}", util::dpi_awareness());
    let _com = com::Com::init();
    let start = std::time::Instant::now();
    let r = dispatch(cli.cmd, cli.json, &raw);
    let ms = start.elapsed().as_millis();
    match r {
        Ok(code) => {
            info!("{raw:?} -> exit {code} ({ms} ms)");
            ExitCode::from(code.clamp(0, 255) as u8)
        }
        Err(e) => {
            error!("{raw:?} FAILED ({ms} ms): {e:#}");
            eprintln!("ncmd: {e:#}");
            if !log::verbose() {
                eprintln!("      (re-run with -v for a full trace; log: {})", log::path().display());
            }
            ExitCode::from(1)
        }
    }
}
