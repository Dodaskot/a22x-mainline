# SPDX-License-Identifier: GPL-2.0-or-later
"""Two real oFono units with one fake, read-only MM in a throwaway ARM64 guest."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

LAB = Path("/lab")
HERE = LAB / "portable/tests"
if (not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode
        or Path(__file__).resolve() != HERE / "ofono_pair_vm.py"
        or os.geteuid() != 0 or os.uname().machine != "aarch64"
        or Path("/proc/device-tree/model").read_bytes() != b"linux,dummy-virt\0"
        or Path("/proc/1/comm").read_text().strip() != "systemd"
        or Path("/etc/hostname").read_text().strip() != "a22x-debian-lab"
        or (LAB / "native-test-only").read_bytes() != b"Synthetic Authority1 guest\n"
        or (LAB / "pair-only").read_bytes() != b"Isolated two-unit trial\n"
        or {x.name for x in Path("/sys/class/net").iterdir()} != {"lo"}):
    raise SystemExit("isolated stock ARM64 Debian test guest required")

sys.path.insert(0, str(HERE.parent))
import runtime as rt
from gi.repository import Gio, GLib

UNITS = Path("/run/systemd/system")
SELECTED = Path("/") / rt.SELECTED
PROGRAM = SELECTED / rt.p.NATIVE_BINARY
READY = Path("/") / rt.NATIVE_READY
PREPARED, ACTIVE = (Path("/") / f for f in rt.NATIVE_LOCKS)
COUNTERS = Path("/run/lab-authority1")
ID = 23456
PY = "a22x-ofono.service"
RS = rt.NATIVE_UNIT
MM = rt.DAEMON_UNIT
HELPER = LAB / "native/vm_owner.py"
SOC = "/run/dbus/system_bus_socket"
if sys.argv[1:] not in ([], ["--rust6"]):
    raise SystemExit("unknown guest profile")
ELF = ("53ff43c8e0b604438eab163e36942195db8af3de15939a5154bd375efe48c658" if sys.argv[1:]
       else "3263e1a1ca31b3296daabf517c66947a689fb83c5c89d28ff28fec0d2d24cf0d")
BUS = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)


def digest(path):
    assert not path.is_symlink() and path.is_file()
    return hashlib.sha256(path.read_bytes()).hexdigest()


def command(*args, expected=0, **kwargs):
    proc = subprocess.run(args, timeout=100, capture_output=True, **kwargs)
    if proc.returncode != expected:
        print("PAIR_FAILURE", args[:2], proc.returncode, proc.stderr[-250:], flush=True)
        raise SystemExit(1)
    return proc.stdout


def control(action, unit=None):
    assert (unit in {MM, PY, RS} and action in {"start", "stop"}) or (
        unit is None and action == "daemon-reload")
    command("/usr/bin/systemctl", "--system", "--no-ask-password", action, *([unit] if unit else []))


def bus(method, name):
    return BUS.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                         method, GLib.Variant("(s)", (name,)), None,
                         Gio.DBusCallFlags.NO_AUTO_START, 10000, None).unpack()[0]


def pair(names, native="inactive"):
    assert rt.native_layout(Path("/"), 0)
    fields = ("Id", "LoadState", "ActiveState", "FragmentPath", "DropInPaths", "Type", "BusName")
    rows = {r[0]: r[1:] for r in rt.unit_records(names, *fields)}
    assert rows == {PY: ("loaded", "inactive", str(UNITS / PY), "", "dbus", rt.OFONO),
                    RS: ("loaded", native, str(UNITS / RS), "", "exec", "")}, rows


def provision():
    paths = (SELECTED, READY.parents[1], PREPARED, ACTIVE, COUNTERS, Path("/etc/a22x/runtime.json"))
    assert not any(os.path.lexists(x) for x in paths)
    for service in (PY, RS, MM):
        for base in (UNITS, Path("/etc/systemd/system"), Path("/usr/lib/systemd/system")):
            assert not os.path.lexists(base / service)
    assert not Path("/usr/bin/nmcli").exists()
    assert not bus("NameHasOwner", rt.MM) and not bus("NameHasOwner", rt.OFONO)
    assert digest(LAB / "native" / PROGRAM.name) == ELF
    assert digest(HERE.parent / "ofono_ready.py") == rt.NATIVE_READY_SHA256
    assert digest(HELPER) == (LAB / "synthetic.sha256").read_text().strip()
    COUNTERS.mkdir(mode=0o700)
    PROGRAM.parent.mkdir(parents=True)
    READY.parent.mkdir(parents=True)
    for marker in ("ofono.enabled", "ofono.native"):
        (SELECTED / marker).write_bytes(b"1\n")
        (SELECTED / marker).chmod(0o644)
    shutil.copyfile(LAB / "native" / PROGRAM.name, PROGRAM)
    PROGRAM.chmod(0o755)
    shutil.copyfile(HERE.parent / "ofono_ready.py", READY)
    READY.chmod(0o644)
    assert digest(PROGRAM) == ELF
    UNITS.mkdir(exist_ok=True)
    for unit, pin in rt.NATIVE_UNITS.items():
        template = HERE.parent / "units" / (unit + ".in" if unit == RS else unit)
        assert digest(template) == pin
        shutil.copyfile(template, UNITS / unit)
    (UNITS / MM).write_text("""[Unit]
Description=Read-only synthetic two-line authority
After=dbus.service
Requisite=dbus.service
[Service]
Type=dbus
BusName=org.freedesktop.ModemManager1
ExecStart=/usr/bin/python3 -IB /lab/native/vm_owner.py --provider
Restart=no
NoNewPrivileges=yes
CapabilityBoundingSet=
PrivateDevices=yes
PrivateTmp=yes
ProtectSystem=strict
ReadWritePaths=/run/lab-authority1
RestrictAddressFamilies=AF_UNIX
""")
    control("daemon-reload")
    pair((PY, RS))
    control("daemon-reload")
    pair((RS, PY))
    # Retain both inactive units for reliable ConditionResult observations.
    for name in (RS, PY):
        BUS.call_sync("org.freedesktop.systemd1", "/org/freedesktop/systemd1",
                      "org.freedesktop.systemd1.Manager", "RefUnit", GLib.Variant("(s)", (name,)),
                      None, Gio.DBusCallFlags.NO_AUTO_START, 10000, None)
    pair((PY, RS))
    print("PAIR_LOADED_BOTH_ORDERS", flush=True)


def checks():
    control("start", MM)
    peer = bus("GetNameOwner", rt.MM)
    pid = bus("GetConnectionUnixProcessID", peer)
    assert rt.unit_fields(MM, "MainPID", "ActiveState") == (str(pid), "active")
    # Negative case. Neither adapter is eligible before --prepare.
    for unit in (PY, RS):
        control("start", unit)
        assert rt.unit_fields(unit, "ConditionResult", "MainPID") == ("no", "0")
    pair((PY, RS))
    assert not bus("NameHasOwner", rt.OFONO)
    assert not ACTIVE.exists() and not PREPARED.exists()
    print("PAIR_BOTH_BLOCKED_BEFORE_PREPARE", flush=True)
    assert command(PROGRAM, "--prepare", "--bus-socket", SOC, "--mm-owner", peer,
                   "--mm-pid", str(pid), "--client-uid", str(ID)) == b"PREPARED\n"
    assert PREPARED.exists() and not ACTIVE.exists()
    control("start", RS)
    pair((RS, PY), "active")
    owner = bus("GetNameOwner", rt.OFONO)
    adapter_pid = bus("GetConnectionUnixProcessID", owner)
    assert rt.unit_fields(RS, "MainPID", "NRestarts") == (str(adapter_pid), "0")
    assert (Path("/proc") / str(adapter_pid) / "exe").samefile(PROGRAM)
    assert not PREPARED.exists() and ACTIVE.is_file()
    # Existing org.ofono alone must not make an unrelated process look ready.
    command("/usr/bin/python3", "-IB", READY, str(pid), expected=1)
    command("/usr/bin/python3", "-IB", READY, str(adapter_pid))
    control("start", PY)
    assert rt.unit_fields(PY, "ConditionResult", "MainPID") == ("no", "0")
    pair((PY, RS), "active")
    assert bus("GetNameOwner", rt.OFONO) == owner
    print("PAIR_EXACT_PID_ONLY", flush=True)
    assert command(sys.executable, "-IB", HELPER, "--client", user=ID, group=ID, extra_groups=[],
                   env={"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C"}) == b"SLOTS=2\n"
    assert bus("GetNameOwner", rt.OFONO) == owner
    print("PAIR_SYNTHETIC_CLIENT_OK", flush=True)
    control("stop", RS)
    assert not bus("NameHasOwner", rt.OFONO) and ACTIVE.exists()
    pair((RS, PY))
    control("start", PY)
    assert rt.unit_fields(PY, "ConditionResult", "MainPID") == ("no", "0")
    assert command(PROGRAM, "--retire", "--bus-socket", SOC,
                   "--acknowledge-quiescent") == b"RETIRED\n"
    rt.native_idle(Path("/"), 0)
    assert not bus("NameHasOwner", rt.OFONO) and bus("GetNameOwner", rt.MM) == peer
    assert bus("GetConnectionUnixProcessID", peer) == pid
    control("stop", MM)
    assert not bus("NameHasOwner", rt.MM)
    counts = {x.name: x.stat().st_size for x in COUNTERS.iterdir()}
    print("PAIR_COUNTERS", json.dumps(counts, sort_keys=True), flush=True)
    assert set(counts) == {"reads"} and counts["reads"] >= 20
    print("PAIR_OFFLINE_PASS", json.dumps(dict(program=ELF, services=rt.NATIVE_UNITS,
          readiness=rt.NATIVE_READY_SHA256, pinned_reads=counts["reads"], invoke=0,
          slots=2, transport="none", selected_uid=ID, retired=True, physical="NOT_RUN")), flush=True)


if __name__ == "__main__":
    os.umask(0o022)
    provision()
    checks()
