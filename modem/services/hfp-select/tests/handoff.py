# SPDX-License-Identifier: GPL-2.0-or-later
"""Private test executables stand in for all three children, without a bus or audio."""
import fcntl
import json
import os
import shlex
from pathlib import Path
import subprocess
import sys
import tempfile
import time

runner = Path(sys.argv[1])
prefix = shlex.split(os.environ.get(f"CARGO_TARGET_{sys.argv[2].upper()}_UNKNOWN_LINUX_GNU_RUNNER", ""))
target = "bluez_input.synthetic quote ' tab-free 💡"
virtual = [{"type": "PipeWire:Interface:Node", "id": 13, "info": {
    "props": {"media.class": "Audio/Source", "node.name": target}}}]
shared = {"api.bluez5.codec": "mSBC", "api.bluez5.profile": "headset-head-unit",
          "device.id": 10}
port = {"audio.channel": "MONO", "format.dsp": "32 bit float mono audio"}
pair = [
    {"type": "PipeWire:Interface:Node", "id": 11, "info": {"props": {
        **shared, "media.class": "Audio/Source/Internal", "object.serial": 101}}},
    {"type": "PipeWire:Interface:Node", "id": 12, "info": {"props": {
        **shared, "media.class": "Audio/Sink", "object.serial": "000103"}}},
    {"type": "PipeWire:Interface:Port", "info": {"props": {
        **port, "node.id": 11, "port.direction": "out", "object.serial": 102}}},
    {"type": "PipeWire:Interface:Port", "info": {"props": {
        **port, "node.id": 12, "port.direction": "in", "object.serial": 104}}},
]
# These are test programs. All I/O is via the temporary directory or local pipes.
guard = """
import errno, os
try:
    os.fstat(int(os.environ["SYNTHETIC_FD"]))
except OSError as err:
    assert err.errno == errno.EBADF
else:
    raise AssertionError("unexpected inherited descriptor")
"""
dump = """
import os, sys
from pathlib import Path
assert sys.argv == ['./dump'] and not sys.stdin.buffer.read()
sys.stderr.write('synthetic dump stderr' * 8192)
case = os.environ['CASE']
with open('dumps','ab') as stream:
    stream.write(b'x')
if case == 'error':
    sys.exit(1)
if case == 'timeout' or case == 'early-eof':
    import time
    if case == 'early-eof':
        os.close(1)
    time.sleep(8)
if case == 'size':
    sys.stdout.buffer.write(b'x' * (8*1024*1024+1))
    sys.exit(0)
if case == 'partial':
    sys.stdout.buffer.write(b'[')
    sys.exit(0)
if case == 'bad-json-after-hold' and Path('record-start').exists():
    sys.stdout.buffer.write(b'bad')
    sys.exit(0)
if case == 'busy' and Path('record-start').exists() and Path('dumps').stat().st_size == 2:
    import time
    time.sleep(8)
if case in ('switch', 'busy') and Path('record-start').exists() and Path('dumps').stat().st_size >= 3:
    src = 'pair.json'
else:
    src = 'initial.json'
sys.stdout.buffer.write(Path(src).read_bytes())
"""
record = """
import json, signal, sys, time
from pathlib import Path
def finished(signum, frame):
    Path('record-stop').touch()
    sys.exit(0)
signal.signal(signal.SIGTERM, finished)
assert not sys.stdin.buffer.read()
sys.stdout.write('forbidden holder stdout')
sys.stderr.write('forbidden holder stderr')
sys.stdout.flush()
sys.stderr.flush()
Path('record-args').write_text(json.dumps(sys.argv[1:]))
Path('record-start').touch()
time.sleep(40)
"""
bridge = """
import os, sys
from pathlib import Path
assert sys.argv == ['./bridge','101','102','103','104']
Path('bridge-pid').write_text(str(os.getpid()))
if os.environ['CASE'] == 'ready':
    import time
    end = time.monotonic() + 5
    while not Path('record-start').exists():
        assert time.monotonic() < end, 'nobody keeps the card in its mode for calls'
        time.sleep(0.01)
def send(reply):
    sys.stdout.buffer.write(reply)
    sys.stdout.buffer.flush()
send(b'L')
for cmd, reply in zip(b'omu', b'PMU'):
    assert sys.stdin.buffer.read(1) == bytes([cmd])
    send(bytes([reply]))
assert sys.stdin.buffer.read(1) == b'q'
assert not Path('record-stop').exists()
"""


def check(case, initial, code):
    with tempfile.TemporaryDirectory(dir=runner.parent) as temp:
        work = Path(temp)
        for name, script in [("dump", dump), ("record", record), ("bridge", bridge)]:
            if case == f"missing-{name}":
                continue
            path = work / name
            path.write_text("#!" + sys.executable + " -ISB\n" + guard + script)
            path.chmod(0o700)
        (work / "pair.json").write_text(json.dumps(pair))
        (work / "initial.json").write_text(json.dumps(initial))
        with (work / "initial.json").open() as marker:
            extra = fcntl.fcntl(marker, fcntl.F_DUPFD_CLOEXEC, 80)
        start = time.monotonic()
        with os.fdopen(extra, "rb"), subprocess.Popen(
                [*prefix, runner, "--synthetic", case], cwd=work,
                env={"CASE": case, "SYNTHETIC_FD": str(extra)}, pass_fds=(extra,),
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                out, err = proc.communicate(b"omuq", timeout=30)
            except subprocess.TimeoutExpired:
                proc.kill()
                raise
            elapsed = time.monotonic() - start
            assert proc.returncode == code, (case, proc.returncode, err)
            assert not err, (case, err)
            if code == 0:
                assert int((work / "bridge-pid").read_text()) == proc.pid
                assert out == b"LPMU", (case, out)
            else:
                assert out == b"" and not (work / "bridge-pid").exists()
        if case in {"root", "args"}:
            assert not (work / "dumps").exists()
        if case in {"switch", "busy", "never-switch", "bad-json-after-hold", "ready"}:
            args = json.loads((work / "record-args").read_text())
            assert args == ["--target", target, "--rate", "16000", "--channels", "1",
                            "--media-role", "Communication", "/dev/null"]
        else:
            assert not (work / "record-start").exists(), case
        if case == "busy":
            assert 1.9 <= elapsed < 8, elapsed
        if case in {"switch", "busy", "ready"}:
            assert (work / "dumps").stat().st_size >= (1 if case == "ready" else 3)
            end = time.monotonic() + 2
            while not (work / "record-stop").exists() and time.monotonic() < end:
                time.sleep(0.01)
            assert (work / "record-stop").exists(), "holder must receive SIGTERM on bridge exit"
        if case == "bad-json-after-hold":
            assert (work / "dumps").stat().st_size == 2
        if case in {"timeout", "early-eof"}:
            assert 1.9 <= elapsed < 4, elapsed
        if case == "never-switch":
            assert 12 <= elapsed < 18, elapsed
        print(f"PASS {case}")


check("root", pair, 2)
check("args", pair, 2)
check("direct", pair, 0)
# The card is in its mode for calls already, and somebody has to keep it there.
check("ready", virtual + pair, 0)
check("switch", virtual, 0)
check("busy", virtual, 0)
check("ambiguous", virtual * 2, 1)
check("bad-shape", virtual + [{"type": "PipeWire:Interface:Node"}], 1)
check("bad-json-after-hold", virtual, 1)
check("missing-record", virtual, 1)
for failure in ("missing-dump", "missing-bridge", "partial", "error", "size",
                "timeout", "early-eof"):
    check(failure, pair, 1)
check("never-switch", virtual, 1)
