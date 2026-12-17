#!/usr/bin/env bash
# Linux smoke test: drives the Arch VM from the host (vm/arch.sh test [filter]).
# Local commands run in the graphical session; "ssh:" checks run from a plain SSH login (no
# desktop variables) and go through the agent; "remote:" checks use the host's freshly built
# Linux ncmd (with a throwaway config dir) as the client; "win→linux:" uses the Windows VM.
# A filter runs only the checks whose name contains it.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
ARCH=$ROOT/vm/arch.sh
LX=$ROOT/target/x86_64-unknown-linux-gnu/release/ncmd
FILTER=${1:-}
PW=smoke-test-pass
CFG=$(mktemp -d)
trap 'rm -rf "$CFG"' EXIT

pass=0
fail=0
ok() { echo "PASS  $1"; pass=$((pass + 1)); }
bad() { echo "FAIL  $1"; sed 's/^/        /' <<<"$2" | head -8; fail=$((fail + 1)); }
want() { [[ -z $FILTER || $1 == *"$FILTER"* ]]; }
# chk <name> <exit code> <regex> <command…>: the output must match and the exit code be as given
chk() {
    local name=$1 rc=$2 re=$3 out got
    shift 3
    want "$name" || return 0
    out=$("$@" 2>&1)
    got=$?
    if [[ $got == "$rc" ]] && grep -Eq -- "$re" <<<"$out"; then ok "$name"; else bad "$name" "exit $got: $out"; fi
}
R() { "$ARCH" run "N=~/.local/bin/ncmd; cd /tmp; $*"; } # in the desktop session
S() { "$ARCH" ssh "N=~/.local/bin/ncmd; cd /tmp; $*"; } # plain SSH, no desktop
H() { XDG_CONFIG_HOME=$CFG "$LX" "$@"; }                # the host as client (never the user's ncmd)

IP=$("$ARCH" ip) || { echo "Arch VM not running"; exit 1; }
echo "Arch VM $IP, session $("$ARCH" ssh 'cat ~/.config/ncmd-session')"

# ------------------------------------------------------------------ local (desktop session)
S '$N agent stop' >/dev/null 2>&1
R 'pgrep -x foot >/dev/null || ($N exec foot; sleep 1.5)' >/dev/null 2>&1
chk "audio: get" 0 '%' R '$N vol get'
chk "audio: set + get" 0 '^30%' R '$N vol set 30 && $N vol get'
chk "audio: devices" 0 'playback|speaker' R '$N vol devices'
chk "proc: list" 0 'bash' R '$N proc list'
chk "exec: exit code" 3 '' R '$N exec --wait sh -c "exit 3"'
chk "clip: unicode roundtrip" 0 '^Grüße ✓$' R '$N clip set "Grüße ✓" && $N clip get'
chk "clip: stdin" 0 '^from stdin$' R 'echo from stdin | $N clip set - && $N clip get'
chk "screenshot: full" 0 'PNG image data' R '$N screenshot s1.png && file s1.png'
chk "screenshot: monitor" 0 'PNG image data' R '$N screenshot s2.png --monitor 0 && file s2.png'
chk "screenshot: window" 0 'PNG image data' R '$N screenshot s3.png --window process:foot && file s3.png'
chk "get-pixel" 0 '#[0-9a-fA-F]{6}|[0-9]+, *[0-9]+, *[0-9]+' R '$N get-pixel 10 10'
chk "win: list" 0 'foot' R '$N win list'
chk "win: set-pos exact" 0 '"x": 300,|"x":300,' R '$N win set-pos process:foot 300 200 640 400 && $N win info process:foot'
chk "win: cursor selector" 0 'foot' R '$N mouse move 400 300 && $N win info cursor'
chk "mouse: pos" 0 '400.*300' R '$N mouse pos'
chk "monitor: list" 0 '[0-9]+x[0-9]+' R '$N monitor list'
chk "brightness: clean error" 1 'no brightness-controllable display' R '$N brightness get'
chk "monitor input: bad name" 1 'unknown input' R '$N monitor input bogus'
chk "shell: output" 0 '^hi$' R '$N shell "echo hi"'
chk "shell: exit code" 5 '' R '$N shell "exit 5"'
chk "ini: set/get" 0 '^dark$' R 'rm -f t.ini; $N ini set t.ini General Theme dark && $N ini get t.ini General Theme'
chk "file: time" 0 '2026-01-02' R 'touch ft.txt && $N file time ft.txt --modified "2026-01-02 03:04" && $N file time ft.txt'
chk "image: convert" 0 'JPEG image data' R '$N image convert s1.png s1.jpg --width 200 && file s1.jpg'
chk "recycle: to trash" 0 'moved 1' R 'echo x > trash-me.txt && $N recycle trash-me.txt'
chk "shortcut: .desktop" 0 'Exec=' R '$N shortcut /usr/bin/foot /tmp && cat /tmp/foot.desktop'
chk "help: windows-only section" 0 'WINDOWS ONLY' R 'NO_COLOR=1 $N help'
chk "reg: windows hint" 1 'is a Windows command.*ncmd @<pc> reg' R '$N reg get "HKCU\\Software" x'
chk "screensaver: hint" 1 'Windows command.*ncmd lock' R '$N screensaver'

# ------------------------------------------------------------------ SSH → agent
chk "ssh: no desktop vars" 0 '^none$' S 'echo ${WAYLAND_DISPLAY:-none}'
chk "ssh: agent start (compositor IPC)" 0 'agent started in the .* session' S '$N agent start'
chk "ssh: agent status" 0 'agent running' S '$N agent status'
chk "ssh: relay win list" 0 'foot' S '$N win list'
chk "ssh: relay clip" 0 '^over ssh$' S '$N clip set "over ssh" && $N clip get'
chk "ssh: relay stdin" 0 '^piped$' S 'echo piped | $N clip set - && $N clip get'
chk "ssh: relay exit code" 3 '' S '$N exec --wait sh -c "exit 3"'
chk "ssh: hotkey" 0 'hk-ok' S 'rm -f hk; $N hotkey add ctrl+alt+j shell "touch /tmp/hk" >/dev/null && $N key ctrl+alt+j && sleep 1 && test -f hk && echo hk-ok'
chk "ssh: hotkey removed" 0 'gone' S '$N hotkey remove ctrl+alt+j >/dev/null; rm -f hk; $N key ctrl+alt+j; sleep 1; test -f hk || echo gone'
chk "unlock: not locked" 0 "isn't locked" S 'echo x | $N unlock'
S 'mkdir -p ~/.config/hypr; [ -f ~/.config/hypr/hyprlock.conf ] || printf "background {\n  color = rgb(20,20,40)\n}\ninput-field {\n  size = 300, 50\n}\n" > ~/.config/hypr/hyprlock.conf' >/dev/null 2>&1
R '(hyprlock >/dev/null 2>&1 &); sleep 2' >/dev/null 2>&1
chk "ssh: unlock wrong password" 1 'wrong password' S 'echo not-the-password | $N unlock'
chk "ssh: unlock" 0 'unlocked' S 'echo ncmd-test-vm | $N unlock && ! pgrep -x hyprlock'
chk "ssh: password not logged" 1 '' S 'grep -q ncmd-test-vm ~/.local/state/ncmd/ncmd.log'

# ------------------------------------------------------------------ remote (host → Linux)
S '$N agent stop' >/dev/null 2>&1
chk "remote: on starts the agent" 0 'agent started' S "\$N remote on --password $PW --name smokearch"
for _ in $(seq 1 20); do S '$N remote status' 2>/dev/null | grep -q ', listening' && break; sleep 0.5; done
chk "remote: status" 0 ', listening' S '$N remote status'
chk "remote: discover" 0 'smokearch' H discover
chk "remote: login" 0 'logged in' H login "$IP" --password "$PW"
chk "remote: run" 0 'foot' H @smokearch win list
chk "remote: exit code" 4 '' H @smokearch shell "exit 4"
chk "remote: stdin + unicode" 0 '^ünï ✓$' bash -c "echo 'ünï ✓' | XDG_CONFIG_HOME=$CFG $LX @smokearch clip set - && XDG_CONFIG_HOME=$CFG $LX @smokearch clip get"
R '(hyprlock >/dev/null 2>&1 &); sleep 2' >/dev/null 2>&1
chk "remote: unlock (piped password)" 0 'unlocked' bash -c "echo ncmd-test-vm | XDG_CONFIG_HOME=$CFG $LX @smokearch unlock"
chk "remote: windows hint" 1 'Windows command' H @smokearch reg get 'HKCU\Software' x
if want "remote: root"; then
    if out=$(XDG_CONFIG_HOME=$CFG timeout 120 python3 "$ROOT/vm/root_test.py" --linux "$LX" root smokearch 2>&1); then ok "remote: root (interactive shell)"; else bad "remote: root (interactive shell)" "$out"; fi
fi
chk "remote: wrong password" 1 'wrong|refused|password' H login "$IP" --password wrong-password
S '$N remote off' >/dev/null 2>&1
chk "remote: off refuses" 1 '' H @smokearch vol get

# ------------------------------------------------------------------ Windows → Linux
if want "win→linux" && virsh -c qemu:///system domstate win11 2>/dev/null | grep -q running; then
    S "\$N remote on --password $PW --name smokearch" >/dev/null 2>&1
    for _ in $(seq 1 20); do S '$N remote status' 2>/dev/null | grep -q ', listening' && break; sleep 0.5; done
    chk "win→linux: login" 0 'logged in' "$ROOT/vm/vm.sh" run login smokearch --password "$PW"
    chk "win→linux: run" 0 'foot' "$ROOT/vm/vm.sh" run @smokearch win list
    chk "win→linux: shell" 0 'Linux' "$ROOT/vm/vm.sh" run @smokearch shell "uname -s"
    "$ROOT/vm/vm.sh" run logout smokearch >/dev/null 2>&1
    S '$N remote off' >/dev/null 2>&1
fi

echo
echo "$pass passed, $fail failed"
((fail == 0))
