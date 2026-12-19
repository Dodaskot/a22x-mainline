"""Differential CallAudio test with real libcallaudio and two private buses."""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

import dbus
from gi.repository import GLib

from callaudio_fixture import AUDIO, CTL, MM, PROPS, ROOT
from private_fixture import fixture, launch, stop, INTROSPECT
from runner import command, executable, HERE, SYSROOT

CA = "org.mobian_project.CallAudio"
PATH = "/org/mobian_project/CallAudio"
PROGRAM = executable("a22x-callaudio")
COMMIT = "5b4d0051c9aa99db8915b56e1b30dbd45ccfc008"
SOURCE = "packaging/a22x/modem-userspace/root-usr/lib/a22x/lib/a22x-modem/a22x-callaudio"
PY_SHA = "1a36f70c3daac2b25bd8f4df989f6e8c8ab71388d7d9a5bd29638d7725cee1ae"
UPSTREAM = {
    "callaudiocli": "c47f7d407cdfb3fa1aad2dab0f1ba238c94cdfb1b491bc9a5c628d8c58e9c1b7",
    "libcallaudio-0.1.so.0": "04a5ef619968a3926f3bb07d1b80550dd8b36da80a01aaea2048c1968e4ea87d",
    "libcallaudio.h": "211c423fc24d328f99eb3e965913f5f4c7268c010eeb643f533b138611448d0b",
    "libcallaudio-enums.h": "bd224688f44ec72154e80fe41c073a9bad9ac2bb5fa24bb92fda7ac0db6ace90",
}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def prepare(root, lib):
    for name, digest in UPSTREAM.items():
        assert sha(lib / name) == digest
    source = subprocess.check_output(["git", "-C", HERE, "cat-file", "blob", COMMIT + ":" + SOURCE])
    assert hashlib.sha256(source).hexdigest() == PY_SHA
    (root / "reference").write_bytes(source)
    flags = subprocess.check_output(["pkg-config", "--cflags", "--libs", "gio-2.0"], text=True).split()
    subprocess.run(["gcc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror",
                    "-Wno-deprecated-declarations", "-I", lib, HERE / "tests/callaudio_client.c",
                    lib / "libcallaudio-0.1.so.0", *flags, "-o", root / "client"], check=True)


def until(test):
    deadline = time.monotonic() + 5
    while not test():
        assert time.monotonic() < deadline
        time.sleep(.005)


def pump():
    context = GLib.MainContext.default()
    while context.pending():
        context.iteration(False)


def sample(pid):
    path = Path("/proc") / str(pid)
    memory = {row.split(":")[0]: int(row.split()[1]) for row in
              (path / "smaps_rollup").read_text().splitlines() if row.startswith(("Pss:", "Rss:"))}
    return dict(cpu_ns=sum(int((task / "schedstat").read_text().split()[0])
                           for task in (path / "task").iterdir()), **memory)


class Pair:
    def __init__(self, root, s, t):
        self.root, self.s, self.t = root, s, t
        self.env = dict(t.environment, DBUS_SESSION_BUS_ADDRESS=s.address,
                        HOME=str(root), XDG_RUNTIME_DIR=str(root), XDG_CACHE_HOME=str(root),
                        GSETTINGS_BACKEND="memory", LC_ALL="C")
        assert s.address != t.address
        for address in (s.address, t.address):
            assert re.fullmatch(r"unix:path=/tmp/a22x-v5-bus-[A-Za-z0-9_]{6,}/bus", address)
        self.provider, self.owner = launch([sys.executable, "-IB", str(HERE / "tests/callaudio_fixture.py")],
                                           self.env)
        assert t.bus.get_name_owner(MM) == self.owner
        self.argv = command(PROGRAM) + ["--session-socket", str(s.socket), "--system-socket",
                                        str(t.socket), "--mm-owner", self.owner, "--mm-pid",
                                        str(self.provider.pid)]
        self.service = None

    def start(self, python=False):
        before = time.monotonic_ns()
        if python:
            self.service = subprocess.Popen([sys.executable, "-IB", self.root / "reference"], env=self.env,
                                            stdout=subprocess.PIPE)
            until(lambda: self.s.bus.name_has_owner(CA))
        else:
            self.service, ready = launch(self.argv, self.env)
            assert ready == "READY"
        assert not self.s.bus.name_has_owner(MM) and not self.t.bus.name_has_owner(CA)
        return (time.monotonic_ns() - before) // 1000

    def call(self, method, signature="", *args, iface=CA):
        return self.s.call(CA, PATH, iface, method, signature, *args)

    def state(self):
        values = self.call("GetAll", "s", CA, iface=PROPS)
        assert sorted(values) == ["AudioMode", "MicState", "SpeakerState"]
        assert all(type(v) is dbus.UInt32 for v in values.values())
        return tuple(int(values[k]) for k in ("AudioMode", "SpeakerState", "MicState"))

    def step(self, action=""):
        return self.t.call(self.owner, ROOT, CTL, "Step", "s", action)

    def log(self, python=False):
        history = self.step()
        for name, _, destination, auto in history:
            assert name in ("GetAll", "SetSpeaker", "SetMute")
            assert destination == (MM if python else self.owner)
            if not python:
                assert not auto
        return [(str(name), str(value)) for name, value, _, _ in history if name != "GetAll"]

    def denied(self, args):
        result = subprocess.run(args, env=self.env, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, timeout=8)
        assert result.returncode == 73 and not result.stdout
        assert result.stderr.strip() == b"a22x-callaudio: session unavailable"

    def signals(self):
        self.state()
        pump()
        output, self.s.signals = self.s.signals, []
        selected = []
        for path, iface, member, signature, args in output:
            if iface == PROPS and member == "PropertiesChanged":
                assert signature == "sa{sv}as" and path == PATH and args[0] == CA and not args[2]
                assert all(type(v) is dbus.UInt32 for v in args[1].values())
                selected.append(sorted((str(k), int(v)) for k, v in args[1].items()))
        return selected


@contextlib.contextmanager
def pair(root, *, conflict=None, stock=False):
    with fixture(start=False, activatable=conflict) as session, \
         fixture(start=False, activatable=MM if stock else None) as system:
        p = Pair(root, session, system)
        try:
            yield p
        finally:
            if p.service:
                stop(p.service)
            stop(p.provider)


def common(root, lib, python):
    with pair(root) as p:
        startup = p.start(python)
        xml = ET.fromstring(p.call("Introspect", iface=INTROSPECT))
        interface, = xml.findall(f"interface[@name='{CA}']")
        shapes = sorted((m.attrib["name"], "".join(a.attrib["type"] for a in m.findall("arg")
                        if a.attrib["direction"] == "in"), "".join(a.attrib["type"] for a in m.findall("arg")
                        if a.attrib["direction"] == "out")) for m in interface.findall("method"))
        assert shapes == [("EnableSpeaker", "b", "b"), ("MuteMic", "b", "b"), ("SelectMode", "u", "b")]
        properties = sorted((m.attrib["name"], m.attrib["type"], m.attrib["access"])
                            for m in interface.findall("property"))
        assert properties == [(name, "u", "read") for name in ("AudioMode", "MicState", "SpeakerState")]
        assert p.state() == (0, 0, 1)
        assert not p.call("SelectMode", "u", 255)
        assert not p.signals() and not p.log(python)
        env = dict(p.env, LD_LIBRARY_PATH=str(lib))
        cli = subprocess.check_output([lib / "callaudiocli", "--status"], env=env, text=True, timeout=8)
        assert cli.strip()
        assert subprocess.check_output([root / "client"], env=env, text=True, timeout=12).strip() == "CALLAUDIO_CLIENT_OK"
        assert p.state() == (0, 0, 1)
        sequence = [("SetSpeaker", "1"), ("SetMute", "1"), ("SetSpeaker", "0"), ("SetMute", "0")]
        assert p.log(python) == sequence
        signals = p.signals()
        assert signals == [[("AudioMode", 1)], [("SpeakerState", 1)], [("MicState", 0)],
                           [("MicState", 1), ("SpeakerState", 0)], [("AudioMode", 0)]]
        p.step("reject")
        assert not p.call("EnableSpeaker", "b", True)
        assert p.state() == (0, 0, 1) and not p.signals()
        a = sample(p.service.pid)
        time.sleep(.20)
        b = sample(p.service.pid)
        for _ in range(32):
            assert p.call("SelectMode", "u", 1)
            assert p.call("EnableSpeaker", "b", True)
            assert p.call("MuteMic", "b", True)
            assert p.call("SelectMode", "u", 0)
        c = sample(p.service.pid)
        assert p.log(python) == sequence + sequence[:1] + sequence * 32
        assert p.state() == (0, 0, 1)
        return dict(startup_us=startup, rss_kib=c["Rss"], pss_kib=c["Pss"],
                    idle_cpu_ns=b["cpu_ns"]-a["cpu_ns"], active_cpu_ns=c["cpu_ns"]-b["cpu_ns"],
                    calls=128, forwarded=133, cli=cli.strip(), notifications=signals)


def fails(p, error, *args, **kwargs):
    try:
        p.call(*args, **kwargs)
    except dbus.DBusException as exc:
        assert exc.get_dbus_name() == "org.freedesktop.DBus.Error." + error, exc
    else:
        raise AssertionError("request should not be accepted")


def qualify(root):
    with pair(root) as p:
        p.start()
        p.denied(p.argv)
        fails(p, "InvalidArgs", "EnableSpeaker", "u", 1)
        fails(p, "InvalidArgs", "MuteMic", "bb", True, False)
        fails(p, "InvalidArgs", "SelectMode", "t", 1)
        fails(p, "UnknownMethod", "SetBluetooth", "b", True)
        fails(p, "PropertyReadOnly", "Set", "ssv", CA, "AudioMode", dbus.UInt32(1), iface=PROPS)
        fails(p, "UnknownProperty", "Get", "ss", CA, "Other", iface=PROPS)
        ignored = dbus.lowlevel.MethodCallMessage(CA, PATH, CA, "MuteMic")
        ignored.append(True, signature="b")
        ignored.set_no_reply(True)
        p.s.bus.send_message(ignored)
        assert p.state() == (0, 0, 1) and not p.log()
        p.step("external")
        until(lambda: p.state() == (0, 0, 0))
        p.step("unavailable")
        until(lambda: p.state() == (0, 0, 255))
        p.step("restore")
        until(lambda: p.state() == (0, 0, 1))
        assert not p.log()
        p.step("unchanged")
        assert not p.call("EnableSpeaker", "b", True) and p.state() == (0, 0, 1)
        assert p.call("SelectMode", "u", 1)
        assert p.call("EnableSpeaker", "b", True)
        assert p.call("MuteMic", "b", True)
        p.step("reject")
        assert not p.call("SelectMode", "u", 0)
        assert p.state() == (0, 1, 1)
        assert p.log() == [("SetSpeaker","1"), ("SetSpeaker","1"), ("SetMute","1"),
                           ("SetSpeaker","0"), ("SetMute","0")]
        p.step("swap")
        assert p.service.wait(timeout=6) == 73 and not p.s.bus.name_has_owner(CA)
        assert len(p.log()) == 5
    with pair(root) as p:
        p.start()
        p.step("replace")
        fails(p, "Failed", "SelectMode", "u", 0)
        assert p.service.wait(timeout=6) == 73 and not p.s.bus.name_has_owner(CA)
        assert p.log() == [("SetSpeaker", "0")]
    with pair(root) as p:
        p.start()
        p.step("hold")
        now = time.monotonic()
        fails(p, "Failed", "MuteMic", "b", True)
        assert p.service.wait(timeout=6) == 73 and not p.s.bus.name_has_owner(CA)
        assert time.monotonic() - now >= 2.8
        p.step("release")
        assert p.log() == [("SetMute", "1")]
    with pair(root) as p:
        p.step("bad")
        p.denied(p.argv)
        p.step("restore")
        p.denied(p.argv[:-1] + [str(os.getpid())])
        p.denied(p.argv[:-3] + [":1.999999", *p.argv[-2:]])
        p.denied(p.argv[:-7] + [str(p.t.socket), *p.argv[-6:]])
        p.denied(command(PROGRAM))
        assert p.s.bus.request_name(CA, dbus.bus.NAME_FLAG_DO_NOT_QUEUE) == 1
        p.denied(p.argv)
        assert not p.log()
    for conflict, stock in ((CA, False), (None, True)):
        with pair(root, conflict=conflict, stock=stock) as p:
            p.denied(p.argv)
            assert not p.log()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--lib", required=True, type=Path)
    lib = parser.parse_args().lib.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="a22x-audio-", dir="/tmp") as directory:
        root = Path(directory)
        prepare(root, lib)
        python = common(root, lib, True)
        rust = common(root, lib, False)
        for key in ("cli", "calls", "forwarded", "notifications"):
            assert python[key] == rust[key]
        qualify(root)
        print(json.dumps(dict(result="OFFLINE_PASS", physical="NOT_RUN", desktop="NOT_RUN",
                              system_bus="private synthetic", session_bus="private libcallaudio",
                              architecture="arm64 QEMU-user" if SYSROOT else "x86_64", revision=COMMIT,
                              source=PY_SHA, elf=sha(PROGRAM), upstream=UPSTREAM, python=python, rust=rust,
                              unknown_retries=0, mid_reset_replacement_writes=1, auto_activations=0),
                         sort_keys=True))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    main()
