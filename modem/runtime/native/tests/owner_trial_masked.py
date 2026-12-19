"""Debian MM activation guard on a dedicated unprivileged dbus-daemon.

The live stand-in has an inert /usr/bin/false descriptor *outside* the
synthetic root. The exact Debian descriptor is only a parser input.
No stock service, real systemd or system bus is ever involved.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

from ofono_owner import (ARCHIVE_SHA256, OFONO_VOICE_ACK_SHA, arguments, bridge_ussd, clients,
                         control, names, original, plan, provider, reference, wait)
from owner_service import manager, owner
from owner_trial import exercise, verify
from private_fixture import MM, OF, fixture
from runner import SYSROOT, executable

DEBIAN = "6f31e0d8a0ee5d95fc6f4d2efa54321ee7bddc034fda8d3128ed06c97ad5ead9"
DBUS = "org.freedesktop.DBus"


def metadata(f):
    root = f.socket.parent
    assert f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    pid = int(f.call(DBUS, "/org/freedesktop/DBus", DBUS, "GetConnectionUnixProcessID", "s", DBUS))
    assert pid > 1
    proc = root / "proc" / str(pid)
    binary = root / "usr/bin/dbus-daemon"
    mask = root / "etc/systemd/system/ModemManager.service"
    descriptor = root / ("usr/share/dbus-1/system-services/" + MM + ".service")
    for folder in (proc, binary.parent, mask.parent, descriptor.parent):
        folder.mkdir(parents=True)
    mask.symlink_to("/dev/null")
    data = Path(__file__).with_name("debian13-mm-activation.fixture").read_bytes()
    assert hashlib.sha256(data).hexdigest() == DEBIAN
    descriptor.write_bytes(data)
    with open(binary, "xb", opener=lambda name, flags: os.open(name, flags, 0o700)) as standin:
        standin.write(b"inert fixture")
    (proc / "exe").symlink_to(binary)
    cmdline = proc / "cmdline"
    cmdline.write_bytes(b"/usr/bin/dbus-daemon\0--system\0--address=systemd:\0--nofork\0"
                        b"--nopidfile\0--systemd-activation\0--syslog-only\0")
    return mask, descriptor, cmdline


def run(options, scripts):
    negative = 0

    def reject(f, args):
        nonlocal negative
        assert not owner(f)
        result = subprocess.run(args + ["--publish-seconds", "1"], env=f.environment,
                                capture_output=True, timeout=8, text=True)
        assert result.returncode and not result.stdout and result.stderr.strip() == "Error: Conflict", result
        assert not owner(f) and not bridge_ussd.actions(f)
        negative += 1

    with fixture(start=False, activatable=MM, systemd_activation=True) as f, provider(
            f, options, legacy=True) as (mm, args):
        assert MM in f.call(DBUS, "/org/freedesktop/DBus", DBUS, "ListActivatableNames")
        original_name = f.bus.get_name_owner(MM)
        mask, descriptor, cmdline = metadata(f)
        with original(f):
            assert set(names(f)) == {1, 2}
        wait(lambda: not owner(f))
        plan(f, "trial-pinned")
        for mode in ("masked", "collected"):
            with manager(f, mm.pid, activation=mode):
                exercise(f, args, scripts)
        reads = control(f, "Reads")
        assert reads["Pinned"] >= 20 and not reads.get("NotPinned")
        assert not reads.get("Invoke") and not bridge_ussd.actions(f)
        with manager(f, mm.pid, activation="masked"):
            original_descriptor = descriptor.read_bytes()
            descriptor.write_bytes(original_descriptor.replace(b"/usr/sbin/ModemManager", b"/bin/false"))
            reject(f, args)
            descriptor.write_bytes(original_descriptor)
            alternate = f.socket.parent / ("etc/dbus-1/system-services/" + MM + ".service")
            alternate.parent.mkdir(parents=True)
            alternate.write_bytes(original_descriptor)
            reject(f, args)
            alternate.unlink()
            alias = mask.with_name("dbus-" + MM + ".service")
            alias.symlink_to("/dev/null")
            reject(f, args)
            alias.unlink()
            mask.unlink()
            reject(f, args)
            mask.symlink_to("/dev/zero")
            reject(f, args)
            mask.unlink()
            mask.symlink_to("/dev/null")
            original_cmdline = cmdline.read_bytes()
            for malformed in (original_cmdline.replace(b"--systemd-activation\0", b""),
                              original_cmdline + b"--other\0", original_cmdline + b"--system\0"):
                cmdline.write_bytes(malformed)
                reject(f, args)
            cmdline.write_bytes(original_cmdline)
            binary = cmdline.parent / "exe"
            target = binary.readlink()
            binary.unlink()
            binary.symlink_to(cmdline)
            reject(f, args)
            binary.unlink()
            binary.symlink_to(target)
        for mode in ("enabled", "active", "alias", "dropin", "badpid", "badtype"):
            with manager(f, mm.pid, activation=mode):
                reject(f, args)
        plan(f, "")
        with original(f):
            assert set(names(f)) == {1, 2}
        assert original_name == f.bus.get_name_owner(MM)
        assert not control(f, "Reads").get("Invoke") and not bridge_ussd.actions(f)
    return dict(correct_mask=True, collected_inactive=True, refused=negative, commands=0, invoke=0,
                pinned_reads=int(reads["Pinned"]), unpinned_reads=0, auto_starts=0, same_mm=True,
                rollback="python")


if __name__ == "__main__":
    if not __debug__ or os.getuid() == 0:
        raise SystemExit("use ordinary account and enabled assertions")
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("archive", type=Path)
    parser.add_argument("--program", type=Path, default=executable("a22x-ofono-trial"))
    options = parser.parse_args()
    source = reference(options)
    sha = verify(options)
    result = run(options, clients(options.archive))
    assert sha == verify(options)
    print(json.dumps(dict(result="OFFLINE_PASS", bus="private dbus-daemon", manager="synthetic",
                          metadata="synthetic", descriptor=DEBIAN, physical="NOT_RUN", qemu=bool(SYSROOT),
                          authority=source.evidence(), upstream=ARCHIVE_SHA256, python=OFONO_VOICE_ACK_SHA,
                          program=sha, results=result), sort_keys=True))
