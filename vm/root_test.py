"""ncmd root end-to-end: drive the interactive shell through a pseudo-terminal.
Usage: root_test.py <command...>   (e.g. the Linux ncmd binary and `root`). Exit 1 if any check fails."""
import os, pty, select, sys, time, fcntl, termios, struct, re
args = sys.argv[1:]
check_exit = True
if args and args[0] == "--no-exit-code":   # e.g. through `ssh -tt` to Windows, which drops exit codes
    check_exit, args = False, args[1:]
cmd = args
pid, fd = pty.fork()
if pid == 0:
    os.execvp(cmd[0], cmd)
def setsize(c, r):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", r, c, 0, 0))
setsize(100, 30)
buf = b""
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
            plain = re.sub(rb"\x1b(\[[0-9;?]*[ -/]*[@-~]|\][^\x07]*\x07|[@-Z\\-_])", b"", buf)
            if re.search(pat, plain):
                return True
    return False
def send(s):
    os.write(fd, s.encode())
ok = {}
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
