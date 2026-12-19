"""Private anonymous pipes only. All identities and addresses are synthetic."""
from pathlib import Path
import os
import select
import signal
import subprocess
import sys
import tempfile
import time

BINARY = sys.argv[1]
ROOT = Path(sys.argv[2]).resolve()
RUNNER = sys.argv[3:]
LOCAL = "2001:db8::11"
PEER = "2001:db8::22"


class Child:
    def __init__(self, slot, directory, duplicate=False):
        self.slot = slot
        self.prefix = f"{slot} 19 "
        self.path = Path(directory) / ("volte-registered" + ("2" if slot == 2 else ""))
        self.a, actions = os.pipe()
        events, self.e = os.pipe()
        self.pending = {}
        self.proc = subprocess.Popen(
            [*RUNNER, BINARY, "--generation", "19", "--events-fd", str(events),
             "--actions-fd", str(actions), "--marker-dir", str(directory)],
            env={"A22X_IMS_LANE": str(slot - 1)}, pass_fds=(events, actions),
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0,
        )
        os.close(events)
        os.close(actions)
        if duplicate:
            assert self.proc.wait(timeout=5) == 1
            self.expect("unregistered crashed")
            assert self.path.read_text() == "unknown\n"
            self.close()
        else:
            self.read("ready 1")

    def get(self, fd):
        buf = self.pending.get(fd, b"")
        end = time.monotonic() + 5
        while b"\n" not in buf:
            assert select.select([fd], [], [], max(0, end - time.monotonic()))[0], "worker timeout"
            data = os.read(fd, 4096)
            assert data, "unexpected EOF"
            buf += data
        line, self.pending[fd] = buf.split(b"\n", 1)
        return line.decode("ascii")

    def read(self, expected, partial=False):
        line = self.get(self.a)
        assert line.startswith(self.prefix)
        line = line[len(self.prefix):]
        assert line.startswith(expected) if partial else line == expected, "unexpected action"
        return line

    def expect(self, text):
        assert self.get(self.proc.stdout.fileno()) == text, "unexpected stdout"

    def event(self, *frames):
        data = "".join(self.prefix + frame + "\n" for frame in frames).encode("ascii")
        assert os.write(self.e, data) == len(data)

    def start(self):
        self.proc.stdin.write(b"multi ena")
        self.proc.stdin.write(b"ble\ncall @1 100\nussi cancel bad 0000000000000001\n")
        self.expect("multi ready")
        self.expect("ussi 0000000000000001 lost -")
        self.expect("out 1 fallback not-registered")
        os.write(self.e, b"2 18 network 1 -\n")
        self.event(f"network 1 {LOCAL} {PEER} -")
        self.read("start")
        self.read("clear")
        self.read("exchange 1 initial 7200 ", True)
        assert self.path.read_text() == "unknown\n"
        assert self.path.stat().st_mode & 0o777 == 0o600

    def ready(self, life=1800):
        self.event(f"complete 1 grant {life} {PEER} 1 1")
        self.read("subscribe 1")
        self.read("confirm 2 ", True)
        assert self.path.read_text() == f"ttl {life}\n"
        self.event("complete 1 refused", "complete 2 confirmed")
        self.expect("registered")
        self.read("registered 1")

    def refresh(self):
        self.read("exchange 3 refresh 7200 ", True)
        self.read("hold exchange 45")
        assert self.path.read_text() == "unknown\n"
        self.event(f"complete 3 grant 1800 {PEER} 1 1")
        self.read("release")
        assert self.path.read_text() == "ttl 1800\n"

    def voice(self):
        self.proc.stdin.write(b"call @2 100\n")
        self.read("voice 1 dial 1 100")
        self.event("incoming 1")
        self.read("decline 1 486")
        self.event("inviting 1")
        self.read("permit 1")
        self.event("voice 1 progress", "voice 1 ringing", "voice 1 active", "voice 1 multi 1-1 active")
        for text in ["out 2 progress", "out 2 ringing", "out 2 active", "multi 1-1 active"]:
            self.expect(text)
        self.proc.stdin.write(b"multi hold 1-1\ncall @3 200\n")
        self.read("voice 1 multi hold 1-1")
        self.expect("out 3 fallback incoming-collision")
        self.event("voice 1 multi 1-1 ended local", "voice 1 multi done", "incoming 1")
        self.expect("multi 1-1 ended local")
        self.expect("multi done")
        self.read("voice 2 incoming 1")
        self.event("voice 2 incoming 100")
        self.expect("incoming 100")
        self.proc.stdin.write(b"answer\n")
        self.read("voice 2 answer")
        self.event("voice 2 active", "voice 2 ended remote")
        self.expect("active")
        self.expect("ended remote")
        self.proc.stdin.write(b"ussi cancel 0000000000000001 0000000000000002\n")
        self.read("ussi 1 batch 1 0 1")
        self.read("ussi 1 command cancel 0000000000000001 0000000000000002")
        self.event("ussi 1 ussi 0000000000000002 cancelled -")
        self.expect("ussi 0000000000000002 cancelled -")

    def finish(self, how, confirmed):
        if how == "signal":
            self.proc.send_signal(signal.SIGTERM)
        elif how == "eof":
            self.proc.stdin.close()
        else:
            self.proc.stdin.write(b"call @4 100\nquit\n")
        self.read("ussi 1 reset 1")
        if not confirmed:
            self.read("cancel 1")
        self.expect("unregistered stopped")
        self.read("unregistered 1 stopped")
        serial = 4 if how == "refresh" else 3 if confirmed else 2
        self.read(f"exchange {serial} withdraw 0 ", True)
        self.event(f"complete {serial} withdrawn")
        self.read("close 1 1")
        assert self.proc.wait(timeout=5) == 0
        assert not self.proc.stderr.read()
        if confirmed:
            assert not self.path.exists()
        else:
            assert self.path.read_text() == "unknown\n"

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()
        os.close(self.a)
        os.close(self.e)
        for fd in [self.proc.stdin, self.proc.stdout, self.proc.stderr]:
            fd.close()


for how in ["quit", "eof", "signal", "refresh"]:
    with tempfile.TemporaryDirectory(dir=ROOT) as directory:
        children = []
        try:
            for slot in (1, 2):
                c = Child(slot, directory)
                children.append(c)
                c.start()
                if how == "quit":
                    Child(slot, directory, duplicate=True)
            for c in children:
                if how != "eof":
                    c.ready(4 if how == "refresh" else 1800)
            for c in children:
                if how == "refresh":
                    c.refresh()
                elif how != "eof":
                    c.voice()
            for c in children:
                c.finish(how, how != "eof")
        finally:
            for c in children:
                c.close()
    print(f"PASS two isolated slot/generation owners, shutdown={how}")
