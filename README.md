# ncmd — a modern NirCmd replacement (Rust)

A single static `ncmd.exe` (~1.3 MB, no runtime deps) for Windows 10/11 that covers NirCmd's
day-to-day commands and fixes the ones that stopped working well on modern Windows — and the same
`ncmd` for **Linux** (Wayland: Hyprland, niri, sway; X11), with the same commands where Linux has
an equivalent. Any PC can control any other over the LAN, Windows or Linux, without SSH:
`ncmd @gamingpc vol mute`.

## What it fixes vs NirCmd

| Problem in NirCmd | ncmd |
|---|---|
| Coordinates wrong on high-DPI / mixed-DPI setups | Per-monitor-v2 DPI aware (manifest + runtime), all coordinates are physical pixels |
| `win activate` often only flashes the taskbar | Foreground-lock workarounds (input attach + synthetic Alt, dismisses an open Start/Search flyout, Alt-Tab style switch); exits 1 if Windows still refuses |
| `win move/setsize` off by ~7 px (invisible Win10/11 borders) | Positions the *visible* frame using DWM extended frame bounds |
| `win …` hits invisible UWP "ghost" windows | Cloaked windows are skipped |
| Volume uses the legacy 0–65535 mixer scale | Core Audio, percent, any device, mic side too |
| `setappvolume` only on the default device | Sessions on **all** active devices; match by exe name or pid |
| `setdefaultsounddevice` flaky | Same IPolicyConfig API the Sound control panel uses, all three roles |
| `setbrightness` does nothing on desktop monitors | WMI for laptop panels **and DDC/CI** for external monitors |
| `monitor off` hangs or turns back on at once | Async broadcast + delay so the key-up of the triggering key doesn't wake it |
| `standby` hibernates, or does nothing on Modern Standby laptops | Correct `SetSuspendState` call; S0ix machines enter standby through display-off |
| Clipboard silently fails when another app holds it | Retries |
| `sendkeypress` limited / layout-dependent | Named keys, media keys, F1–F24, and `type` sends any Unicode (emoji, CJK) |

## Install
With [Scoop](https://scoop.sh):
```
scoop bucket add ncmd https://github.com/Trlydev/ncmd
scoop install ncmd          # or, for use over SSH (system PATH):  scoop install -g ncmd   (as admin)
```
Or download `ncmd.exe` (`ncmd-arm64.exe` on ARM PCs) from the releases and let it install itself. ncmd isn't code-signed yet,
so **double-clicking** a browser-downloaded copy shows "Windows protected your PC" (click
*More info → Run anyway*). Running it from a terminal doesn't, and neither does Scoop. To clear
the flag once: `Unblock-File .\ncmd.exe`.
```
ncmd install        # copies ncmd, adds it to PATH, starts the desktop agent at logon
ncmd uninstall      # removes all of that again
```
No prompts. From a normal terminal it installs just for you (`%LOCALAPPDATA%\Programs\ncmd`, user
PATH, no admin needed). From an elevated terminal — or over SSH as an admin, which is already
elevated — it installs for all users (`Program Files`, system PATH). SSH sessions only see the
system PATH, so use the elevated install if you want `ncmd` over SSH.

### Using ncmd over SSH
An SSH session has no desktop, so commands like `win`, `key`, `mouse`, `clip`, `screenshot`,
`msgbox` or `exec` can't work there directly. `ncmd install` starts a small **agent** in your desktop
session at every logon; when ncmd notices it has no desktop, it finds your logged-in session by
itself and hands the command to the agent, which runs it and sends back output and exit code
(~30 ms; ~12 ms when run directly). Commands that don't need the desktop (`vol`, `proc`, `shutdown` …) run directly.
* Only your own account can talk to your agent (pipe ACL + the client checks the agent's owner).
* `ncmd agent status` / `agent start` / `agent stop`; `NCMD_NO_RELAY=1` disables relaying.
* Updating over SSH (`ncmd install` with a newer exe) restarts the agent with the new version.

## On Linux
Download `ncmd-linux-x86_64` (or `ncmd-linux-aarch64`) from the releases, then let it install itself:
```
chmod +x ncmd-linux-x86_64 && ./ncmd-linux-x86_64 install     # -> ~/.local/bin/ncmd, starts the agent
ncmd update                       # later: latest release, checksum-verified
```
Commands run on the Linux PC itself: `ncmd vol mute`, `ncmd win list`, `ncmd media next`,
`ncmd screenshot shot.png` … `ncmd help` shows what works here; commands that only exist on Windows
(`reg`, `screensaver`, `win click-button` …) are listed at the bottom, in the form that runs them on
a Windows PC (`ncmd @<pc> reg …`). Typing one on Linux says the same instead of "unknown command".

| Area | How | Needs |
|---|---|---|
| Audio, per-app volume | PipeWire / PulseAudio (`pactl`) | `pipewire-pulse` or PulseAudio |
| Media | MPRIS (any player that shows in your media widget) | |
| Windows | Hyprland, niri, sway IPC; X11 via EWMH | X11: `wmctrl`, `xdotool`. GNOME/KDE Wayland don't let other programs move windows |
| Keyboard, mouse | the kernel's virtual input device (works everywhere, lock screens included) | `/dev/uinput` access (the error message shows the one-time udev rule); `wtype` for non-ASCII text |
| Clipboard, screenshots | `wl-clipboard` / `grim` on Wayland, `xclip` / `maim` on X11 | |
| Brightness, monitor input | DDC/CI over `/dev/i2c-*`; laptop panels through logind | `i2c` group + `i2c-dev` module for external monitors |
| Power, lock | systemd / logind | |
| `ncmd unlock` | checks your password with PAM, then unlocks (logind, or types it into hyprlock / swaylock …), on any keyboard layout | asks for the password **every time**; never stored |
| Workspaces, `win float` / `win pin` | Hyprland, niri, sway IPC; X11 via EWMH | `win float` is the one Linux-only command (Windows has no tiling) |
| `dnd`, `night-light`, `drive` | mako / swaync / dunst / GNOME; hyprsunset / wlsunset / xrandr; udisks | |
| Hotkeys | Hyprland / sway key binds; elsewhere the agent watches the keyboard | the latter: `input` group |
| Dialogs, notifications, speech | `zenity`/`kdialog`, freedesktop notifications, `spd-say`/`espeak-ng` | |

The **agent** (`ncmd agent status`) runs in your desktop session: commands from SSH or another PC
that need the desktop go through it. `ncmd install` adds an autostart entry; Hyprland, sway and niri
don't read those, so it prints the one line to add to their config. From SSH, `ncmd agent start`
starts it inside the running desktop session (through Hyprland / niri / sway).

## Control other PCs (no SSH)
Windows ↔ Windows, Windows ↔ Linux and Linux ↔ Linux all work the same way. On the PC to be
controlled, once (on Windows from an elevated terminal, or over SSH as an admin, so it can add the
firewall rule; nothing pops up):
```
ncmd remote on --password <something>     # and/or: ncmd remote key   (prints a shared key)
```
On the PC you control it from:
```
ncmd discover                     # finds PCs with remote control on
ncmd login gamingpc               # asks for the password once (or: --key ncmd-…)
ncmd run vol mute                 # runs on your default PC
ncmd @gamingpc win list           # or on a specific one
ncmd @gamingpc shell "Get-Process | select -first 5"    # any shell command, output comes back
ncmd root                         # interactive shell on the PC, like SSH (`exit` leaves)
ncmd @linuxbox unlock             # asks for the password here, sends it encrypted
ncmd send report.pdf photos @gamingpc     # files / folders -> its Downloads (@gamingpc:Desktop …)
ncmd get @gamingpc:Documents/notes.txt    # and back, to this folder
ncmd @all vol mute                # every PC you're logged in to at once
ncmd wake gamingpc --wait         # Wake-on-LAN (needs it enabled in the PC's BIOS / network card)
ncmd clip send @gamingpc          # your clipboard there; `clip get @gamingpc` the other way
ncmd clip sync @gamingpc on       # keep clipboards in sync, both ways (text)
```
The command isn't checked on your side: the other PC decides what it means, so a Linux PC can
run Windows-only commands on a Windows PC and the other way round.
* Anyone on your LAN **who knows the password or key** can send commands. The password is never
  sent over the network and everything is encrypted (ChaCha20-Poly1305 with per-connection keys),
  so someone listening on the Wi-Fi can't read commands, clipboard text or output.
* Clients store a derived key in `hosts.json` (`~/.config/ncmd/` or `%APPDATA%\ncmd\`, readable only
  by you), not the password. A Linux PC's own remote settings are in `~/.config/ncmd/remote.json` (mode 0600).
* 5 wrong logins lock that computer out for a minute. The firewall rule only admits the local subnet.
* `ncmd remote status` / `remote off` / `remote password` / `remote key --clear`.
* If `ncmd discover` finds nothing but the PC is on: a firewall on the Linux side may drop the
  replies (`sudo ufw allow 47801/udp`), or log in by address: `ncmd login 192.168.1.50`. On a Linux
  PC with ufw or firewalld active, `ncmd remote on` prints the rule to add (ncmd doesn't use sudo).
* `ncmd root` runs your shell in a real pseudo-terminal (Windows: ConPTY; Linux: your login shell)
  with colours, arrow keys, tab completion, Ctrl+C and resizing. It runs as the logged-in user.
* `ncmd update` (Windows: for a downloaded / `ncmd install`ed copy; Scoop installs use
  `scoop update ncmd`).
* `ncmd shell` uses your default shell (Windows: PowerShell 7, falls back to Windows PowerShell 5.1
  with a warning, then cmd.exe; `ncmd shell --set-default cmd` changes it. Linux: `$SHELL`).
* Global flags go along: `ncmd -v run …` traces on the other PC; `ncmd --json @pc …`.

### The ncmd service (Windows, optional)
Windows' sign-in screen only takes input from a SYSTEM service, so unlocking needs one. From an
elevated terminal, once:
```
ncmd agent service on                  # ncmd unlock + sign-in while nobody is signed in
ncmd agent service on --allow-admin    # also: ncmd admin <command> = run as administrator, no UAC prompt
```
* `ncmd unlock` asks for your password **every time** (on the PC you type on) and never stores it.
  The service checks it with Windows first (a wrong one never reaches the screen; 5 wrong tries lock
  it for a minute), then types it on the sign-in screen. A Windows Hello PIN works too.
* While nobody is signed in, other PCs still reach it (same name, password, key), but only for
  `unlock` (signs you in) and `shutdown` / `reboot` / `sleep` / `hibernate`.
* `ncmd admin …` only works after `--allow-admin`, and only for administrator accounts: anything
  running as you could then get admin rights without a prompt, so it's off by default.
* It runs from its own copy in Program Files (only admins can replace it); `ncmd agent service off`
  removes it; `ncmd install` / `update` (elevated) keep it current.

## Updates: ncmd, drivers, everything
```
ncmd update                 # ncmd itself (Scoop installs: hands over to `scoop update ncmd`)
ncmd update drivers         # drivers and firmware only
ncmd update all             # everything
```
`drivers` and `all` show a numbered list; type `1 2`, `1-3`, `0` for all, Enter for none
(`--yes` takes everything, `--select "1 3"` picks without asking, `--check` only lists, `--json`).
`ncmd @all update all --yes` updates every PC you're logged in to.

**Updating never cuts you off.** Every release talks to the previous ones (CI checks this build
against the last release in both directions, and ARM64 against x86-64, before anything ships).
`ncmd update --everywhere` updates the PCs you control first, then this one; plain `ncmd update`
lists PCs still on an older ncmd, and `ncmd hosts` shows each PC's version. If a PC ever does run
an incompatible ncmd, the error names it and its version and says which side to update.

| | `update drivers` | `update all` |
|---|---|---|
| Windows | the makers' newest drivers (NVIDIA Game Ready, AMD Software, AMD chipset, Intel graphics / Wi-Fi / Bluetooth / LAN / NPU) + Windows Update's driver and firmware updates (network, audio, storage, BIOS …) | all of that + the rest of Windows Update + winget and Scoop apps + ncmd |
| Linux | kernel, firmware, CPU microcode, Mesa / Vulkan / NVIDIA / Xorg, device firmware (fwupd) | all system packages (pacman, apt, dnf, zypper) + Flatpak + firmware + ncmd |

* Windows installs updates only from a local admin terminal or as SYSTEM: with the ncmd service
  (`ncmd agent service on`) it works from a normal terminal, over SSH and from other PCs.
* NVIDIA: the newest Game Ready driver for your card (workstation cards: their own branch); AMD: the
  newest AMD Software (Adrenalin) for Radeon GPUs and iGPUs, and AMD's chipset package on AMD
  boards. Downloaded from nvidia.com / amd.com, only run with the maker's valid signature, and
  installed silently; ncmd then reports the version Windows really has.
* Intel graphics, Wi-Fi, Bluetooth, LAN and NPU: found through the list Intel's own assistant uses.
  Downloaded from intel.com, checked (Intel's signature; LAN: Intel's checksum) and installed
  silently, without restarting the PC. Wi-Fi and LAN go last, as the connection drops for a moment.
  The rare package of another kind is downloaded and verified, and you start it.
* If a maker can't be asked, Windows Update's driver is offered instead; if it could, Windows
  Update's older copy of the same graphics driver is left out. A source that can't be reached is
  named, never counted as "up to date".
* Arch: a partial upgrade can break the system, so picking any pacman update upgrades all packages
  (`checkupdates` from pacman-contrib lists them safely). Package managers ask for the sudo password
  in your terminal.

## Settings
```
ncmd settings                       # what there is, and what it's set to
ncmd settings auto-elevate on       # commands that need admin rights get them by themselves
```
With `auto-elevate`, a command refused for lack of rights (`reg set HKLM\…`, `service stop …`,
`proc kill …`, `file time …`) runs again with them: on Windows through `ncmd admin`, so it needs
`ncmd agent service on --allow-admin` once; on Linux with sudo. Off by default. Also there:
`agent-autostart`, `default-pc` and, on Windows, `shell`.

## Tab completion
`ncmd install` sets it up for bash, zsh and fish on Linux. Otherwise:
```
ncmd completions bash > ~/.local/share/bash-completion/completions/ncmd
ncmd completions powershell | Out-String | Invoke-Expression     # put this line in $PROFILE
```

## Getting help
```
ncmd                       # one-screen overview with examples, grouped by topic
ncmd help win              # every option of a command, plus examples
ncmd help brightness       # search by keyword
ncmd help setsysvolume     # "what do I use instead of this NirCmd command?"
```
Typing a NirCmd command by mistake (`ncmd setsysvolume 32768`) prints the ncmd equivalent.

## Command map

| NirCmd | ncmd |
|---|---|
| `setsysvolume 32768` | `ncmd vol set 50` |
| `changesysvolume 2000` | `ncmd vol change 3` / `ncmd vol change -3` |
| `mutesysvolume 2` | `ncmd vol mute` (toggle) / `on` / `off` |
| `mutesysvolume 1 microphone` | `ncmd vol mute on --mic` |
| `setappvolume spotify.exe 0.4` | `ncmd vol app spotify 40` |
| `muteappvolume discord.exe 2` | `ncmd vol app-mute discord` |
| `setdefaultsounddevice "Headphones"` | `ncmd vol default headphones` |
| — | `ncmd vol devices`, `ncmd vol apps`, `ncmd vol get` |
| `win activate title "X"` | `ncmd win activate X` (title substring) |
| `win close class "Notepad"` | `ncmd win close class:Notepad` |
| `win min process chrome.exe` | `ncmd win min process:chrome --all` |
| `win settopmost …` | `ncmd win top active on` |
| `win trans … 200` | `ncmd win opacity active 80` (percent) |
| `win setsize … x y w h` | `ncmd win set-pos active 0 0 1280 720` |
| `win center …` | `ncmd win center active` |
| `win settext …` | `ncmd win set-title active "New title"` |
| — | `ncmd win list`, `win info`, `win exists`, `win wait`, `win flash`, selector `cursor` |
| `killprocess chrome.exe` | `ncmd proc kill chrome` (`--tree` for children) |
| `closeprocess notepad.exe` | `ncmd proc close notepad` |
| `setprocesspriority obs.exe high` | `ncmd proc priority obs high` |
| `exec hide cmd /c …` | `ncmd exec --show hidden cmd /c …` |
| `elevate regedit` | `ncmd exec --elevate regedit` |
| — | `ncmd exec --wait …` (returns exit code), `proc exists`, `proc wait-close` |
| `monitor off` / `on` / `low` | `ncmd monitor off` / `on` / `low` |
| `setbrightness 50` | `ncmd brightness set 50` (`change -10`, `get`, `-m <index>`) |
| `setdisplay 1920 1080 32 144` | `ncmd set-display 1920x1080 --hz 144` (`-m 1`, `--temp`) |
| — | `ncmd monitor list`, `ncmd monitor modes` |
| `lockws` | `ncmd lock` / `ncmd unlock` (Windows: with the ncmd service) |
| `standby` / `hibernate` | `ncmd sleep` / `ncmd hibernate` |
| `exitwin poweroff` / `reboot` / `logoff` | `ncmd shutdown` / `reboot` / `logoff` (`--force`, `--delay 60 --message …`) |
| `abortshutdown` | `ncmd abort-shutdown` |
| `screensaver` | `ncmd screensaver` |
| — | `ncmd keep-awake 3600 --display` |
| `sendkeypress ctrl+shift+esc` | `ncmd key ctrl+shift+esc` |
| `sendkey 0xAF press` | `ncmd key volup --repeat 5` |
| — | `ncmd type "héllo 👋"` |
| `setcursor 100 200` | `ncmd mouse move 100 200` |
| `movecursor 10 0` | `ncmd mouse move-by 10 0` |
| `sendmouse right click` | `ncmd mouse click right` (`--double`, `--at X Y --restore`) |
| `sendmouse wheel 120` | `ncmd mouse scroll 1` (`hscroll`, fractions OK) |
| — | `ncmd mouse drag x1 y1 x2 y2`, `mouse down/up`, `mouse pos` |
| `clipboard set "x"` | `ncmd clip set "x"` (`-` = stdin) |
| `clipboard readfile f.txt` / `writefile` | `ncmd clip from-file f.txt` / `ncmd clip to-file f.txt` |
| `clipboard clear` | `ncmd clip clear` |
| `speak text "hi"` | `ncmd speak "hi" --rate 2` |
| `infobox "msg" "title"` | `ncmd msgbox "msg" --title title` |
| `qbox "Sure?" "Q" exitwin poweroff` | `ncmd confirm "Sure?" -- shutdown` |
| `trayballoon "T" "text" …` | `ncmd notify "T" "text"` (native toast on 10/11) |
| `beep 750 300` / `stdbeep` | `ncmd beep 750 300` / `ncmd beep --sys warning` |
| `savescreenshot f.png` | `ncmd screenshot f.png` (`--monitor 1`, `--window active`, `--region x y w h`, `--clipboard`) |
| — | `ncmd get-pixel [x y]` |
| `emptybin` | `ncmd empty-bin` |
| `mediaplay 5000 song.mp3` | `ncmd play song.mp3 --for 5000` (`--volume`, `--loop`, `--background`) |
| `regsetval dword "HKCU\X" "N" 5` | `ncmd reg set HKCU\X N 5 --type dword` |
| `regdelval` / `regdelkey` | `ncmd reg del <key> <value>` / `ncmd reg del <key> --tree` |
| `regedit "HKLM\SOFTWARE"` | `ncmd reg open HKLM\SOFTWARE` |
| — | `ncmd reg get`, `reg list`, `reg exists` |
| `inisetval` / `inidelval` / `inidelsec` | `ncmd ini set` / `ini del <file> <section> <key>` / `ini del <file> <section>` |
| `service restart spooler` | `ncmd service restart spooler` (name or display name; waits until done) |
| `service auto spooler` | `ncmd service startup spooler auto` (`delayed`, `manual`, `disabled`) |
| `shortcut` / `urlshortcut` | `ncmd shortcut notepad.exe desktop` / `ncmd shortcut https://… desktop` |
| `cmdshortcut` / `cmdshortcutkey` | `ncmd shortcut --ncmd "vol mute" desktop --hotkey ctrl+alt+m` |
| `moverecyclebin file` | `ncmd recycle file` |
| `suspendprocess` / `resumeprocess` | `ncmd proc suspend game` / `ncmd proc resume game` |
| `setprocessaffinity game 0 1` | `ncmd proc affinity game 0-1` |
| `sysrefresh` / `shellrefresh` | `ncmd refresh` (`env`, `policy`, `intl`, `shell`) |
| `setfiletime` / `setfilefoldertime` | `ncmd file time <path> --modified "2026-12-16 15:30"` (`--created`, `--accessed`, `--all now`) |
| `clonefiletime` | `ncmd file time copy.txt --from original.txt` |
| `convertimage` / `convertimages` | `ncmd image convert a.png b.jpg` (`--width`, `--quality`) / `ncmd image convert *.png --to jpg` |
| `dlg` / `dlgany` | `ncmd win click-button "Save changes" "Don't save"` |
| `win togglehide` / `win setclientsize` | `ncmd win toggle-hide …` / `ncmd win client-size … 1280 720` |
| `win sendmsg` / `win postmsg` | `ncmd win send-msg active close` / `win post-msg` |
| `runas` | `ncmd exec --as otheruser program` |
| `screensavertimeout 600` | `ncmd screensaver --timeout 600` (`--off`, `--on`) |
| `cdrom open` | `ncmd cdrom open` / `close` |
| — | `ncmd shell "<command>"` — run a shell command, see the output (also from Linux) |
| — | `ncmd hotkey add ctrl+alt+m vol mute` — global hotkeys for any ncmd command (`hotkey list/remove`) |
| — | `ncmd media next` / `pause` / `toggle` / `info` (`--app spotify`) — whatever is playing |
| — | `ncmd monitor input hdmi1` — switch monitor input over DDC/CI (no argument = show) |
| — | `ncmd agent autostart off` — don't start the agent at logon |
| — | `ncmd dark-mode toggle`, `ncmd wallpaper beach.jpg` (`--fit`, `-m 1`), `ncmd bluetooth off` |
| — | `ncmd admin <command>` — as administrator without a prompt (Windows, opt-in service) |
| — | `ncmd workspace` (virtual desktops: list, `workspace 2`, `--move active`), `ncmd win pin active on` (all desktops; switching / moving / pinning need Windows 11 24H2+) |
| — | `ncmd dnd on` (Do not disturb), `ncmd night-light 4000` (a warm colour ramp like f.lux; Windows limits how warm), `ncmd drive list / eject` (USB; `mount` / `unmount` = drive letter, elevated) |
| `wait 500` | `ncmd wait 500` |
| `script file.ncl` | `ncmd script file.txt` |
| `loop 5 1000 …` | `ncmd repeat 5 --interval 1000 -- key volup` |

### Window selectors
`active`, `cursor` (window under the mouse), `title:<substr>`, `exact:<full title>`, `class:<name>`,
`process:<exe>`, `pid:<n>`, `hwnd:<0x..>`. A bare string is a case-insensitive title substring.
Commands act on the topmost match; add `--all` for every match.

### Scripting
* `--json` on any list/query command (`vol devices`, `vol apps`, `win list`, `proc list`, `monitor list`, `brightness get`, …).
* Exit codes: `msgbox` returns the button id (1 OK, 2 Cancel, 6 Yes, 7 No); `win exists`, `proc exists`,
  `win wait --timeout`, `proc wait-close --timeout` return 0/1; `exec --wait` returns the child's code.
* `script` files: one command per line, `#` comments, optional leading `ncmd`.

## Logging (for testing / bug reports)
Every run appends to `%LOCALAPPDATA%\ncmd\ncmd.log` (Linux: `~/.local/state/ncmd/ncmd.log`; rotates at 1 MB to `ncmd.log.1`):
```
2026-12-11 22:41:07.123 INFO  [4120] ["vol", "set", "30"] -> exit 0 (14 ms)
2026-12-11 22:41:09.877 ERROR [5532] ["vol", "default", "headphones"] FAILED (9 ms): SetDefaultEndpoint(role 0) failed: ...
```
Add `-v` (or set `NCMD_VERBOSE=1`) to also trace every Windows API step, to the console **and** the log:
```
ncmd -v vol default headphones
[debug] audio: candidate 'Speakers (Realtek)' id={0.0.0.00000000}.{...}
[debug] audio: matched 'Headphones (USB)' for query 'headphones'
[debug] audio: SetDefaultEndpoint(role 0) -> HRESULT(0x00000000)
```
| Command | |
|---|---|
| `ncmd log show [-n 200]` | last N log lines, so you can paste them |
| `ncmd log path` / `log open` / `log clear` | |
| `ncmd diag` | OS build, DPI mode, monitors, brightness sources, audio devices, Modern Standby. Put this at the top of a bug report |

`NCMD_LOG_FILE=<path>` redirects the log; `NCMD_NO_LOG=1` turns it off. Panics are logged too.
Bad arguments are logged as errors, so typos from hotkey tools (AutoHotkey, etc.) show up as well.

## Notes / caveats
* Keyboard/mouse input can't reach elevated windows unless `ncmd` itself runs elevated (UIPI).
  The error message says so.
* DDC/CI brightness needs DDC/CI enabled in the monitor's OSD; some monitors are slow (~100 ms per call).
* `vol default` and `vol app` use undocumented-but-stable Windows APIs (same as EarTrumpet, SoundSwitch, NirCmd).
* `vol app …` only sees apps that have opened an audio stream.

## Code layout
```
src/main.rs     entry point; `@pc` / `run` forwarding
src/cli/        the command line (shared by both OSes), help
src/common/     logging, utilities, agent wire format, LAN remote control server (both OSes)
src/win/        Windows: agent (relay, ConPTY, install), devices, desktop, system, dispatch
src/linux/      Linux: agent (relay, pty, hotkeys), audio, wm (Hyprland/niri/sway/X11), input,
                ddc, desktop, files, power, process, service, setup, dispatch (mod.rs)
crates/proto/   LAN protocol (discovery, X25519 + ChaCha20-Poly1305 channel)
crates/client/  the client side: discover, login, @pc, root (both OSes)
vm/             Windows and Arch Linux test VMs and their smoke tests
```

## Releasing
`scripts/release.sh 1.0.5` (`DRY_RUN=1` to try it): checks the git identity and state, sets the
version everywhere, commits, tags and pushes. The release
workflow builds `ncmd.exe`, `ncmd-arm64.exe`, `ncmd-linux-x86_64` and `ncmd-linux-aarch64` (with
`.sha256` files), attaches them to a GitHub release and updates `bucket/ncmd.json` (Scoop, x64 + arm64).
CI (`.github/workflows/ci.yml`) runs the unit tests on Linux and Windows and builds every target on
each push.

## Building
On Windows (MSVC or GNU toolchain):
```
cargo build --release
```
Cross-compiling from Linux (CachyOS/Arch):
```
sudo pacman -S mingw-w64-gcc
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```
(`cargo zigbuild --target x86_64-pc-windows-gnu` also works without mingw.)

The Linux build: `cargo build --release --target x86_64-unknown-linux-gnu`.

## Testing
* **Unit tests** (parsers etc.) run on Linux under Wine: `cargo test` (`.cargo/config.toml` sets the
  Windows target and `runner = "wine"`).
* **Real Windows**: a libvirt VM driven by [`vm/vm.sh`](vm/vm.sh). One-time setup: `vm/vm.sh setup-iso`,
  then run `D:\SETUP.cmd` in the VM (installs OpenSSH, creates the local admin `ncmd` with auto-logon,
  disables sleep/lock/auto-updates). Put `NCMD_VM_USER=ncmd` in `vm/.env`.
  ```
  vm/vm.sh deploy                 # build release + copy to C:\ncmd
  vm/vm.sh run vol get            # over SSH (no desktop): audio, registry, services, power …
  vm/vm.sh ui  win list           # inside the logged-in desktop session (window, input, clipboard …)
  vm/vm.sh uie key win+r          # same, elevated
  vm/vm.sh shot                   # screenshot of the VM display -> target/vm/screen.png
  vm/vm.sh revert ready           # back to the clean, logged-in snapshot (agent installed) in seconds
  ```
  Host firewall: if UFW is active, `sudo ufw allow in on virbr0` (otherwise the VM gets no DHCP lease).
* **Real Linux**: an Arch VM with Hyprland, niri and sway, driven by [`vm/arch.sh`](vm/arch.sh)
  (`vm/arch.sh create` builds it from the official cloud image).
  ```
  vm/arch.sh test                 # deploy + Linux smoke test: local, SSH → agent, hotkeys,
                                  # remote + root from the host, Windows → Linux
  vm/arch.sh session sway         # switch compositor (hyprland | niri | sway)
  vm/arch.sh run ncmd win list    # inside the graphical session
  ```
