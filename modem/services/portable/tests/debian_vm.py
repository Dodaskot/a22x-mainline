# SPDX-License-Identifier: GPL-2.0-or-later
"""Only run in a disposable, offline ARM64 Debian VM with synthetic state.

The systemd holder imports the selected public code and keeps an open handle
to its entrypoint. It never starts a radio, owns a public name or sends data.
"""
import argparse
import importlib.util
import os
from pathlib import Path
import signal
import socket
import sys
import time

HERE = Path(__file__).resolve().parent
LAB = Path("/lab")
if (not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode
        or HERE != LAB / "portable/tests" or os.uname().machine != "aarch64"
        or Path("/proc/device-tree/model").read_bytes() != b"linux,dummy-virt\0"
        or Path("/proc/1/comm").read_text().strip() != "systemd"
        or not (LAB / "offline-packages-only").is_file()
        or {x.name for x in Path("/sys/class/net").iterdir()} != {"lo"}):
    raise SystemExit("isolated stock ARM64 Debian test guest required")

sys.path.insert(0, str(HERE.parent))
import enrollment
import payload as p
import runtime as rt
import runtime_update as update
from test_installed import install_image, imports

ROOT = Path("/")
ACTUAL = ROOT / rt.SELECTED
PENDING = LAB / "inactive"
SOURCE = ROOT / rt.PACKAGE
OPTIONS = LAB / "versions.json"
HOLDER = "a22x-lab-holder.service"
RECEIPT = Path("/run/a22x-lab-running.json")
DATA = {
    relative: p.canonical({
        "fixture": lane, "mno_by_plmn": {}, "media_reset": "00"*45 + "<mno>",
        "media_end": "00"*45 + "<mno>", "media_tail": "00<mno>",
    }) for lane, relative in zip(p.LANES, p.MEDIA)
}


def metadata():
    obj = p.decode(OPTIONS.read_bytes())
    assert set(obj) == {"base", "update"}
    for row in obj.values():
        assert p.sha(row["manifest"]) and p.valid_version(row["version"])
    return obj


def snapshot_state(*, active=False):
    result = {}
    base = ROOT if active else PENDING
    for folder in (("var/lib/a22x-modem",) if active else ("var/lib", "etc")):
        for path in sorted((base / folder).rglob("*")):
            name = path.relative_to(base).as_posix()
            if name == rt.PREFERENCE or not path.is_file():
                continue
            st = path.lstat()
            if active:
                # The guest image builder preloads a known, nonzero counter.
                # This test never creates or resets it on the running root.
                expected = b"1" if name == rt.ATTEMPTS else ("synthetic " + path.name).encode()
                assert path.read_bytes() == expected and st.st_uid == st.st_gid == 0
                assert st.st_mode & 0o7777 == 0o600 and st.st_nlink == 1
            result[name] = [p.digest(path.read_bytes()), st.st_uid, st.st_gid, st.st_mode,
                            st.st_mtime_ns, st.st_ino]
    assert len(result) == 11
    return result


def setup():
    (LAB / "active-state.json").write_bytes(p.canonical(snapshot_state(active=True)))
    PENDING.mkdir(mode=0o700)
    for name in ("etc", "run", "usr/lib", "var/lib/a22x-modem"):
        (PENDING / name).mkdir(parents=True)
    for name in ("attempts", "inbox", "outbox", "unread", "settings", "history", "sim", "network"):
        path = PENDING / rt.ATTEMPTS
        path = path.with_name(name)
        path.write_bytes(b"1" if name == "attempts" else ("synthetic " + name).encode())
        path.chmod(0o600)
    for name in ("policy", "service", "connection"):
        (PENDING / "etc" / name).write_text("synthetic")
    (LAB / "state.json").write_bytes(p.canonical(snapshot_state()))
    row = metadata()["base"]
    initial = p.verify(SOURCE, row["manifest"])
    assert initial.version == row["version"]
    install_image(ROOT / rt.BOOT, initial)
    (ROOT / rt.DEFAULT).write_bytes(update.request("boot", True))
    assert not ACTUAL.exists()


def stage(name):
    fd = os.open(PENDING, enrollment.DIRECTORY)
    try:
        prior = update.inspect(fd)["preference_sha256"]
        if name == "boot":
            raw = update.request("boot", True)
            result = update.select(fd, raw, prior)
        else:
            row = metadata()[name]
            raw = update.request("package", True, pin=row["manifest"], fallback="refuse")
            candidate = p.verify(SOURCE, row["manifest"])
            assert candidate.version == row["version"]
            temporary = PENDING / rt.PACKAGE
            if temporary.exists():
                temporary.rename(LAB / ("prior-" + str(time.monotonic_ns())))
            install_image(temporary, candidate)
            result = update.select(fd, raw, prior, version=row["version"])
        assert result["next"] == update.inspect(fd)
        assert result["previous"]["preference_sha256"] == prior
        print("LAB_PENDING", name, result["next"]["preference_sha256"], flush=True)
    finally:
        os.close(fd)


def choose(name):
    """Emulate a new /run. The test holder must already be stopped."""
    assert not RECEIPT.exists()
    if ACTUAL.exists():
        archive = Path("/run") / ("prior-" + str(time.monotonic_ns()))
        archive.mkdir(mode=0o700)
        ACTUAL.rename(archive / "selected")
        (ROOT / rt.SELECTION_LOCK).rename(archive / "receipt")
    row = metadata()["base" if name == "boot" else name]
    raw = p.read(PENDING, rt.PREFERENCE, limit=1024, private=True)
    choice = rt.choice(ROOT, 0)
    assert choice == rt.preference(raw)
    rt.check_names(choice)
    result = rt.snapshot(ROOT, 0, metadata()["base"]["manifest"], DATA, choice)
    assert result["manifest_sha256"] == row["manifest"]
    assert result["source"] == ("boot" if name == "boot" else "package")
    assert result["version"] == row["version"] and result["ofono"]
    print("LAB_CHOICE", result["source"], result["version"], result["manifest_sha256"], flush=True)


def holder():
    """Import from the real selected directory. Hold only the selected entry open."""
    report = rt.verify_snapshot(ACTUAL, 0, DATA, boot_pin=metadata()["base"]["manifest"])
    imports(ACTUAL)
    path = ACTUAL / p.ENTRY
    spec = importlib.util.spec_from_file_location("synthetic_selected_mm", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    assert Path(module.Modemd.run.__code__.co_filename) == path
    if report.get("userspace_schema") == p.SCHEMA_V2:
        assert module.NOTIFY_COMMAND == (str(ACTUAL / p.NOTIFY),)
    with path.open("rb") as file:
        item = {"pid": os.getpid(), "fd": file.fileno(), "inode": os.fstat(file.fileno()).st_ino,
                "entry": str(path), "sha256": p.digest(file.read()), "status": report}
        RECEIPT.write_bytes(p.canonical(item))
        signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as client:
                address = os.environ["NOTIFY_SOCKET"]
                if address.startswith("@"):
                    address = "\0" + address[1:]
                client.connect(address)
                client.sendall(b"READY=1\nSTATUS=Imported the selected synthetic userspace")
            while True:
                signal.pause()
        finally:
            RECEIPT.unlink()


def verify(name):
    row = metadata()["base" if name == "boot" else name]
    active = p.decode(RECEIPT.read_bytes())
    target = active["status"]
    assert target["source"] == ("boot" if name == "boot" else "package")
    assert target["manifest_sha256"] == row["manifest"] and target["version"] == row["version"]
    assert rt.verify_snapshot(ACTUAL, 0, DATA, boot_pin=metadata()["base"]["manifest"]) == target
    assert rt.unit_fields(HOLDER, "ActiveState", "MainPID", "NRestarts") == (
        "active", str(active["pid"]), "0")
    handle = Path("/proc") / str(active["pid"]) / "fd" / str(active["fd"])
    path = ACTUAL / p.ENTRY
    assert handle.samefile(path) and path.stat().st_ino == active["inode"]
    assert active["entry"] == str(path) and p.digest(path.read_bytes()) == active["sha256"]
    print("LAB_HOLDER", name, active["pid"], active["inode"], target["manifest_sha256"], flush=True)


def conflict(kind):
    from gi.repository import Gio, GLib
    name = rt.MM if kind == "mm" else rt.OFONO
    service = rt.PROVIDERS[name]
    bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)

    def call(method):
        return bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                             method, GLib.Variant("(s)", (name,)), None,
                             Gio.DBusCallFlags.NO_AUTO_START, 4000, None).unpack()[0]

    pid = int(call("GetConnectionUnixProcessID"))
    unique = call("GetNameOwner")
    fields = rt.unit_fields(service, "ActiveState", "MainPID", "FragmentPath", "DropInPaths")
    assert fields == ("active", str(pid), "/usr/lib/systemd/system/" + service, "")
    prior = p.digest(RECEIPT.read_bytes())
    witness = LAB / ("provider-" + kind + ".json")
    current = p.canonical({"provider": unique, "service": fields, "holder": prior})
    if not witness.exists():
        witness.write_bytes(current)
    assert witness.read_bytes() == current
    try:
        rt.check_names(rt.Choice("boot", True))
    except p.Refused as exc:
        assert str(exc) == "occupied-" + name, str(exc)
    else:
        raise AssertionError("candidate admitted a competing provider")
    assert call("GetConnectionUnixProcessID") == pid and call("GetNameOwner") == unique
    assert p.digest(RECEIPT.read_bytes()) == prior
    assert rt.unit_fields(service, "ActiveState", "MainPID", "FragmentPath", "DropInPaths") == fields
    print("LAB_OCCUPIED", name, "pid", pid, "retained", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("op", choices=("setup", "stage", "choose", "holder", "verify", "conflict"))
    parser.add_argument("name", nargs="?", choices=("base", "update", "boot", "mm", "ofono"))
    args = parser.parse_args()
    if args.op == "holder":
        holder()
        return
    if args.op == "setup":
        setup()
    else:
        function = {"stage":stage, "choose":choose, "verify":verify, "conflict":conflict}[args.op]
        function(args.name)
    assert snapshot_state() == p.decode((LAB / "state.json").read_bytes())
    assert snapshot_state(active=True) == p.decode((LAB / "active-state.json").read_bytes())


if __name__ == "__main__":
    main()
