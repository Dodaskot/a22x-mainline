"""Synthetic-only parity and process harness for a22x-sim 0.2.1."""
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import select
import stat
import subprocess
import tempfile
import types

from runner import HERE, command, executable

COMMIT = "86d02b1ee86b895226685000fb2016bd4f87c94b"
SOURCE = "packaging/a22x/modem-userspace/root-usr/lib/a22x/bin/a22x-sim"
SHA = "85ce2d6c8decf59b766ce825d7d1bc4cbb5e8a929a153381516c3ad4cbb9f6dc"
BOOT = "12345678-1000-4000-8000-0123456789ab"
SYNTHETIC_PROOF = b'{"verified_at_utc":"2026-01-02T03:04:05.000+00:00","source":"synthetic"}\n'
PRESENCE = b"SIM1 card_type=REPORTED identifier=READ\nSIM2 card_type=NO_REPORT identifier=NO_REPORT\n"
STATUS = (b"SIM1 READY events=2 latest=INIT_COMPLETE query=READY\n"
          b"SIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n")
UICC = (b"SIM1 state=FILE_READ apps_sent=0 apps_reply=0 file_sent=1 file_reply=1 "
        b"sw1=144 sw2=0 terminal=1 tx_attempted=1\n")
ATR = b"SIM1 state=VALID bytes=14 convention=DIRECT source=LIVE\n"
RUNTIME = b"enabled=1 attempted=1 result=0 finished=0 extra=17\n"
NAMES = ("sim-card-presence", "sim-card-status", "sim-uicc-file", "sim-atr", "service-continuity")
VALUES = (PRESENCE, STATUS, UICC, ATR, RUNTIME)
ROOTFILES = ("run/a22x-sim/current.json", "var/lib/a22x-sim/last-read.json",
             "var/lib/a22x-sim/uicc-file.json", "var/lib/a22x-sim/atr.json")
ORACLE = executable("examples/sim_oracle")
PROGRAM = executable("a22x-sim")


def source():
    raw = subprocess.check_output(["git", "-C", HERE, "cat-file", "blob", COMMIT + ":" + SOURCE])
    assert hashlib.sha256(raw).hexdigest() == SHA
    return raw


def reference(raw):
    assert hashlib.sha256(raw).hexdigest() == SHA
    module = types.ModuleType("sim_reference")
    exec(compile(raw, SOURCE, "exec"), module.__dict__)
    return module


def instant(ns):
    return f"2026-01-02T03:04:{ns // 1_000_000_000 % 60:02}.{ns // 1_000_000 % 1000:03}+00:00"


class Tree:
    def __init__(self, path):
        self.root = root = Path(path)
        assert root.parent == Path("/tmp") and root.name.startswith("a22x-sim-lab-")
        self.boot = root / "proc/sys/kernel/random/boot_id"
        self.driver = root / "sys/kernel/debug/a22x_ccci_runtime_probe"
        self.rust = [root / name for name in ROOTFILES]
        self.python = [root / "reference" / name for name in ROOTFILES]
        self.proof = self.rust[1].parent / "physical-sim1.json"

    def setup(self):
        for path in [self.driver, self.boot.parent, *(p.parent for p in self.rust + self.python)]:
            path.mkdir(mode=0o755, parents=True, exist_ok=True)
        self.boot.write_text(BOOT + "\n")
        self.reset()

    def change(self, idx, data):
        file = self.driver / NAMES[idx]
        if data is None:
            file.unlink(missing_ok=True)
        else:
            file.write_bytes(data)

    def reset(self):
        for i, data in enumerate(VALUES):
            self.change(i, data)


@contextlib.contextmanager
def tree():
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="a22x-sim-lab-") as directory:
        test = Tree(directory)
        test.setup()
        yield test


class PythonCollector:
    def __init__(self, test, raw, *, measured=False):
        self.test = test
        self.module = m = reference(raw)
        self.boot = test.boot.read_text().strip()
        m.boot = lambda: self.boot
        if not measured:
            m.uptime = lambda: self.ns
            m.utc = lambda: instant(self.ns)
        self.current = m.LiveFile(test.python[0])
        self.last, self.uicc, self.atr = (m.load(file) for file in test.python[1:])
        self.parsed = {}

    def tick(self, ns):
        self.ns = ns
        m, paths = self.module, self.test.python
        sample = m.sample(self.test.driver, self.boot, self.parsed)
        self.last = m.preserve(sample, self.last, paths[1])
        self.uicc = m.preserve_uicc(sample, self.uicc, paths[2])
        self.atr = m.preserve_atr(sample, self.atr, paths[3])
        wrote = self.current.update(sample)
        delay = 100 if sample["state"] in ("LIVE", "NO_ENDPOINTS", "RUNTIME_ENDED", "LIFECYCLE_UNKNOWN") else 250
        return f"{int(wrote)} {delay}"

    def public(self, ns):
        self.ns = ns
        return self.module.public(self.test.driver, *self.test.python,
                                  physical_history=self.test.root / "reference/absent-proof.json")

    def human(self, value):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.module.render(value)
        return out.getvalue()


def read(proc, timeout=15):
    if not select.select([proc.stdout], [], [], timeout)[0]:
        raise TimeoutError("synthetic SIM collector")
    result = proc.stdout.readline()
    if not result:
        raise RuntimeError("collector exited", proc.wait(timeout=5), proc.stderr.read())
    return result.rstrip("\n")


def send(proc, text, timeout=15):
    proc.stdin.write(text + "\n")
    proc.stdin.flush()
    return read(proc, timeout)


@contextlib.contextmanager
def process(test, args=None):
    if args is None:
        args = command(ORACLE) + [str(test.root)]
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True) as proc:
        try:
            assert read(proc) == "READY"
            yield proc
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=3)


class Compare:
    def __init__(self, test, proc, raw):
        self.test, self.proc, self.raw = test, proc, raw
        self.python = PythonCollector(test, raw)
        self.samples, self.publications, self.views, self.atomic_files = 0, 0, 0, 0
        self.ns = 0

    def close(self):
        assert send(self.proc, "close 0") == "CLOSED"
        self.python = PythonCollector(self.test, self.raw)

    def tick(self, ns=None):
        self.ns = self.ns + 100_000_000 if ns is None else ns
        result = send(self.proc, f"sample {self.ns}")
        expected = self.python.tick(self.ns)
        assert result == expected, (self.samples, result, expected)
        self.samples += 1
        self.publications += int(result[0])
        for lhs, rhs in zip(self.test.rust, self.test.python):
            assert lhs.exists() == rhs.exists(), (lhs, rhs)
            if lhs.exists():
                assert stat.S_IMODE(lhs.stat().st_mode) == 0o644
                actual, expected = lhs.read_bytes(), rhs.read_bytes()
                assert actual == expected, (self.samples, lhs.name, actual, expected)
                self.atomic_files += 1
        return result

    def view(self, ns=None):
        ns = self.ns if ns is None else ns
        rust = json.loads(send(self.proc, f"json {ns}"))
        python = self.python.public(ns)
        assert rust == python, (self.views, rust, python)
        actual = bytes.fromhex(send(self.proc, f"text {ns}")).decode()
        expected = self.python.human(python)
        assert actual == expected, (actual, expected)
        self.views += 1
        return rust

    def stats(self):
        return dict(samples=self.samples, publications=self.publications, json_and_text=self.views,
                    files_compared=self.atomic_files)
