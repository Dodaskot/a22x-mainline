"""Public MM Enable against the selected synthetic owner on a private bus."""
import argparse
import json
import os
from pathlib import Path
import stat

import dbus
from gi.repository import GLib

from adapters import joined, primary_reply
from data import spin
from profiles import markers, received
from staged import M1, M2, MM, MODEM, PROGRAM, SYSROOT, fixture, prepare, refused, sha, snapshot
from private_fixture import REG

CORE = MM + ".Error.Core."
SEQUENCE = [True, False, False, True, True, False, True]


def denied(f, path, method, signature, args, expected):
    try:
        f.mm(path, MODEM, method, signature, *args)
    except dbus.DBusException as error:
        assert error.get_dbus_name() == expected, error
        return expected
    raise AssertionError("unexpected method success")


def dormant(options):
    with fixture(start=False) as f:
        prepare(f)
        f.command.append("--adapter-fixture")
        refused(f)
        assert not f.bus.name_has_owner(MM)
    with joined(options, adapters=False) as (f, n, root, reader, nm):
        before = snapshot(f)[0]
        result = denied(f, M1, "Enable", "b", [False], CORE + "Unsupported")
        assert before == snapshot(f)[0] and not received(reader)
        assert not (root / "run/a22x-data-off").exists() and not markers(root)
        assert not nm.writes and n.count == 0
        return result


def read_home(root, reader):
    spin(lambda: received(reader), 7)
    assert len(os.read(reader, 4096)) == 168
    assert len(markers(root)) == 1


def busy(options):
    with joined(options) as (f, _, root, reader, _nm):
        read_home(root, reader)
        before = {p.name: p.read_bytes() for p in markers(root)}
        result = denied(f, M1, "Enable", "b", [False], CORE + "InProgress")
        assert before == {p.name: p.read_bytes() for p in markers(root)}
        assert not (root / "run/a22x-data-off").exists() and not received(reader)
        primary_reply(root / "n084")
        spin(lambda: not markers(root), 6)
        return result


def state_signals(f):
    context = GLib.MainContext.default()
    while context.pending():
        context.iteration(False)
    changes = []
    for path, iface, member, signature, values in f.signals:
        if iface == MODEM and member == "StateChanged":
            assert path == M1 and signature == "iiu"
            changes.append([int(value) for value in values])
    f.signals.clear()
    return changes


def selected(options):
    with joined(options) as (f, n, root, reader, nm):
        read_home(root, reader)
        primary_reply(root / "n084")
        spin(lambda: not markers(root), 6)
        before = snapshot(f)[0]
        data = root / "run/a22x-data-off"
        flight = root / "run/a22x-radio-off"
        lane = root / "n084/data_lane"
        initial_lane = lane.read_bytes()
        assert not data.exists() and not flight.exists()
        assert f.get(M1, MODEM, "State") == f.get(M2, MODEM, "State") == 8
        limited = {
            "secondary": denied(f, M2, "Enable", "b", [False], CORE + "Unsupported"),
            "power": denied(f, M1, "SetPowerState", "u", [2], CORE + "Unsupported"),
            "invalid": denied(f, M1, "Enable", "u", [0], "org.freedesktop.DBus.Error.InvalidArgs"),
            "extra": denied(f, M1, "Enable", "bb", [False, True], "org.freedesktop.DBus.Error.InvalidArgs"),
        }
        assert not data.exists() and not flight.exists() and not markers(root)
        state_signals(f)
        results = []
        previous = 8
        for enabled in SEQUENCE:
            prior = data.stat() if data.exists() else None
            assert f.mm(M1, MODEM, "Enable", "b", enabled) is None
            assert data.exists() == (not enabled)
            if data.exists():
                after = data.stat()
                assert stat.S_ISREG(after.st_mode) and stat.S_IMODE(after.st_mode) == 0o600
                assert after.st_nlink == 1 and after.st_size == 0 and after.st_uid == os.getuid()
                if prior:
                    assert (prior.st_ino, prior.st_ctime_ns) == (after.st_ino, after.st_ctime_ns)
            state = int(f.get(M1, MODEM, "State"))
            assert state == (8 if enabled else 3)
            assert int(f.get(M1, MODEM, "PowerState")) == 3
            assert int(f.get(M2, MODEM, "State")) == 8
            assert snapshot(f)[0] == before
            registration = int(f.get(M1, REG, "RegistrationState"))
            assert registration == 1
            signals = state_signals(f)
            assert signals == ([] if previous == state else [[previous, state, 0]]), signals
            previous = state
            assert not flight.exists() and not markers(root) and not received(reader)
            assert not nm.writes and n.count == 0 and lane.read_bytes() == initial_lane
            results.append(dict(enabled=enabled, data_off=data.exists(), radio_off=flight.exists(),
                                primary=state, signals=signals, registered=registration))
        # A foreign unresolved claim in this epoch must block the next
        # operation and survive both a refusal and a fresh owner.
        foreign = root / "var/lib/a22x-mm-native/pending.0000000000000000"
        foreign.write_bytes(b"synthetic unresolved claim")
        foreign.chmod(0o600)
        limited["pending"] = denied(f, M1, "Enable", "b", [False], CORE + "InProgress")
        assert not data.exists() and not flight.exists()
        assert markers(root) == [foreign] and not received(reader)
        f.shutdown()
        refused(f)
        assert foreign.read_bytes() == b"synthetic unresolved claim" and not data.exists()
        return results, limited


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    opt = parser.parse_args()
    assert __debug__
    absent = dormant(opt)
    pending = busy(opt)
    steps, refusals = selected(opt)
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), result="OFFLINE_PASS",
                          steps=steps, refusals=refusals, dormant=absent, home_busy=pending,
                          restart_refused=True, radio_requests=0, nm_writes=0, retries=0,
                          physical="NOT_RUN"), sort_keys=True))
