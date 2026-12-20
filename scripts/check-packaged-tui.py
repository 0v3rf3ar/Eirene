"""Launch the actual release binary in a PTY and exercise the shared UI."""
import os
from pathlib import Path
import queue
import re
import sys
import tempfile
import threading
import time


def check(binary, root):
    env = dict(os.environ, EIRENE_HOME=str(root / "data"), TERM="xterm-256color")
    env.pop("EIRENE_NO_DETACH", None)
    env.pop("NO_COLOR", None)
    if os.name == "nt":
        from winpty import PtyProcess
        child = PtyProcess.spawn([str(binary), "--reduce-motion"], cwd=str(root),
                                 dimensions=(32, 110), env=env)
        read = child.read
        write = child.write
        close = lambda: child.close(force=True)
    else:
        import fcntl
        import pty
        import struct
        import termios
        pid, fd = pty.fork()
        if pid == 0:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 110, 0, 0))
            os.chdir(root)
            os.execve(binary, [str(binary), "--reduce-motion"], env)
        read = lambda: os.read(fd, 8192).decode(errors="replace")
        write = lambda s: os.write(fd, s.encode())

        def close():
            import signal
            os.close(fd)
            if os.waitpid(pid, os.WNOHANG)[0]:
                return
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)

    chunks = queue.Queue()

    def collect():
        try:
            while data := read():
                chunks.put(data)
        except (EOFError, OSError):
            pass
        finally:
            chunks.put(None)

    def expect(needle):
        text = ""
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            try:
                chunk = chunks.get(timeout=0.25)
            except queue.Empty:
                continue
            if chunk is None:
                break
            text += chunk
            if needle in re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", text):
                return
        raise RuntimeError(f"Missing {needle!r} in terminal output {text[-1200:]!r}")

    threading.Thread(target=collect, daemon=True).start()
    try:
        expect("Trust this workspace?")
        write("\r")
        expect("/help")
        time.sleep(0.3)
        write("/help\r")
        expect("Tab Sections")
        write("\x1b")
        time.sleep(0.3)
        write("/exit\r")
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            try:
                if chunks.get(timeout=0.25) is None:
                    return
            except queue.Empty:
                pass
        raise RuntimeError("Terminal did not exit after /exit")
    finally:
        close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as root:
        check(Path(sys.argv[1]).resolve(strict=True), Path(root))
