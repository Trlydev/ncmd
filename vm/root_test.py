"""ncmd root end-to-end: drive the interactive shell through a pseudo-terminal.
Usage: root_test.py <command...>   (e.g. the Linux ncmd binary and `root`). Exit 1 if any check fails."""
import os, pty, select, sys, time, fcntl, termios, struct, re
args = sys.argv[1:]
check_exit = True
linux = False
while args and args[0].startswith("--"):
    if args[0] == "--no-exit-code":   # e.g. through `ssh -tt` to Windows, which drops exit codes
        check_exit = False
    elif args[0] == "--linux":        # the far end is a Linux PC (login shell instead of PowerShell)
        linux = True
    args = args[1:]
cmd = args
pid, fd = pty.fork()
if pid == 0:
    os.execvp(cmd[0], cmd)
def setsize(c, r):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", r, c, 0, 0))
setsize(100, 30)
buf = b""
def strip(b):
    return re.sub(rb"\x1b(\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|[@-Z\\-_])", b"", b)
def read_until(pat, t=20):
    global buf
    end = time.time() + t
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.2)
        if r:
            try:
                d = os.read(fd, 65536)
            except OSError:
                return False
            if not d:
                return False
            buf += d
            # match on the text without terminal escape codes (colours, cursor moves vary per run)
            plain = strip(buf)
            if re.search(pat, plain):
                return True
    return False
def send(s):
    os.write(fd, s.encode())
ok = {}
if linux:
    ok["prompt"] = read_until(rb"[$#%>] ?$")
    send("echo hello-from-root\r"); ok["echo"] = read_until(rb"\n\r?hello-from-root\r?\n")
    send("X=41; echo $((X+1))\r"); ok["state/vars"] = read_until(rb"\n\r?42\r?\n")
    send("cd /etc && pwd\r"); ok["cd persists"] = read_until(rb"\n\r?/etc\r?\n")
    setsize(140, 40); time.sleep(0.6)
    send("stty size\r"); ok["resize"] = read_until(rb"\n\r?40 140\r?\n")
    send("sleep 30; echo not-interrupted\r"); time.sleep(0.8); send("\x03"); time.sleep(0.5)
    send("echo after-ctrl-c\r"); ok["ctrl+c"] = read_until(rb"\n\r?after-ctrl-c\r?\n", 10) and not re.search(rb"\n\r?not-interrupted", strip(buf))
    send("echo ünïcödé ✓\r"); ok["unicode"] = read_until("\n\rünïcödé ✓".encode())
    send("tty\r"); ok["real terminal"] = read_until(rb"\n\r?/dev/pts/\d+")
    send("exit 7\r")
    read_until(rb"disconnected", 15)
    _, status = os.waitpid(pid, 0)
    ok["exit code 7"] = os.waitstatus_to_exitcode(status) == 7
    for k, v in ok.items():
        print(("PASS " if v else "FAIL ") + k)
    if not all(ok.values()):
        print("--- last output (escape codes removed) ---"); print(repr(strip(buf)[-1500:]))
    sys.exit(0 if all(ok.values()) else 1)
ok["prompt"] = read_until(rb"PS [A-Z]:\\[^>]*>")
send("echo hello-from-root\r"); ok["echo"] = read_until(rb"hello-from-root\r?\n")
send("$PSVersionTable.PSVersion.Major\r"); ok["state/vars"] = read_until(rb"\n5\r?\n")
send("cd C:\\Windows; (Get-Location).Path\r"); ok["cd persists"] = read_until(rb"PS C:\\Windows>")
setsize(140, 40); time.sleep(0.6)

send("$Host.UI.RawUI.WindowSize.Width\r"); ok["resize"] = read_until(rb"140\r?\n")
send("ping -n 30 127.0.0.1\r"); read_until(rb"Pinging", 10); send("\x03"); ok["ctrl+c"] = read_until(rb"Control-C[\s\S]*PS C:\\Windows>", 10)
send("echo ünïcödé ✓\r"); ok["unicode"] = read_until("ünïcödé ✓".encode())
send("exit 7\r")
read_until(rb"disconnected", 15)
_, status = os.waitpid(pid, 0)
if check_exit:
    ok["exit code 7"] = os.waitstatus_to_exitcode(status) == 7
for k, v in ok.items():
    print(("PASS " if v else "FAIL ") + k)
if not all(ok.values()):
    print("--- last output ---"); print(buf[-1500:].decode(errors="replace"))

sys.exit(0 if all(ok.values()) else 1)
