"""Exercise supervised oFono where stock MM is activatable but strictly masked.

Only a private unprivileged bus, synthetic units, mock inputs and a pinned
upstream Python MM are used. The activation directory contains an inert
descriptor only. The actual Debian descriptor stays a parser input.
"""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import subprocess

import dbus

from ofono_owner import (ARCHIVE_SHA256, DBUS, FDO, NUMBER, OFONO_VOICE_ACK_SHA, PROGRAM,
                         arguments, bridge, bridge_ussd, clients, common, control, names, original,
                         plan, provider, reference, wait)
from owner_service import Profile, manager, owner
from owner_trial_masked import DEBIAN, metadata
from private_fixture import MM, fixture
from runner import SYSROOT, command


@contextlib.contextmanager
def pair(options, *, legacy=False):
    with fixture(start=False, activatable=MM, systemd_activation=True) as f, provider(
            f, options, legacy=legacy) as (mm, args):
        assert MM in f.call(DBUS, "/org/freedesktop/DBus", DBUS, "ListActivatableNames")
        profile = Profile(f, args)
        profile.init()
        profile.mask, profile.descriptor, profile.cmdline = metadata(f)
        yield f, mm, args, profile


def prepared(profile):
    profile.check(profile.prepare, "PREPARED")
    body = profile.pending.read_text()
    fields = body.split()
    assert len(fields) == 14 and fields[0] == "2"
    assert fields[1] == profile.f.call(DBUS, "/org/freedesktop/DBus", DBUS, "GetId")
    assert fields[2:7] == profile.prepare[-5::2] + ["1", "1"]
    proc = profile.cmdline.parent.stat()
    binary = (profile.root / "usr/bin/dbus-daemon").stat()
    assert list(map(int, fields[7:])) == [int(profile.cmdline.parent.name), proc.st_dev, proc.st_ino,
                                         binary.st_dev, binary.st_ino, binary.st_size, binary.st_ctime_ns]
    return body


def recovery(options, scripts, mode):
    with pair(options, legacy=True) as (f, mm, args, profile), manager(f, mm.pid, activation=mode):
        previous = f.bus.get_name_owner(MM)
        adapters = set()
        with original(f):
            adapters.add(owner(f))
            assert set(names(f)) == {1, 2}
            profile.check(profile.prepare, "Conflict")
        wait(lambda: not owner(f))
        # The direct test socket has no preflight. It may never opt in.
        profile.check(args, "Conflict")
        plan(f, "trial-pinned")
        body = prepared(profile)
        assert not profile.active.exists()
        with bridge(f, profile.service):
            assert profile.active.read_text() == body and not profile.pending.exists()
            adapters.add(owner(f))
            radios = names(f)
            listing = common.client(f, scripts, "list-modems")
            assert set(radios) == {1, 2} and all(path in listing for path in radios.values())
            assert not control(f, "Reads").get("Invoke") and not bridge_ussd.actions(f)
            for slot, path in sorted(radios.items()):
                call = common.client(f, scripts, "dial-number", path, NUMBER, "default").splitlines()[-1]
                assert call.startswith(path + "/voicecall")
                common.client(f, scripts, "hangup-call", call)
                wait(lambda: not f.of(path, "VoiceCallManager", "GetCalls"))
                msg = common.client(f, scripts, "send-sms", path, NUMBER, "synthetic", "0").splitlines()[-1]
                assert msg.startswith(path + "/message_")
                common.submitted(f, slot, 1)
                common.resolve(f, "ok")
                wait(lambda: not f.of(path, "MessageManager", "GetMessages"))
                with bridge_ussd.interactive(f, scripts, "initiate-ussd", path, "*123#") as client:
                    bridge_ussd.awaiting(f, slot, path, "initiate")
                    bridge_ussd.event(f, slot, "end")
                    assert "synthetic-end" in bridge_ussd.finish(client)
            counts = bridge_ussd.actions(f)
            for member in ("CreateCall", "Start", "Hangup", "Create", "Send", "Initiate"):
                assert counts[member] == 2, counts
        wait(lambda: not owner(f))
        profile.blocked(retire=None)
        profile.check(profile.retire, "RETIRED")
        assert not profile.active.exists()
        reads = control(f, "Reads")
        assert reads["Pinned"] >= 40 and not reads.get("NotPinned")
        assert reads["Invoke"] == 12 and counts == bridge_ussd.actions(f)
        plan(f, "")
        with original(f):
            adapters.add(owner(f))
            assert set(names(f)) == {1, 2} and f.bus.get_name_owner(MM) == previous
            assert counts == bridge_ussd.actions(f)
        assert len(adapters) == 3 and None not in adapters
        return dict(mm_connections=1, python_rollback=True, invocations=12, slots=2,
                    pinned=int(reads["Pinned"]), unpinned=0, automatic_retries=0, refusals=profile.denied)


def preflight(options):
    with pair(options) as (f, mm, _, profile):
        with manager(f, mm.pid, activation="masked"):
            plan(f, "trial-pinned")
            body = prepared(profile)
            for pos in range(7, 14):
                parts = body.split()
                parts[pos] = str(int(parts[pos]) + 1)
                profile.pending.write_text(" ".join(parts) + "\n")
                profile.check(profile.service, "Conflict")
                assert not profile.active.exists()
            profile.pending.write_text(body)
            profile.mask.unlink()
            profile.check(profile.service, "Conflict")
            profile.mask.symlink_to("/dev/null")
            profile.check(profile.cancel, "DISCARDED")
            exe = profile.cmdline.parent / "exe"
            target = exe.readlink()
            exe.unlink()
            exe.symlink_to(profile.cmdline)
            profile.check(profile.prepare, "Conflict")
            exe.unlink()
            exe.symlink_to(target)
            body = prepared(profile)
            with bridge(f, profile.service):
                assert set(names(f)) == {1, 2}
            wait(lambda: not owner(f))
            exe.unlink()
            profile.check(profile.retire, "Conflict")
            assert profile.active.read_text() == body
            exe.symlink_to(target)
            profile.check(profile.retire, "RETIRED")
        for mode in ("enabled", "active", "alias", "dropin", "badpid", "badtype"):
            with manager(f, mm.pid, activation=mode):
                profile.check(profile.prepare, "Conflict")
        assert not profile.active.exists() and not profile.pending.exists()
        assert not control(f, "Reads").get("Invoke") and not bridge_ussd.actions(f)
        return dict(refused=profile.denied, invocations=0, commands=0, retained_after_mismatch=True)


def revocation(options):
    for changed in ("mask", "descriptor", "binary", "alias", "cmdline"):
        with pair(options) as (f, mm, _, profile), manager(f, mm.pid, activation="masked"):
            plan(f, "trial-pinned")
            body = prepared(profile)
            with bridge(f, profile.service) as adapter:
                path = names(f)[1]
                if changed == "mask":
                    profile.mask.unlink()
                elif changed == "descriptor":
                    profile.descriptor.write_text("invalid\n")
                elif changed == "binary":
                    (profile.root / "usr/bin/dbus-daemon").write_text("replaced\n")
                elif changed == "alias":
                    profile.mask.with_name("dbus-" + MM + ".service").symlink_to("/dev/null")
                else:
                    profile.cmdline.write_bytes(b"synthetic\0")
                try:
                    f.of(path, "MessageManager", "SendMessage", "ss", NUMBER, "synthetic")
                except dbus.DBusException as error:
                    assert error.get_dbus_name() in (FDO + "NoReply", FDO + "ServiceUnknown",
                                                      FDO + "Disconnected", FDO + "NameHasNoOwner",
                                                      "org.ofono.Error.NotAvailable"), error
                else:
                    raise AssertionError("an invalidated client retained access")
                if changed not in ("alias", "cmdline"):
                    assert adapter.wait(timeout=5) != 0
            assert profile.active.read_text() == body
            assert not owner(f) and not control(f, "Reads").get("Invoke") and not bridge_ussd.actions(f)
            profile.blocked(retire="Reconcile" if changed == "binary" else "Conflict")
    return dict(changes=5, commands=0, invocations=0, guard_retained=True)


if __name__ == "__main__":
    if not __debug__ or os.getuid() == 0:
        raise SystemExit("use ordinary account and enabled assertions")
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("archive", type=Path)
    parser.add_argument("--program", type=Path, default=PROGRAM)
    options = parser.parse_args()
    source = reference(options)
    sha = hashlib.sha256(options.program.read_bytes()).hexdigest()
    version = subprocess.run(command(options.program) + ["--version"], capture_output=True,
                             timeout=5, check=True)
    assert version.stdout == b"a22x-ofono-owner 0.1.6\n" and not version.stderr
    scripts = clients(options.archive, ussd=True)
    result = {mode: recovery(options, scripts, mode) for mode in ("masked", "collected")}
    result.update(preflight=preflight(options), revocation=revocation(options))
    assert sha == hashlib.sha256(options.program.read_bytes()).hexdigest()
    print(json.dumps(dict(result="OFFLINE_PASS", bus="private dbus-daemon", manager="synthetic",
                          metadata="synthetic", descriptor=DEBIAN, physical="NOT_RUN", qemu=bool(SYSROOT),
                          authority=source.evidence(), upstream=ARCHIVE_SHA256, python=OFONO_VOICE_ACK_SHA,
                          program=sha, results=result), sort_keys=True))
