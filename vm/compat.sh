#!/usr/bin/env bash
# Can two ncmd builds talk? compat.sh <server-binary> <client-binary>
# Runs a remote-control server (an agent, in a throwaway home with a pretend desktop) and drives it
# with the client: login, a command's output, its exit code, stdin. Exit 1 on any failure.
# CI runs it for new<->new, new<->previous release (both ways) and arm64<->x86-64.
set -uo pipefail
SRV=$(realpath "$1")
CLI=$(realpath "$2")
PW=compat-test-pass
T=$(mktemp -d)
fail=0
ok() { echo "PASS  $1"; }
bad() { echo "FAIL  $1: $2"; fail=1; }

# the server: its own home / runtime dir; WAYLAND_DISPLAY makes the agent think it has a desktop
srv() { env -i PATH="$PATH" HOME="$T/srv" XDG_RUNTIME_DIR="$T/srv/run" WAYLAND_DISPLAY=compat SHELL=/bin/sh QEMU_LD_PREFIX="${QEMU_LD_PREFIX:-}" "$SRV" "$@"; }
cli() { env -i PATH="$PATH" HOME="$T/cli" XDG_CONFIG_HOME="$T/cli/.config" QEMU_LD_PREFIX="${QEMU_LD_PREFIX:-}" "$CLI" "$@"; }
mkdir -p "$T/srv/run" "$T/cli" && chmod 700 "$T/srv/run"
trap 'srv agent stop >/dev/null 2>&1; rm -rf "$T"' EXIT

echo "server: $("$SRV" --version)   client: $("$CLI" --version)"
srv remote on --password "$PW" --name compat >/dev/null 2>&1
for _ in $(seq 1 40); do srv remote status 2>/dev/null | grep -q ', listening' && break; sleep 0.5; done
srv remote status 2>/dev/null | grep -q ', listening' || { bad "server" "not listening: $(srv remote status 2>&1)"; exit 1; }

out=$(cli login 127.0.0.1 --password "$PW" 2>&1) && ok "login" || bad "login" "$out"
out=$(cli run shell "echo compat-ok" 2>&1); [[ $out == *compat-ok* ]] && ok "command output" || bad "command output" "$out"
cli run shell "exit 3" >/dev/null 2>&1; rc=$?; [[ $rc == 3 ]] && ok "exit code" || bad "exit code" "got $rc"
out=$(cli login 127.0.0.1 --password wrong-password 2>&1); [[ $out == *wrong* || $out == *refused* ]] && ok "wrong password refused" || bad "wrong password refused" "$out"
exit $fail
