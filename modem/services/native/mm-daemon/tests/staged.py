"""Synthetic n084 inputs and two real Rust processes on one ephemeral bus."""
import contextlib
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE.parent / "tests"))

from private_fixture import fixture, launch, stop, MM, MROOT, OF, OM, REG, MODEM, SIM
from runner import command, SYSROOT

PROGRAM = HERE / "target" / ("aarch64-unknown-linux-gnu/release" if SYSROOT else "release") / "a22x-modemd"
EXT = "org.a22x.ModemAuthority1"
SIMPLE = MM + ".Modem.Simple"
M1, M2 = [MROOT + "/Modem/" + str(i) for i in range(2)]
S1, S2 = [MROOT + "/SIM/" + str(i) for i in range(2)]
RUN = 41333789012
FIRST = RUN // 1000000
DBUS = "org.freedesktop.DBus"
PINS = {
    "a22x-ofono-owner": ("22c1e8ca9d8760a1b8cf8b938242ce1e6865cd7bd4bc866cf17a86d0f12cf06c",
                          "78f6aa69d36cc7bbdef4a72f4dd7dff06d5b6f0ae20656aac73609a9382e34e8"),
    "a22x-mm-check": ("f9521fa5dc7285d4890267325a7c2fec278f39b5d256e92db753bc841c590e2f",
                      "ebb87ec3fbb05bbf016f3653bd2c25f352ffa6ef375365303ca930d18e6d1cf1"),
}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write(path, text):
    temp = path.with_suffix(".writing")
    with temp.open("xb") as file:
        os.fchmod(file.fileno(), 0o600)
        file.write(text.encode("ascii"))
    temp.replace(path)


def state(root, *, run=RUN, registration=12, domain=3, code=2, act=33, scg=0, stop=0):
    write(root / "state",
          f"stop={stop} finished=0 error=0 blocked=0 t_first={(run // 1000000) % (1 << 32)}\n"
          f"d17q_v=1 d17d_v=1 d17e_run={run} d17d_run={run}\n"
          f"registered={registration} domain={domain} state={code} act={act} scg={scg} rsrp=-92 nr_rsrp=0\n"
          "call=0xabc fs_total=18446744073709551615\n")


def card(root, *, status="READY", event=2):
    latest = "INIT_COMPLETE" if status == "READY" else status
    write(root / "sim-card-status", f"SIM1 {status} events={event} latest={latest} query={status}\n"
          "SIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n")


def secondary(root, *, epoch=5, boundary=9, status="READY", cs=6, ps=6, act=33,
              event=None, run=RUN):
    event = event or boundary + 2
    if status != "READY":
        cs = ps = -1
    cs_event = event - 1 if cs >= 0 else 0
    ps_event = event if ps >= 0 else 0
    write(root / "sim2_v2", f"version=2 run_ns={run} channel=195 boundary={boundary} "
          f"card_event={boundary} cs_event={cs_event} ps_event={ps_event} epoch={epoch} "
          f"events={max(boundary, cs_event, ps_event)} status={status} cs={cs} ps={ps} "
          f"cs_act={act if cs >= 0 else -1} ps_act={act if ps >= 0 else -1}\n")


def prepare(f, program=PROGRAM):
    root = f.socket.parent / "n084"
    root.mkdir(mode=0o700)
    assert f.environment["DBUS_SESSION_BUS_ADDRESS"] == f.environment["DBUS_SYSTEM_BUS_ADDRESS"] == f.address
    assert f.address == "unix:path=" + str(f.socket) and f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    state(root)
    card(root)
    secondary(root)
    f.command = command(program) + ["--private-socket", str(f.socket), "--t-first", str(FIRST)]
    return root


@contextlib.contextmanager
def pair(program=PROGRAM):
    with fixture(start=False) as f:
        root = prepare(f, program)
        start = time.monotonic_ns()
        f.start()
        f.start_us = (time.monotonic_ns() - start) // 1000
        assert f.bus.name_has_owner(MM) and not f.bus.name_has_owner(OF)
        assert not f.bus.name_has_owner("org.a22x.Replay1")
        yield f, root


def snapshot(f):
    version, lines, children = f.mm(MROOT, EXT, "GetSnapshot")
    assert version == 1 and str(lines.signature) == "o(outu)" and str(children.signature) == "o(utb)"
    return lines, children


def owner_cmd(f, directory, name):
    program = directory / ("arm64" if SYSROOT else "") / name
    assert sha(program) == PINS[name][int(bool(SYSROOT))]
    owner = f.bus.get_name_owner(MM)
    pid = f.call(DBUS, "/org/freedesktop/DBus", DBUS, "GetConnectionUnixProcessID", "s", owner)
    assert pid == f.service.pid
    return command(program) + ["--bus-socket", str(f.socket), "--mm-owner", str(owner), "--mm-pid", str(pid)]


@contextlib.contextmanager
def adapter(f, directory):
    argv = owner_cmd(f, directory, "a22x-ofono-owner") + ["--client-uid", str(os.getuid())]
    process, ready = launch(argv, f.environment)
    try:
        assert ready == "READY" and f.bus.name_has_owner(OF)
        yield process
    finally:
        stop(process)


def wait(check, timeout=5.0):
    deadline = time.monotonic() + timeout
    while not check():
        assert time.monotonic() < deadline
        time.sleep(.025)


def refused(f, *, boundary=False):
    denied = subprocess.run(f.command, env=f.environment, capture_output=True, timeout=6)
    assert denied.returncode == 73 and not denied.stdout
    special=b"a22x-modemd: inbox has no empty generation boundary\n" if boundary else b""
    assert denied.stderr == special+b"a22x-modemd: service unavailable\n"


def client(f, scripts, name, *args):
    assert f.environment["DBUS_SESSION_BUS_ADDRESS"] == f.environment["DBUS_SYSTEM_BUS_ADDRESS"] == f.address
    assert f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    result = subprocess.run([sys.executable, "-IB", "-", *args], input=scripts[name],
                            env=f.environment, capture_output=True, timeout=8)
    assert result.returncode == 0, (name, result.returncode, result.stderr[-250:])
    return result.stdout.decode()


def script_output(f):
    return {str(props["Name"]): str(path) for path, props in f.of("/", "Manager", "GetModems")}
