//! The command line — identical on Windows and Linux. Each platform's dispatch decides what it
//! can run locally; `ncmd @pc …` / `ncmd run …` forward any command untouched.

use clap::{Args, Parser, Subcommand};

use super::types;
use crate::util::Toggle;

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
pub struct Cli {
    /// JSON output for list/query commands
    #[arg(long, global = true)]
    pub json: bool,
    /// Trace every Windows API step to stderr and the log file (or set NCMD_VERBOSE=1)
    #[arg(short, long, global = true)]
    pub verbose: bool,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand)]
pub enum Cmd {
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
        /// Also delete saved logins and settings
        #[arg(long)]
        purge: bool,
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
    /// Run a command on your default PC (`ncmd @<pc> …` for another one): `ncmd run vol mute`
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Send files or folders to another PC: `ncmd send report.pdf photos/ @gamingpc` (lands in its
    /// Downloads; `@gamingpc:Desktop` or `@gamingpc:C:\\temp` for another folder)
    Send {
        /// Files / folders, then the PC as @pc or @pc:folder
        #[arg(required = true, num_args = 2..)]
        items: Vec<String>,
        /// Replace files that already exist there
        #[arg(long)]
        overwrite: bool,
    },
    /// Copy a file or folder from another PC: `ncmd get @gamingpc:Documents/notes.txt` (to this folder)
    Get {
        /// @pc:path (relative paths start in that PC's home folder)
        source: String,
        /// Folder to save in (default: the current one)
        to: Option<String>,
        #[arg(long)]
        overwrite: bool,
    },
    /// Wake a sleeping / off PC over the network (Wake-on-LAN): `ncmd wake gamingpc`
    Wake {
        /// A PC you logged in to, or a MAC address
        target: String,
        /// Then wait until it's up
        #[arg(long)]
        wait: bool,
    },
    /// Workspaces (Linux): list; `ncmd workspace 3` switches; `--move active` sends a window there
    Workspace {
        /// Workspace to switch to (number or name); none = list
        name: Option<String>,
        /// Move this window there instead (selector, e.g. active)
        #[arg(long = "move", value_name = "WINDOW")]
        window: Option<String>,
        /// With --move: go along with the window
        #[arg(long, requires = "window")]
        follow: bool,
    },
    /// Bluetooth on / off / toggle; nothing = show
    Bluetooth {
        #[arg(value_enum)]
        state: Option<Toggle>,
    },
    /// Dark mode on / off / toggle; nothing = show
    DarkMode {
        #[arg(value_enum)]
        state: Option<Toggle>,
    },
    /// Set the desktop wallpaper: `ncmd wallpaper beach.jpg` (no image: show the current one)
    Wallpaper {
        image: Option<String>,
        #[arg(long, value_enum, default_value = "fill")]
        fit: types::Fit,
        /// Only this monitor (index from `ncmd monitor list`)
        #[arg(long, short)]
        monitor: Option<usize>,
    },
    /// Do-not-disturb for notifications (Linux): on / off / toggle; nothing = show
    Dnd {
        #[arg(value_enum)]
        state: Option<Toggle>,
    },
    /// Warmer screen colours (Linux): `ncmd night-light 4000`, `on`, `off`
    NightLight {
        /// Colour temperature in K (6500 = neutral, lower = warmer), on (4000) or off
        value: String,
    },
    /// USB / removable drives (Linux): list, mount, unmount, eject
    #[command(subcommand)]
    Drive(DriveCmd),
    /// Run a command as administrator without a UAC prompt (Windows; needs
    /// `ncmd agent service on --allow-admin`): `ncmd admin reg set HKLM\\… …`
    Admin {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// ncmd's settings: list them, or `ncmd settings auto-elevate on` to change one
    #[command(alias = "setting", alias = "config")]
    Settings {
        /// auto-elevate, agent-autostart, default-pc, shell (Windows)
        name: Option<String>,
        value: Option<String>,
    },
    /// Tab completion for your shell: `ncmd completions bash|zsh|fish|powershell` (prints the script;
    /// `ncmd install` sets it up for bash / zsh / fish on Linux)
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Interactive shell on another PC, like SSH: `ncmd root gamingpc` (or `ncmd @gamingpc root`)
    Root {
        /// PC you logged in to (default: your default PC)
        target: Option<String>,
    },
    /// Update ncmd to the latest release (checksum-verified; Scoop installs: `scoop update ncmd`)
    Update {
        /// Nothing = ncmd itself; `drivers` = drivers, firmware, kernel; `all` = everything
        #[arg(value_enum)]
        what: Option<UpdateWhat>,
        /// Only list what can be updated
        #[arg(long)]
        check: bool,
        /// Reinstall ncmd even if already up to date
        #[arg(long)]
        force: bool,
        /// Install everything listed without asking
        #[arg(long, short)]
        yes: bool,
        /// Pick without asking: --select "1 3-5"
        #[arg(long, conflicts_with = "yes")]
        select: Option<String>,
        /// ncmd itself on every PC you're logged in to first, then on this one (so updating
        /// never cuts you off from them)
        #[arg(long, conflicts_with = "what")]
        everywhere: bool,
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
    /// Unlock the screen: asks for your password every time (never stored); from another PC it's
    /// asked on your side and sent encrypted. Piped input works too: `… | ncmd unlock`
    Unlock,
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
        what: types::Refresh,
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
        icon: types::Icon,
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
        sys: Option<types::SysSound>,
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
pub enum RemoteCmd {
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
pub enum AgentCmd {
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
        state: Option<crate::util::OnOff>,
    },
    /// Is an agent reachable from here?
    Status,
    /// Stop your agent
    Stop,
    /// Start the agent now (it normally starts at logon)
    Start,
    /// Restart the agent (e.g. on a new version)
    Restart {
        /// Wait this many seconds first
        #[arg(long, default_value_t = 0)]
        delay: u64,
    },
    /// Windows: the ncmd service (SYSTEM) for `ncmd unlock` and `ncmd admin`: on / off; nothing = show.
    /// Needs an elevated terminal.
    Service {
        #[arg(value_enum)]
        state: Option<crate::util::OnOff>,
        /// Also let `ncmd admin <command>` run commands elevated without a prompt
        #[arg(long)]
        allow_admin: bool,
    },
    /// (internal) after an update: bring the service and the all-users copy to this version (elevated)
    #[command(hide = true)]
    Refresh,
    /// (internal) the service process, started by Windows
    #[command(hide = true)]
    ServiceRun,
    /// (internal) types on the sign-in screen for `ncmd unlock`
    #[command(hide = true)]
    UnlockHelper,
}

// ------------------------------------------------------------------ reg / ini / service / shortcut

#[derive(Subcommand)]
pub enum RegCmd {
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
        kind: types::RegType,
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
pub enum IniCmd {
    /// Print a value: `ncmd ini get settings.ini General Theme` (exit 1 if missing)
    Get { file: String, section: String, key: String },
    /// Set a value (creates file / section as needed)
    Set { file: String, section: String, key: String, value: String },
    /// Delete a key, or the whole section if no key is given
    #[command(alias = "delete")]
    Del { file: String, section: String, key: Option<String> },
}

#[derive(Subcommand)]
pub enum ServiceCmd {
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
        kind: types::Startup,
    },
}

#[derive(Args)]
pub struct ShortcutArgs {
    /// Program, file, folder or URL (omit with --ncmd)
    #[arg(required_unless_present = "ncmd")]
    pub target: Option<String>,
    /// desktop (default), startmenu, startup, a folder, or a full path ending in .lnk
    #[arg(default_value = "desktop")]
    pub location: String,
    /// Shortcut name (default: the target's name)
    #[arg(long, short)]
    pub name: Option<String>,
    /// Make the shortcut run an ncmd command, e.g. --ncmd "vol mute" (no console window flashes);
    /// then the first argument is the location
    #[arg(long)]
    pub ncmd: Option<String>,
    /// Arguments for the target
    #[arg(long, allow_hyphen_values = true)]
    pub args: Option<String>,
    /// Icon file, optionally with index: shell32.dll,4
    #[arg(long)]
    pub icon: Option<String>,
    /// Working directory (default: the target's folder)
    #[arg(long)]
    pub workdir: Option<String>,
    /// Global hotkey (desktop / start menu shortcuts): ctrl+alt+m
    #[arg(long)]
    pub hotkey: Option<String>,
    #[arg(long, value_enum, default_value = "normal")]
    pub show: types::Show,
    /// Tooltip text
    #[arg(long)]
    pub description: Option<String>,
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum OpenClose {
    #[value(alias = "eject")]
    Open,
    Close,
}

#[derive(Subcommand)]
pub enum FileCmd {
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
pub enum ImageCmd {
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
pub enum HotkeyCmd {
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
pub enum MediaCmd {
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
pub struct MediaApp {
    /// Only this app (part of its name: spotify, chrome, firefox, vlc …)
    #[arg(long, short)]
    pub app: Option<String>,
}

// ------------------------------------------------------------------ vol

#[derive(Args)]
pub struct Dev {
    /// Device name substring or id (default: current default device)
    #[arg(long, short)]
    pub device: Option<String>,
    /// Operate on the recording (microphone) side
    #[arg(long, short)]
    pub mic: bool,
}

#[derive(Subcommand)]
pub enum VolCmd {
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
pub enum Role {
    Console,
    Multimedia,
    Communications,
}

// ------------------------------------------------------------------ win

#[derive(Args, Clone)]
pub struct Target {
    /// Window selector (see --help footer)
    pub target: String,
    /// Apply to every matching window, not just the topmost
    #[arg(long, short)]
    pub all: bool,
}

#[derive(Subcommand)]
pub enum WinCmd {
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
    /// Floating (free-moving) instead of tiled: on/off/toggle (Linux tiling desktops)
    Float {
        #[command(flatten)]
        t: Target,
        #[arg(value_enum, default_value = "toggle")]
        state: Toggle,
    },
    /// Show on every workspace: on/off/toggle (Linux)
    Pin {
        #[command(flatten)]
        t: Target,
        #[arg(value_enum, default_value = "toggle")]
        state: Toggle,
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
pub enum ProcCmd {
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
        level: types::Priority,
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
pub struct ExecArgs {
    /// Window state
    #[arg(long, value_enum, default_value = "normal")]
    pub show: types::Show,
    /// Run elevated (UAC prompt)
    #[arg(long)]
    pub elevate: bool,
    /// Wait for exit and return its exit code
    #[arg(long)]
    pub wait: bool,
    /// Working directory
    #[arg(long)]
    pub cwd: Option<String>,
    /// Run as another user (replaces runas): PC\\name, name@domain or name
    #[arg(long = "as", value_name = "USER", conflicts_with = "elevate")]
    pub as_user: Option<String>,
    /// Password for --as (asked for if missing)
    #[arg(long, requires = "as_user")]
    pub password: Option<String>,
    pub program: String,
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

// ------------------------------------------------------------------ display / power

#[derive(Subcommand)]
pub enum MonitorCmd {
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
pub enum BrightnessCmd {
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
pub struct SetDisplayArgs {
    /// e.g. 2560x1440 (optional if only changing refresh)
    pub resolution: Option<String>,
    #[arg(long)]
    pub hz: Option<u32>,
    #[arg(long)]
    pub bits: Option<u32>,
    /// Monitor index from `ncmd monitor list` (default primary)
    #[arg(long, short)]
    pub monitor: Option<usize>,
    /// Don't persist to registry
    #[arg(long)]
    pub temp: bool,
}

#[derive(Args)]
pub struct ExitArgs {
    /// Force-close apps (may lose unsaved work)
    #[arg(long)]
    pub force: bool,
    /// Delay in seconds (shows the Windows countdown; cancel with abort-shutdown)
    #[arg(long, default_value_t = 0)]
    pub delay: u32,
    #[arg(long)]
    pub message: Option<String>,
}

// ------------------------------------------------------------------ input

#[derive(Args)]
pub struct KeyArgs {
    /// One or more combos pressed in sequence
    #[arg(required = true)]
    pub combos: Vec<String>,
    /// Only press down
    #[arg(long, conflicts_with = "up")]
    pub down: bool,
    /// Only release
    #[arg(long)]
    pub up: bool,
    /// Hold duration (ms)
    #[arg(long, default_value_t = 0)]
    pub hold: u64,
    /// Repeat the whole sequence N times
    #[arg(long, default_value_t = 1)]
    pub repeat: u32,
    /// Delay between combos (ms)
    #[arg(long, default_value_t = 30)]
    pub delay: u64,
}

#[derive(Subcommand)]
pub enum MouseCmd {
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
        button: types::Button,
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
        button: types::Button,
    },
    /// Release a button
    Up {
        #[arg(value_enum, default_value = "left")]
        button: types::Button,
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
        button: types::Button,
        #[arg(long, default_value_t = 200)]
        duration: u64,
    },
}

// ------------------------------------------------------------------ misc

#[derive(Subcommand)]
pub enum LogCmd {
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

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum UpdateWhat {
    /// Drivers and firmware: GPU (NVIDIA / AMD from the makers), chipset, kernel, Windows Update drivers
    #[value(alias = "driver", alias = "dri")]
    Drivers,
    /// Everything: system packages / Windows Update, apps, firmware, ncmd
    All,
}

#[derive(Subcommand)]
pub enum DriveCmd {
    /// Removable drives and where they're mounted
    #[command(alias = "ls")]
    List,
    /// Mount (no name: the only one plugged in)
    Mount { name: Option<String> },
    /// Unmount
    #[command(alias = "umount")]
    Unmount { name: Option<String> },
    /// Unmount everything on it and power it off: safe to pull out
    Eject { name: Option<String> },
}

#[derive(Subcommand)]
pub enum ClipCmd {
    /// Print clipboard text; `clip get @pc` copies that PC's clipboard into this one
    Get {
        /// Another PC (@pc)
        from: Option<String>,
    },
    /// Put this PC's clipboard text on another PC: `ncmd clip send @gamingpc`
    Send { to: String },
    /// Keep the clipboard in sync with another PC, both ways: `ncmd clip sync @gamingpc on`
    /// (no arguments: list)
    Sync {
        pc: Option<String>,
        #[arg(value_enum)]
        state: Option<crate::util::OnOff>,
    },
    /// (internal) print each new clipboard text as a JSON line
    #[command(hide = true)]
    Watch,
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
pub struct MsgboxArgs {
    pub text: String,
    #[arg(long, default_value = "ncmd")]
    pub title: String,
    #[arg(long, value_enum, default_value = "info")]
    pub icon: types::Icon,
    #[arg(long, value_enum, default_value = "ok")]
    pub buttons: types::Buttons,
    #[arg(long)]
    pub topmost: bool,
}

#[derive(Args)]
pub struct ShotArgs {
    /// Output PNG path (omit with --clipboard)
    pub file: Option<String>,
    /// Copy to clipboard
    #[arg(long, short)]
    pub clipboard: bool,
    /// Region x y w h
    #[arg(long, num_args = 4, value_names = ["X", "Y", "W", "H"], allow_negative_numbers = true)]
    pub region: Option<Vec<i32>>,
    /// Monitor index
    #[arg(long, short)]
    pub monitor: Option<usize>,
    /// Window selector (captures its visible frame)
    #[arg(long, short)]
    pub window: Option<String>,
    /// Delay before capture (ms)
    #[arg(long, default_value_t = 0)]
    pub delay: u64,
}

