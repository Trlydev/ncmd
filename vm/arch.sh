#!/usr/bin/env bash
# Arch Linux test VM for ncmd's Linux port (libvirt domain ncmd-arch).
#
#   vm/arch.sh create              download/verify the official Arch cloud image, build the VM (cloud-init)
#   vm/arch.sh start | stop | kill | status | ip | view
#   vm/arch.sh ssh [cmd…]          shell / command (as user ncmd)
#   vm/arch.sh run <cmd…>          command inside the graphical session (WAYLAND_DISPLAY etc. set)
#   vm/arch.sh session hyprland|niri|sway   switch the compositor (restarts the session)
#   vm/arch.sh deploy              build the Linux ncmd and copy it to ~/.local/bin
#   vm/arch.sh test [filter]       deploy, then run the Linux smoke test (vm/arch/smoke.sh)
#   vm/arch.sh shot [file.png]     screenshot of the VM display
#   vm/arch.sh snap <name> | revert <name> | snaps
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
export LIBVIRT_DEFAULT_URI=qemu:///system
DOM=${NCMD_ARCH_VM:-ncmd-arch}
IMG=/var/lib/libvirt/images/$DOM.qcow2
OUT=$ROOT/target/vm/arch
SSHOPTS=(-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5 -o BatchMode=yes)
die() { echo "arch.sh: $*" >&2; exit 1; }

ip() {
    local a src
    for src in lease arp agent; do
        a=$(virsh domifaddr "$DOM" --source "$src" 2>/dev/null | awk '/ipv4/{split($4,x,"/"); print x[1]; exit}')
        [[ -n $a ]] && { echo "$a"; return; }
    done
    return 1
}
target() {
    local a i
    for i in $(seq 1 10); do a=$(ip) && break; sleep 1; done
    [[ -n ${a:-} ]] || die "VM has no IP yet"
    echo "ncmd@$a"
}
vssh() { ssh "${SSHOPTS[@]}" "$(target)" "$@"; }
# environment of the graphical session (compositor started on tty1)
# (newest sockets: earlier sessions leave stale ones behind)
# Only the running compositor's variables, like a real session (earlier sessions leave stale sockets)
SESSION_ENV='export XDG_RUNTIME_DIR=/run/user/$(id -u); export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus; case $(cat ~/.config/ncmd-session 2>/dev/null || echo hyprland) in niri) export NIRI_SOCKET=$(ls -t $XDG_RUNTIME_DIR/niri.*.sock 2>/dev/null | head -1);; sway) export SWAYSOCK=$(ls -t $XDG_RUNTIME_DIR/sway-ipc.*.sock 2>/dev/null | head -1);; *) export HYPRLAND_INSTANCE_SIGNATURE=$(ls -t $XDG_RUNTIME_DIR/hypr 2>/dev/null | head -1);; esac; export WAYLAND_DISPLAY=$(cd $XDG_RUNTIME_DIR && ls -t wayland-? 2>/dev/null | head -1);'

case ${1:-} in
create)
    virsh dominfo "$DOM" >/dev/null 2>&1 && die "$DOM already exists"
    mkdir -p "$OUT"
    base=https://geo.mirror.pkgbuild.com/images/latest/Arch-Linux-x86_64-cloudimg.qcow2
    if [[ ! -f $OUT/base.qcow2 ]]; then
        curl -fsSL -o "$OUT/base.qcow2.part" "$base" && curl -fsSL -o "$OUT/base.SHA256" "$base.SHA256"
        echo "$(cut -d' ' -f1 "$OUT/base.SHA256")  $OUT/base.qcow2.part" | sha256sum -c --quiet || die "image checksum mismatch"
        mv "$OUT/base.qcow2.part" "$OUT/base.qcow2"
    fi
    sed "s|@SSH_KEY@|$(cat ~/.ssh/id_*.pub | head -1)|" "$ROOT/vm/arch/user-data.in" > "$OUT/user-data"
    cp "$ROOT/vm/arch/meta-data" "$OUT/meta-data"
    xorriso -as mkisofs -quiet -J -r -V cidata -o "$OUT/seed.iso" "$OUT/user-data" "$OUT/meta-data"
    sudo cp "$OUT/base.qcow2" "$IMG"
    sudo qemu-img resize -q "$IMG" 30G
    sudo cp "$OUT/seed.iso" "/var/lib/libvirt/images/$DOM-seed.iso"
    virt-install --name "$DOM" --memory 6144 --vcpus 4 --import \
        --disk "path=$IMG,bus=virtio" --disk "path=/var/lib/libvirt/images/$DOM-seed.iso,device=cdrom" \
        --os-variant archlinux --network network=default --graphics spice --video virtio --noautoconsole
    echo "created $DOM — first boot installs packages (a few minutes), then reboots into Hyprland"
    ;;
start)  virsh start "$DOM" ;;
stop)   virsh shutdown "$DOM" ;;
kill)   virsh destroy "$DOM" ;;
status) virsh domstate "$DOM"; ip || true ;;
ip)     ip ;;
view)   (virt-viewer -c "$LIBVIRT_DEFAULT_URI" "$DOM" >/dev/null 2>&1 &) ;;
ssh)    shift; if (($#)); then vssh "$*"; else ssh "${SSHOPTS[@]}" -t "$(target)"; fi ;;
run)    shift; vssh "$SESSION_ENV $*" ;;
session)
    [[ ${2:-} =~ ^(hyprland|niri|sway)$ ]] || die "session hyprland|niri|sway"
    vssh "echo $2 > ~/.config/ncmd-session && sudo systemctl restart getty@tty1"
    for i in $(seq 1 30); do vssh "$SESSION_ENV [ -n \"\$WAYLAND_DISPLAY\" ] && pgrep -x -i '$([[ $2 == hyprland ]] && echo hyprland || echo "$2")' >/dev/null" 2>/dev/null && { echo "session: $2"; exit 0; }; sleep 1; done
    die "$2 did not start (vm/arch.sh shot)"
    ;;
deploy)
    (cd "$ROOT" && cargo build --release --quiet --target x86_64-unknown-linux-gnu)
    vssh 'mkdir -p ~/.local/bin'
    scp "${SSHOPTS[@]}" -q "$ROOT/target/x86_64-unknown-linux-gnu/release/ncmd" "$(target):.local/bin/ncmd.new"
    vssh 'mv ~/.local/bin/ncmd.new ~/.local/bin/ncmd'
    echo "deployed"
    ;;
test)   shift; "$0" deploy >/dev/null; exec "$ROOT/vm/arch/smoke.sh" "$@" ;;
shot)
    f=${2:-$OUT/screen.png}; mkdir -p "$(dirname "$f")"
    virsh screenshot "$DOM" "$f.tmp" >/dev/null
    if file "$f.tmp" | grep -q PNG; then mv "$f.tmp" "$f"; else magick "$f.tmp" "$f" 2>/dev/null || python3 -I -c "import sys;from PIL import Image;Image.open(sys.argv[1]).save(sys.argv[2])" "$f.tmp" "$f"; rm -f "$f.tmp"; fi
    echo "$f"
    ;;
snap)   [[ -n ${2:-} ]] || die "snap <name>"
        if [[ $(virsh domstate "$DOM") == running ]]; then
            virsh snapshot-create-as "$DOM" "$2" --memspec "file=/var/lib/libvirt/images/$DOM.$2.mem,snapshot=external" --diskspec vda,snapshot=external --diskspec sda,snapshot=no --atomic
        else
            virsh snapshot-create-as "$DOM" "$2" --disk-only --diskspec sda,snapshot=no --atomic
        fi ;;
revert) [[ -n ${2:-} ]] || die "revert <name>"; virsh snapshot-revert "$DOM" "$2" ;;
snaps)  virsh snapshot-list "$DOM" --tree ;;
*)      sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'; exit 1 ;;
esac
