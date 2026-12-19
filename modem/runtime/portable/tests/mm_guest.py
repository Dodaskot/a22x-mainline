# SPDX-License-Identifier: GPL-2.0-or-later
"""Only a disposable QEMU ARM64 RAM guest. No real manager or transport.

The supplied guest-only Rust owner and the one Python fixture below are the
only programs executed from the synthetic snapshots. All consumers use an
already owned unique name and do not request activation.
"""
from pathlib import Path
import os
import struct
import subprocess
import sys
import time

LAB = Path("/lab")
MARKER = LAB / "native-test-only"
SELECTED = Path("/run/a22x-selected")
LOCK = Path("/run/a22x-selector.lock")
ROOT = Path("/")
PORTABLE = LAB / "portable"
GUEST_PIN = "df985982e7f8fc2af3065b182f40c40b4612e0f671159a2640dd7684a20f458f"
SOURCE = "75b5297eb7c1292786ba2fad80253894124a25c5"
CARGO_PIN = "ac4202cc291c335618cb058ada981b990503229eb7b74e2187c42ece45a83a1e"
RUN = "41333789012"
if (not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode
        or os.geteuid() != 0 or os.uname().machine != "aarch64"
        or Path(__file__) != PORTABLE / "tests/mm_guest.py"
        or Path("/proc/device-tree/model").read_bytes().rstrip(b"\0") != b"linux,dummy-virt"
        or Path("/proc/1/comm").read_bytes() != b"systemd\n"
        or set(os.listdir("/sys/class/net")) != {"lo"}
        or subprocess.check_output(["/usr/bin/stat", "-f", "-c", "%T", "/"]) != b"tmpfs\n"
        or MARKER.read_bytes() != b"Synthetic n084 guest\n"
        or (LAB / "mm-only").read_bytes() != b"Single disposable manager test\n"):
    raise SystemExit("disposable guest required")

sys.path.insert(0, str(PORTABLE))
import payload as p
import runtime as rt
from gi.repository import Gio, GLib

MM = rt.DAEMON_UNIT
BUS = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
SERVICE = "org.freedesktop.DBus"
MROOT = "/org/freedesktop/ModemManager1"
MEDIA = dict.fromkeys(p.MEDIA, b"synthetic guest data")
PYTHON = b"""from gi.repository import Gio, GLib
from pathlib import Path
import sys
assert Path('/lab/native-test-only').read_bytes() == b'Synthetic n084 guest\\n'
assert Path('/proc/device-tree/model').read_bytes().rstrip(b'\\0') == b'linux,dummy-virt'
assert not Path('/run/a22x-selected/mm.native').exists()
if Path('/lab/synthetic-early-exit').exists():
    raise SystemExit(73)
bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
reply = bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
                      'RequestName', GLib.Variant('(su)', ('org.freedesktop.ModemManager1', 4)),
                      GLib.VariantType.new('(u)'), Gio.DBusCallFlags.NO_AUTO_START, 8000, None)
assert reply.unpack() == (1,)
GLib.MainLoop().run()
"""


def call(method, name):
    return BUS.call_sync(SERVICE, "/org/freedesktop/DBus", SERVICE, method,
                         GLib.Variant("(s)", (name,)), None,
                         Gio.DBusCallFlags.NO_AUTO_START, 10000, None).unpack()[0]


def control(action, *, failure=False):
    assert action in {"start", "stop", "daemon-reload", "reset-failed"}
    unit = [] if action == "daemon-reload" else [MM]
    result = subprocess.run(["/usr/bin/systemctl", "--system", "--no-ask-password", action, *unit],
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=100)
    assert (result.returncode != 0) == failure, (action, result.returncode, result.stderr[-250:])


def put(file, content, mode=0o644):
    file.parent.mkdir(parents=True, exist_ok=True)
    with file.open("xb") as handle:
        handle.write(content)
        os.fchmod(handle.fileno(), mode)


def provider(base, version, *, fixtures=None):
    # Optional voice files are for ELF validation only. The guest has no transport.
    fixtures = fixtures or {}
    assert set(fixtures) <= {p.VOICE, p.BRIDGE, p.HFP_SELECT, "lib/a22x-modem/sms_store.sh"}
    for name in p.FILES_V2:
        content = b"# synthetic placeholder\n"
        if name in p.ELF_V2:
            content = (b"\x7fELF\x02\x01\x01".ljust(16, b"\0") +
                       struct.pack("<HHIQ", 3, 183, 1, 987) + bytes(32))
        if name == p.DAEMON:
            content = PYTHON
        put(base / name, fixtures.get(name, content), p.mode(name))
    image = p.assemble(base, version, owner=0, lint=True, schema=p.SCHEMA_V2)
    put(base / p.MANIFEST, image.manifest)
    return p.digest(image.manifest)


def setup(*, fixtures=None, inbox=None):
    assert not any(os.path.lexists(f) for f in (LOCK, SELECTED, ROOT / rt.BOOT, ROOT / rt.PACKAGE,
                  ROOT / rt.MM_UNIT, ROOT / rt.MM_STATE, "/etc/a22x/runtime.json"))
    assert not call("NameHasOwner", rt.MM)
    assert not call("NameHasOwner", rt.OFONO)
    boot, package = ROOT / rt.BOOT, ROOT / rt.PACKAGE
    pins = (provider(boot, "0.2.1+test.5", fixtures=fixtures),
            provider(package, "0.2.1+test.6", fixtures=fixtures))
    (ROOT / rt.MM_STATE).mkdir(mode=0o700)
    assert not os.listdir(ROOT / rt.MM_STATE)
    for name, value in MEDIA.items():
        put(boot / name, value, 0o600)
    for source, dest in (("runtime.py", "a22x-runtime.py"), ("payload.py", "payload.py"),
                         ("mm_dispatch.py", "mm_dispatch.py")):
        put(boot / "libexec" / dest, (PORTABLE / source).read_bytes())
    put(ROOT / rt.MM_GENERATION, (LAB / "synthetic-pair.py").read_bytes())
    put(boot / "share/dbus-1/system.d/a22x-modemd.conf", (PORTABLE / "policy/a22x-modemd.conf").read_bytes())
    profile = PORTABLE / ("profiles/mm-inbox-v2" if inbox else "profiles/mm-v2")
    put(ROOT / rt.MM_UNIT, (profile / MM).read_bytes())
    if inbox:
        put(ROOT / rt.STORE_PATH, (profile / rt.STORE_UNIT).read_bytes())
        put(ROOT / rt.WRITER_PATH, (LAB / "a22x-sms-writer").read_bytes(), 0o755)
    put(ROOT / rt.KICK_UNIT, (PORTABLE / "units/a22x-sim2-kick.service").read_bytes())
    put(ROOT / (rt.MM_UNIT + ".d") / rt.CONDITION,
        b"[Service]\nExecCondition=/bin/sh /run/a22x/libexec/a22x-layout %n\n")
    put(boot / "libexec/a22x-layout",
        b'test "$1" = a22x-modemd.service && test "$(cat /lab/mm-only)" = "Single disposable manager test"\n')
    # This dependency never touches a transport. The inbox test additionally
    # publishes a synthetic snapshot while PID 1 holds the downstream jobs.
    command = (b"/usr/bin/python3 -IB /lab/portable/tests/mm_inbox_guest.py --select"
               if inbox else b"/usr/bin/test -f /lab/mm-only")
    put(Path("/run/systemd/system/a22x-uapi.service"),
        b"[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=" + command + b"\n")
    raw = (LAB / "guest-elf").read_bytes()
    pin, source, lock, version = inbox or (GUEST_PIN, SOURCE, CARGO_PIN, p.MM_VERSION)
    assert p.digest(raw) == pin
    data = p.mm_descriptor(raw, source, lock, version=version)
    put(package / p.MM_DESCRIPTOR, data)
    put(package / p.MM_BINARY, raw, 0o755)
    rt.mm_ready(ROOT, 0, inbox=bool(inbox))
    control("daemon-reload")
    rt.mm_dispatch(ROOT, 0).service(rt, starting=False)
    assert subprocess.check_output([package / p.MM_BINARY, "--version"], timeout=8) == \
        f"a22x-modemd {version}\n".encode()
    print("MM_GUEST_SETUP", p.digest((ROOT / rt.MM_UNIT).read_bytes()), p.digest(data), flush=True)
    return *pins, p.digest(data)


def select(pins, number, *, manager):
    assert rt.unit_fields(MM, "ActiveState", "MainPID", "NRestarts") == ("inactive", "0", "0")
    assert not call("NameHasOwner", rt.MM)
    if SELECTED.exists():
        archive = Path(f"/run/guest-archive-{number}")
        archive.mkdir(mode=0o700)
        SELECTED.rename(archive / SELECTED.name)
        LOCK.rename(archive / LOCK.name)
    base, package, component = pins
    opt = rt.Choice("package", False, pin=package, mm_native_sha256=component) if manager else rt.Choice("boot", False)
    rt.check_names(opt)
    receipt = rt.snapshot(ROOT, 0, base, MEDIA, opt)
    assert rt.verify_snapshot(SELECTED, 0, MEDIA, boot_pin=base) == receipt
    assert receipt["schema"] == (p.MM_RECEIPT if manager else "a22x-selection-v1")
    assert not (SELECTED / "ofono.enabled").exists()
    assert (SELECTED / rt.MM_MARKER).exists() == manager
    assert rt.mm_dispatch(ROOT, 0).command(rt, ROOT, 0)[0] == (
        "/" + rt.SELECTED + "/" + p.MM_BINARY if manager else "/usr/bin/python3")
    return LOCK.read_bytes()


def owner(*, manager, store_check=None, during=None, start=None):
    if start is None:
        control("start")
    else:
        start()
    peer = call("GetNameOwner", rt.MM)
    pid = call("GetConnectionUnixProcessID", peer)
    assert call("GetConnectionUnixUser", peer) == 0
    assert rt.unit_fields(MM, "ActiveState", "MainPID", "NRestarts") == ("active", str(pid), "0")
    proc = Path("/proc") / str(pid)
    argv = (proc / "cmdline").read_bytes().rstrip(b"\0").decode().split("\0")
    assert argv == rt.mm_dispatch(ROOT, 0).command(rt, ROOT, 0, store_check=store_check)
    assert (proc / "exe").samefile(argv[0])
    if manager:
        assert argv[1:] == ["--service", "--run-ns", RUN]
        result = BUS.call_sync(peer, MROOT, "org.freedesktop.DBus.ObjectManager",
                               "GetManagedObjects", None, None, Gio.DBusCallFlags.NO_AUTO_START,
                               15000, None).unpack()[0]
        # ObjectManager enumerates modems. A SIM is a referenced object.
        modems = {path: interfaces[rt.MM + ".Modem"] for path, interfaces in result.items()
                  if rt.MM + ".Modem" in interfaces}
        assert len(modems) == 2
        version, lines, children = BUS.call_sync(
            peer, MROOT, "org.a22x.ModemAuthority1", "GetSnapshot", None, None,
            Gio.DBusCallFlags.NO_AUTO_START, 15000, None).unpack()
        assert version == 1 and not children and set(lines) == set(modems)
        slots = set()
        sim_paths = set()
        for path, props in modems.items():
            sim, slot, generation, flags = lines[path]
            assert generation and flags == 0 and slot in (1, 2)
            assert props["Sim"] == sim and sim.startswith(MROOT + "/SIM/")
            assert props["SimSlots"] == ([sim] if slot == 1 else [])
            assert props["PrimarySimSlot"] == (1 if slot == 1 else 0)
            details = BUS.call_sync(peer, sim, "org.freedesktop.DBus.Properties", "GetAll",
                                    GLib.Variant("(s)", (rt.MM + ".Sim",)), None,
                                    Gio.DBusCallFlags.NO_AUTO_START, 15000, None).unpack()[0]
            assert details["Active"] is True and details["SimIdentifier"] == ""
            slots.add(slot)
            sim_paths.add(sim)
        assert slots == {1, 2} and len(sim_paths) == 2
        assert call("GetNameOwner", rt.MM) == peer
        print("MM_GUEST_RUST", p.digest((proc / "exe").read_bytes()), "modems=2 slots=2 invoke=0", flush=True)
    else:
        print("MM_GUEST_PYTHON", pid, flush=True)
    assert not call("NameHasOwner", rt.OFONO)
    if during:
        during(pid)
    control("stop")
    assert not call("NameHasOwner", rt.MM)
    rt.mm_idle(ROOT, 0)


def early_exit(label):
    control("start", failure=True)
    time.sleep(4)
    state = rt.unit_fields(MM, "ActiveState", "MainPID", "NRestarts", "ExecMainStatus")
    assert state == ("failed", "0", "0", "73"), state
    assert not call("NameHasOwner", rt.MM)
    print("MM_GUEST_REFUSAL", label, *state, flush=True)
    control("reset-failed")


def run():
    pins = setup()
    initial = select(pins, 0, manager=False)
    owner(manager=False)
    put(LAB / "synthetic-early-exit", b"1\n")
    early_exit("python-before-name")
    (LAB / "synthetic-early-exit").rename(LAB / "early-exit-observed")
    assert LOCK.read_bytes() == initial
    locked = select(pins, 1, manager=True)
    pending = ROOT / rt.MM_STATE / "pending.empty"
    put(pending, b"", 0o600)
    early_exit("pending-empty")
    assert pending.is_file() and pending.stat().st_size == 0 and LOCK.read_bytes() == locked
    pending.rename(Path("/var/lib/guest-reviewed-empty-fixture"))
    owner(manager=True)
    assert LOCK.read_bytes() == locked
    assert select(pins, 2, manager=False) == initial
    owner(manager=False)
    print("MM_GUEST_OFFLINE_PASS rollback=python restart=0 physical=NOT_RUN", flush=True)


if __name__ == "__main__":
    run()
