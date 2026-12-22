#!/usr/bin/env bash
# Drive the Windows test VM from the Linux host.
#
#   vm/vm.sh start | stop | kill | status | ip | view
#   vm/vm.sh setup-iso            build the one-time guest setup CD and insert it
#   vm/vm.sh ssh [cmd...]         shell / run a cmd.exe command line in the VM
#   vm/vm.sh deploy               cargo build --release, copy to C:\ncmd, `ncmd install` (updates the agent)
#   vm/vm.sh run  <ncmd args...>  run ncmd over SSH (no desktop: audio, registry, power, proc …)
#   vm/vm.sh ui   <ncmd args...>  run the installed ncmd over SSH; desktop commands go through its agent
#   vm/vm.sh uie  <ncmd args...>  run ncmd elevated inside the desktop session
#   vm/vm.sh test [filter]        deploy, then run the smoke test (vm/guest/smoke.ps1) in the desktop session
#   vm/vm.sh shot [file.png]      screenshot of the VM display
#   vm/vm.sh keys KEY_LEFTMETA+KEY_R …  press key combos on the VM's virtual keyboard
#   vm/vm.sh type <text>          type ASCII text on the VM's virtual keyboard (works on any screen)
#   vm/vm.sh snap <name> | revert <name> | snaps
#
# Config (env or vm/.env): NCMD_VM (libvirt domain, default win11), NCMD_VM_USER (Windows user).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
[[ -f $ROOT/vm/.env ]] && source "$ROOT/vm/.env"
export LIBVIRT_DEFAULT_URI=qemu:///system
DOM=${NCMD_VM:-win11}
VMUSER=${NCMD_VM_USER:-}
SSHOPTS=(-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5 -o BatchMode=yes)
EXE=$ROOT/target/x86_64-pc-windows-gnu/release/ncmd.exe

die() { echo "vm.sh: $*" >&2; exit 1; }

ip() {
    local a
    for src in lease arp agent; do
        a=$(virsh domifaddr "$DOM" --source "$src" 2>/dev/null | awk '/ipv4/{split($4,x,"/"); print x[1]; exit}')
        [[ -n $a ]] && { echo "$a"; return; }
    done
    return 1
}

target() {
    [[ -n $VMUSER ]] || die "set NCMD_VM_USER (Windows username) in vm/.env"
    local a i
    for i in 1 2 3 4 5 6 7 8 9 10; do a=$(ip) && break; sleep 1; done   # DHCP renewals blank it briefly
    [[ -n $a ]] || die "VM has no IP yet (running? network up?)"
    echo "$VMUSER@$a"
}

# Quote one argument for the Windows command line (CommandLineToArgvW rules) + cmd.exe metachars.
winquote() {
    local a=$1
    if [[ -n $a && $a != *[[:space:]\"\&\|\<\>\^%]* ]]; then printf '%s' "$a"; return; fi
    a=$(printf '%s' "$a" | sed -E 's/(\\*)"/\1\1\\"/g; s/(\\+)$/\1\1/')
    printf '"%s"' "$a"
}
cmdline() { local out=() a; for a in "$@"; do out+=("$(winquote "$a")"); done; printf '%s' "${out[*]}"; }

vssh() { ssh "${SSHOPTS[@]}" "$(target)" "$@"; }

wait_ssh() {
    local t=${1:-300} i
    for ((i = 0; i < t; i += 3)); do
        vssh "exit 0" 2>/dev/null && return 0
        sleep 3
    done
    die "SSH not reachable after ${t}s"
}

case ${1:-} in
start)  virsh start "$DOM" ;;
stop)   virsh shutdown "$DOM" ;;
kill)   virsh destroy "$DOM" ;;
status) virsh domstate "$DOM"; ip || true ;;
ip)     ip ;;
view)   (virt-viewer -c "$LIBVIRT_DEFAULT_URI" "$DOM" >/dev/null 2>&1 &) ;;
wait)   wait_ssh "${2:-300}" ;;
setup-iso)
    out=$ROOT/target/vm; mkdir -p "$out/cd"
    cp "$ROOT"/vm/guest/{setup.ps1,ui.ps1,SETUP.cmd} "$out/cd/"
    sed -i 's/\r\?$/\r/' "$out/cd/SETUP.cmd"
    cat ~/.ssh/id_*.pub > "$out/cd/authorized_keys"
    msi=${OPENSSH_MSI:-$out/OpenSSH-Win64.msi}
    if [[ ! -f $msi ]]; then
        curl -fsSL -o "$msi" https://github.com/PowerShell/Win32-OpenSSH/releases/download/10.4.0.0p1-Preview/OpenSSH-Win64-v10.4.0.0.msi
    fi
    cp "$msi" "$out/cd/OpenSSH-Win64.msi"
    # new file name each time: the running VM keeps the previous ISO open
    iso=$out/ncmd-setup-$(date +%s).iso
    xorriso -as mkisofs -quiet -J -joliet-long -V NCMD_SETUP -o "$iso" "$out/cd"
    chmod 644 "$iso"
    live=; [[ $(virsh domstate "$DOM") == running ]] && live=--live
    virsh change-media "$DOM" sdb "$iso" --update --config $live >/dev/null
    find "$out" -maxdepth 1 -name 'ncmd-setup-*.iso' ! -path "$iso" -delete
    echo "Inserted $iso — in the VM run D:\\SETUP.cmd"
    ;;
ssh)    shift; if (($#)); then vssh "$*"; else ssh "${SSHOPTS[@]}" -t "$(target)"; fi ;;
deploy)
    (cd "$ROOT" && cargo build --release --quiet)
    scp "${SSHOPTS[@]}" -q "$EXE" "$(target):C:/ncmd/ncmd.new.exe"
    vssh "attrib -r C:\\ncmd\\ui.ps1"
    scp "${SSHOPTS[@]}" -q "$ROOT/vm/guest/ui.ps1" "$(target):C:/ncmd/ui.ps1"
    vssh 'move /y C:\ncmd\ncmd.new.exe C:\ncmd\ncmd.exe >nul && C:\ncmd\ncmd.exe install >nul'
    echo "deployed $(stat -c %s "$EXE") bytes"
    ;;
run)    shift; vssh "C:\\ncmd\\ncmd.exe $(cmdline "$@")" ;;
ui)     # the installed ncmd relays desktop commands to its agent in the logged-in session
    shift; vssh "ncmd $(cmdline "$@")" ;;
uie)    # elevated, inside the desktop session (one-shot scheduled task, ~2-3 s)
    lim=-Elevated
    shift
    b64=$(printf 'C:\\ncmd\\ncmd.exe %s' "$(cmdline "$@")" | base64 -w0)
    vssh "powershell -NoProfile -ExecutionPolicy Bypass -File C:\\ncmd\\ui.ps1 $lim -Timeout ${NCMD_UI_TIMEOUT:-60} -B64 $b64"
    ;;
uicmd)  # raw command line in the desktop session
    shift; vssh "powershell -NoProfile -ExecutionPolicy Bypass -File C:\\ncmd\\ui.ps1 -Timeout ${NCMD_UI_TIMEOUT:-60} -B64 $(printf '%s' "$*" | base64 -w0)" ;;
keys)   shift; for combo in "$@"; do virsh send-key "$DOM" --holdtime 60 ${combo//+/ } </dev/null >/dev/null; sleep 0.15; done ;;
type)
    shift
    # one virsh process reads all send-key commands (spawning virsh per key is slow and eats stdin)
    python3 -I - "$*" <<'PY' | sed "s/^/send-key $DOM --holdtime 20 /" | virsh -q >/dev/null
import sys
plain = {c: 'KEY_' + c.upper() for c in 'abcdefghijklmnopqrstuvwxyz0123456789'}
plain.update({' ': 'KEY_SPACE', '-': 'KEY_MINUS', '=': 'KEY_EQUAL', '[': 'KEY_LEFTBRACE', ']': 'KEY_RIGHTBRACE',
              '\\': 'KEY_BACKSLASH', ';': 'KEY_SEMICOLON', "'": 'KEY_APOSTROPHE', '`': 'KEY_GRAVE', ',': 'KEY_COMMA',
              '.': 'KEY_DOT', '/': 'KEY_SLASH', '\n': 'KEY_ENTER', '\t': 'KEY_TAB'})
shifted = dict(zip('~!@#$%^&*()_+{}|:"<>?', '`1234567890-=[]\\;\',./'))
for c in sys.argv[1]:
    if c in plain: print(plain[c])
    elif c.isupper(): print('KEY_LEFTSHIFT KEY_' + c)
    elif c in shifted: print('KEY_LEFTSHIFT ' + plain[shifted[c]])
    else: sys.exit(f"vm.sh type: can't type {c!r}")
PY
    ;;
test)
    (cd "$ROOT" && cargo build --release --quiet --target x86_64-unknown-linux-gnu)
    "$0" deploy >/dev/null
    vssh "attrib -r C:\\ncmd\\smoke.ps1 2>nul" || true
    # Windows PowerShell 5.1 reads BOM-less scripts as ANSI: prepend a UTF-8 BOM
    { printf '\xEF\xBB\xBF'; cat "$ROOT/vm/guest/smoke.ps1"; } > "$ROOT/target/vm/smoke.ps1"
    scp "${SSHOPTS[@]}" -q "$ROOT/target/vm/smoke.ps1" "$(target):C:/ncmd/smoke.ps1"
    NCMD_UI_TIMEOUT=600 "$0" uicmd "powershell -NoProfile -ExecutionPolicy Bypass -File C:\\ncmd\\smoke.ps1${2:+ -Only $2}" || fails=$?
    # SSH relay: plain `ncmd` in an SSH session, desktop commands answered by the agent
    [[ -z ${2:-} || ssh == *${2}* ]] && {
        r() { set -- "$1" "${2//$'\r'/}" "$3"; if [[ $2 == "$3" ]]; then echo "PASS  ssh: $1"; else echo "FAIL  ssh: $1 -- got [$2] want [$3]"; fails=$((${fails:-0}+1)); fi; }
        r "agent status"        "$(vssh 'ncmd agent status' | cut -c1-24)" "agent running in session"
        vssh 'ncmd clip set "relay ✓ 日本"' >/dev/null
        r "clip round trip"     "$(vssh 'ncmd clip get')" "relay ✓ 日本"
        r "stdin"               "$(echo piped | vssh 'ncmd clip set - && ncmd clip get' | tr -d '\r\n')" "piped"
        rc=0; vssh 'ncmd win exists nosuch-window-xyz' >/dev/null || rc=$?; r "exit code passes through" "$rc" "1"
        r "real desktop seen"   "$(vssh 'ncmd win list' | grep -c 'Program Manager')" "1"
        r "local cmd not relayed" "$(vssh 'ncmd -v proc exists explorer 2>&1' | grep -c relaying || true)" "0"
        r "play via agent"      "$(vssh 'ncmd play "%SystemRoot%\Media\Windows Ding.wav" --volume 5 && echo ok')" "ok"
        # services need admin: the SSH session is elevated
        vssh 'ncmd service stop spooler' >/dev/null 2>&1
        r "service stop"        "$(vssh 'ncmd service status spooler --json' | grep -o '"state": *"[a-z]*"' | tr -d ' ')" '"state":"stopped"'
        vssh 'ncmd service start "print spooler"' >/dev/null 2>&1
        r "service start (display name)" "$(vssh 'ncmd service status spooler --json' | grep -o '"state": *"[a-z]*"' | tr -d ' ')" '"state":"running"'
        vssh 'ncmd service restart spooler' >/dev/null 2>&1; rc=$?
        r "service restart"     "$rc" "0"
        vssh 'ncmd service startup spooler manual' >/dev/null 2>&1
        r "service startup"     "$(vssh 'ncmd service status spooler --json' | grep -o '"startup": *"[a-z]*"' | tr -d ' ')" '"startup":"manual"'
        vssh 'ncmd service startup spooler auto' >/dev/null 2>&1
        vssh 'ncmd agent stop' >/dev/null 2>&1
        rc=0; out=$(vssh 'ncmd agent status') || rc=$?
        r "agent status when stopped (exit 1 + hint)" "$rc $(grep -c 'ncmd agent start' <<<"$out")" "1 1"
        vssh 'ncmd agent start' >/dev/null 2>&1
        r "agent start over SSH" "$(vssh 'ncmd agent status' | cut -c1-13)" "agent running"
        r "media list via agent" "$(vssh 'ncmd media list' | head -1 | cut -c1-7)" "nothing"
        # exec --as (runas): a throwaway local user
        vssh 'net user ncmdrun Run-As-Test-9 /add >nul 2>&1 & del C:\ncmd\run\who.txt 2>nul' || true
        vssh 'ncmd exec --as ncmdrun --password Run-As-Test-9 --wait --show hidden cmd /c "whoami > C:\ncmd\run\who.txt"' >/dev/null 2>&1
        r "exec --as other user" "$(vssh 'type C:\ncmd\run\who.txt' | tr -d '\r' | sed 's/.*\\//')" "ncmdrun"
        r "exec --as wrong password" "$(vssh 'ncmd exec --as ncmdrun --password nope cmd 2>&1' | grep -c 'wrong user name or password')" "1"
        vssh 'net user ncmdrun /delete >nul 2>&1' || true
        # remote control from THIS Linux machine (native client, no SSH)
        LX=$ROOT/target/x86_64-unknown-linux-gnu/release/ncmd
        if [[ -x $LX ]]; then
            export XDG_CONFIG_HOME=$ROOT/target/vm/linux-cfg; rm -rf "$XDG_CONFIG_HOME"
            vssh 'ncmd remote on --password vm-test-pass --name vmpc' >/dev/null 2>&1 || echo "FAIL  ssh: remote on"
            for i in $(seq 1 30); do vssh 'ncmd remote status' 2>/dev/null | grep -q ', listening' && break; sleep 2; done
            # the discovery (UDP) listener starts a moment after the TCP one
            for i in 1 2 3; do n=$("$LX" discover | grep -c '^vmpc ') || true; [[ $n == 1 ]] && break; done
            r "linux: discover" "$n" "1"
            r "linux: login" "$("$LX" login vmpc --password vm-test-pass | cut -c1-17)" "logged in to 'vmp"
            r "linux: run" "$("$LX" run win list | grep -c 'Program Manager')" "1"
            rc=0; "$LX" run win exists nosuch-xyz >/dev/null 2>&1 || rc=$?; r "linux: exit code" "$rc" "1"
            r "linux: stdin + unicode" "$(echo 'piped ✓' | "$LX" run clip set - && "$LX" run clip get)" "piped ✓"
            r "linux: shell" "$("$LX" run shell --using cmd 'echo from-linux' 2>/dev/null)" "from-linux"
            r "linux: long command (> handshake timeout)" "$("$LX" run wait 17000 >/dev/null 2>&1; echo $?)" "0"
            rc=0; out=$(python3 -I "$ROOT/vm/root_test.py" "$LX" root vmpc 2>&1) || rc=$?
            r "linux: ncmd root (interactive shell)" "$rc" "0"; [[ $rc != 0 ]] && echo "$out" | grep -v "^PASS"
            # Windows ncmd.exe as a client of its own agent
            r "windows client: discover" "$(vssh 'ncmd discover' | grep -c '^vmpc ')" "1"
            r "windows client: login" "$(vssh 'ncmd login vmpc --password vm-test-pass' | cut -c1-17)" "logged in to 'vmp"
            r "windows client: @pc" "$(vssh 'ncmd @vmpc win list' | grep -c 'Program Manager')" "1"
            rc=0; out=$(python3 -I "$ROOT/vm/root_test.py" --no-exit-code ssh "${SSHOPTS[@]/BatchMode=yes/BatchMode=no}" -tt "$(target)" ncmd root vmpc 2>&1) || rc=$?
            r "windows client: ncmd root" "$rc" "0"; [[ $rc != 0 ]] && echo "$out" | grep -v "^PASS"
            # 0.8: files, admin, unlock, dark mode
            T=$(mktemp -d); echo "file ✓ $$" > "$T/sent.txt"
            "$LX" send "$T/sent.txt" @vmpc --overwrite >/dev/null 2>&1
            "$LX" get @vmpc:Downloads/sent.txt "$T/back" >/dev/null 2>&1
            r "linux: send + get" "$(cat "$T/back/sent.txt" 2>/dev/null)" "file ✓ $$"; rm -rf "$T"
            vssh 'ncmd agent service on --allow-admin' >/dev/null 2>&1
            r "service running" "$(vssh 'ncmd agent service' | cut -c1-21)" "ncmd service: running"
            rc=0; "$LX" run reg set 'HKLM\Software\ncmdsmoke' X 3 --type dword >/dev/null 2>&1 || rc=$?
            r "admin: refused without it" "$rc" "1"
            "$LX" run admin reg set 'HKLM\Software\ncmdsmoke' X 3 --type dword >/dev/null 2>&1
            r "admin: HKLM write" "$("$LX" run reg get 'HKLM\Software\ncmdsmoke' X 2>&1 | tr -d '\r')" "3"
            "$LX" run admin reg del 'HKLM\Software\ncmdsmoke' --tree >/dev/null 2>&1
            "$LX" run settings auto-elevate on >/dev/null 2>&1
            "$LX" run reg set 'HKLM\Software\ncmdsmoke' X 4 --type dword >/dev/null 2>&1
            r "auto-elevate: HKLM write" "$("$LX" run reg get 'HKLM\Software\ncmdsmoke' X 2>&1 | tr -d '\r')" "4"
            "$LX" run reg del 'HKLM\Software\ncmdsmoke' --tree >/dev/null 2>&1
            "$LX" run settings auto-elevate off >/dev/null 2>&1
            rc=0; "$LX" run reg set 'HKLM\Software\ncmdsmoke' X 4 --type dword >/dev/null 2>&1 || rc=$?
            r "auto-elevate: off refuses" "$rc" "1"
            "$LX" run lock >/dev/null 2>&1; sleep 4
            r "unlock: wrong password" "$(echo not-it | "$LX" run unlock 2>&1 | grep -c 'wrong password')" "1"
            r "unlock" "$(echo ncmd-test-vm | "$LX" run unlock 2>&1)" "unlocked"
            r "unlock: not locked" "$(echo ncmd-test-vm | "$LX" run unlock 2>&1)" "the screen isn't locked"
            "$LX" run dark-mode on >/dev/null 2>&1
            r "dark mode" "$("$LX" run dark-mode 2>&1 | tr -d '\r')" "dark mode is on"
            r "update drivers --check" "$("$LX" run update drivers --check 2>&1 | grep -cE 'up to date|available')" "1"
            "$LX" run dark-mode off >/dev/null 2>&1
            r "linux: wrong password" "$("$LX" login vmpc --password nope 2>&1 | grep -c 'wrong password')" "1"
            vssh 'ncmd remote off' >/dev/null 2>&1 || echo "FAIL  ssh: remote off"
            rc=0; "$LX" run mouse pos >/dev/null 2>&1 || rc=$?; r "linux: remote off refuses" "$rc" "1"
        fi
        r "service ambiguous name is explained" "$(vssh 'ncmd service status win 2>&1' | grep -c 'be more specific')" "1"
    }
    exit ${fails:-0}
    ;;
shot)
    f=${2:-$ROOT/target/vm/screen.png}; mkdir -p "$(dirname "$f")"
    virsh screenshot "$DOM" "$f.tmp" >/dev/null
    if file "$f.tmp" | grep -q PNG; then mv "$f.tmp" "$f"
    else magick "$f.tmp" "$f" 2>/dev/null || python3 -I -c "import sys;from PIL import Image;Image.open(sys.argv[1]).save(sys.argv[2])" "$f.tmp" "$f"; rm -f "$f.tmp"; fi
    echo "$f"
    ;;
snap)   [[ -n ${2:-} ]] || die "snap <name>"
        if [[ $(virsh domstate "$DOM") == running ]]; then
            virsh snapshot-create-as "$DOM" "$2" --memspec "file=/var/lib/libvirt/images/$DOM.$2.mem,snapshot=external" --diskspec sda,snapshot=external --atomic
        else
            virsh snapshot-create-as "$DOM" "$2" --disk-only --atomic
        fi ;;
revert) [[ -n ${2:-} ]] || die "revert <name>"; virsh snapshot-revert "$DOM" "$2" ;;
snaps)  virsh snapshot-list "$DOM" --tree ;;
*)      sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 1 ;;
esac
