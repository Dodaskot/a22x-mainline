"""SIM2 1 -> 2 with unchanged MM, on a private masked service and a synthetic transport.

The fixture starts the production owner. No system socket, service manager,
real marker, device, external client account or live transport is used.
"""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path

import dbus

from ofono_owner import (
    AUTHORITY, ERR, FDO, MM, MROOT, NUMBER, OF, PROGRAM, SYSROOT, arguments, bridge,
    bridge_ussd, common, control, names, plan, properties, reference, refused,
    take, wait,
)
from owner_service_masked import manager, owner, pair, prepared


def epochs(f):
    _, lines, _ = f.mm(MROOT, AUTHORITY, "GetSnapshot")
    return {int(i): int(g) for _, i, g, _ in lines.values()}


def writes(f):
    return int(control(f, "Reads").get("Invoke", 0)), bridge_ussd.actions(f)


def guard(profile):
    p = profile.active
    assert str(profile.root).startswith("/tmp/a22x-v5-bus-")
    assert p.resolve() == p and profile.root in p.parents
    st = p.stat()
    return p.read_bytes(), st.st_ino, st.st_ctime_ns, st.st_mode


@contextlib.contextmanager
def admitted(options):
    with pair(options) as (f, mm, _, profile), manager(f, mm.pid, activation="masked"):
        expected = prepared(profile)
        initial_mm = f.bus.get_name_owner(MM)
        with bridge(f, profile.service) as worker:
            initial_ofono = owner(f)
            record = guard(profile)
            assert record[0].decode() == expected
            old = names(f)
            assert set(old) == {1, 2} and epochs(f) == {1: 1, 2: 1}
            assert writes(f) == (0, {})
            take(f)
            yield f, old
            assert epochs(f) == {1: 1, 2: 2}
            assert names(f)[1] == old[1] and names(f)[2] != old[2]
            assert worker.poll() is None and owner(f) == initial_ofono
            assert f.bus.get_name_owner(MM) == initial_mm
            assert guard(profile) == record and not profile.pending.exists()
        assert guard(profile) == record


def replaced(f, old):
    wait(lambda: names(f).get(2, old[2]) != old[2])
    fresh = names(f)
    assert fresh[1] == old[1]
    stale = old[2]
    before = writes(f)
    refused(f, FDO + "UnknownObject", stale, "MessageManager", "SendMessage",
            "ss", NUMBER, "synthetic")
    refused(f, FDO + "UnknownObject", stale, "VoiceCallManager", "Dial",
            "ss", NUMBER, "default")
    refused(f, FDO + "UnknownObject", stale, "SupplementaryServices", "Initiate", "s", "*123#")
    assert not f.of(fresh[2], "MessageManager", "GetMessages")
    assert not f.of(fresh[2], "VoiceCallManager", "GetCalls")
    assert writes(f) == before
    events = take(f)
    sequence = [(member, str(args[0])) for _, iface, member, _, args in events
                if iface == OF + ".Manager"]
    assert sequence == [("ModemRemoved", stale), ("ModemAdded", fresh[2])], sequence
    return fresh[2], events


def idle(options, transition):
    with admitted(options) as (f, old):
        for slot in (1, 2):
            f.of(old[slot], "MessageManager", "SetProperty", "sv",
                 "UseDeliveryReports", dbus.Boolean(True, variant_level=1))
        take(f)
        plan(f, transition)
        new, _ = replaced(f, old)
        assert properties(f, old[1], "MessageManager")["UseDeliveryReports"]
        assert not properties(f, new, "MessageManager")["UseDeliveryReports"]
        assert writes(f) == (0, {})


def calls(options, phase):
    with admitted(options) as (f, old):
        if phase == "create":
            plan(f, "hotplug-call")
            control(f, "Incoming", "ys", 2, "call")
        else:
            source = control(f, "Incoming", "ys", 2, "call")
            call = wait(lambda: f.of(old[2], "VoiceCallManager", "GetCalls"))[0][0]
            take(f)
            if phase == "update":
                plan(f, "hotplug-call")
                control(f, "Step", "os", source, "active")
            else:
                plan(f, "uncertain-hangup")
                refused(f, ERR + "Failed", call, "VoiceCall", "Hangup")
                plan(f, "hotplug-gate")
        new, events = replaced(f, old)
        assert not any(member == "CallAdded" or
                       (iface == OF + ".VoiceCall" and member == "PropertyChanged"
                        and args != ["State", "disconnected"])
                       for _, iface, member, _, args in events)
        if phase == "create":
            assert not any(member == "CallRemoved" for _, _, member, _, _ in events)
        else:
            refused(f, FDO + "UnknownObject", call, "VoiceCall", "Hangup")
            assert [member for _, _, member, _, _ in events if member in (
                "CallRemoved", "ModemRemoved", "ModemAdded"
            )] == ["CallRemoved", "ModemRemoved", "ModemAdded"]
        assert not any(path == new and member == "CallAdded" for path, _, member, _, _ in take(f))
        if phase == "uncertain":
            assert writes(f) == (1, {"Hangup": 1, "hangup2": 1}), writes(f)
        else:
            assert control(f, "Reads")["DuringCall"] == 1
            assert writes(f) == (0, {})


def sms(options, resolution):
    with admitted(options) as (f, old):
        pending = f.of(old[2], "MessageManager", "SendMessage", "ss", NUMBER, "synthetic")
        common.submitted(f, 2, 1)
        assert properties(f, pending, "Message")["State"] == "pending"
        before = writes(f)
        assert before == (2, {"Create": 1, "Send": 1, "submit2": 1}), before
        plan(f, "hotplug-gate")
        new, events = replaced(f, old)
        assert [args for path, _, member, _, args in events
                if path == pending and member == "PropertyChanged"] == [["State", "failed"]]
        assert [member for _, _, member, _, _ in events if member in (
            "MessageRemoved", "ModemRemoved", "ModemAdded"
        )] == ["MessageRemoved", "ModemRemoved", "ModemAdded"]
        refused(f, FDO + "UnknownObject", pending, "Message", "Cancel")
        common.resolve(f, resolution)
        assert not f.of(new, "MessageManager", "GetMessages")
        assert not any(iface in (OF + ".Message", OF + ".MessageManager")
                       for _, iface, _, _, _ in take(f))
        assert writes(f) == before


def ussd(options):
    with admitted(options) as (f, old):
        answers = []
        f.bus.call_async(OF, old[2], OF + ".SupplementaryServices", "Initiate", "s", ("*123#",),
                         lambda *_: answers.append("unexpected success"),
                         lambda error: answers.append(error.get_dbus_name()), timeout=5)
        bridge_ussd.awaiting(f, 2, old[2], "initiate")
        before = writes(f)
        assert before == (1, {"Initiate": 1, "initiate2": 1}), before
        plan(f, "hotplug-gate")
        new, _ = replaced(f, old)
        assert answers == [ERR + "Terminated"], answers
        bridge_ussd.event(f, 2, "end")
        wait(lambda: OF + ".SupplementaryServices" in properties(f, new, "Modem")["Interfaces"])
        assert bridge_ussd.state(f, new) == "idle"
        assert not any(m in ("NotificationReceived", "RequestReceived") for _, _, m, _, _ in take(f))
        assert answers == [ERR + "Terminated"] and writes(f) == before


def inconsistent(options, fault):
    """Neither an older generation nor a reassigned call may be published."""
    with pair(options) as (f, mm, _, profile), manager(f, mm.pid, activation="masked"):
        prepared(profile)
        initial_mm = f.bus.get_name_owner(MM)
        with bridge(f, profile.service) as worker:
            old = names(f)
            record = guard(profile)
            take(f)
            if fault == "rewind-gate":
                plan(f, "replace2")
                replaced(f, old)
                assert epochs(f) == {1: 1, 2: 2}
            plan(f, fault)
            if fault == "rebind-call":
                control(f, "Incoming", "ys", 2, "call")
            assert worker.wait(timeout=5) != 0
            wait(lambda: not owner(f))
            assert f.bus.get_name_owner(MM) == initial_mm
            assert writes(f) == (0, {}) and guard(profile) == record
            if fault == "rebind-call":
                assert control(f, "Reads")["DuringCall"] == 1


def run(options):
    reference(options)
    for transition in ("hotplug-gate", "hotplug-active"):
        idle(options, transition)
    for phase in ("create", "update", "uncertain"):
        calls(options, phase)
    for resolution in ("ok", "negative", "timeout"):
        sms(options, resolution)
    ussd(options)
    for fault in ("rewind-gate", "rebind-call"):
        inconsistent(options, fault)
    return dict(result="OFFLINE_PASS", stable_transitions=9, inconsistent_refusals=2,
                mm_owner_unchanged=True, ofono_stable_on_valid_transitions=True,
                guard_unchanged=True, sim1=[1, 1], sim2=[1, 2], replayed_writes=0, physical="NOT_RUN",
                qemu=bool(SYSROOT), daemon=options.daemon_sha256,
                program=hashlib.sha256(options.program.read_bytes()).hexdigest())


if __name__ == "__main__":
    if not __debug__ or os.getuid() == 0:
        raise SystemExit("use ordinary account and enabled assertions")
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--program", type=Path, default=PROGRAM)
    print(json.dumps(run(parser.parse_args()), sort_keys=True))
