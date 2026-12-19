"""GET-only n086 over synthetic regular files, a FIFO and a private D-Bus."""
import argparse
import json
import os
from pathlib import Path
import time

from audio import pair
from dual_rat import LTE, NR, refresh
from io_fixture import pump
from profiles import dual
from selected import encoded, put
from staged import (M1, M2, MODEM, MROOT, OM, PROGRAM, RUN, SIMPLE, SYSROOT,
                    card, refused, secondary, sha, snapshot, wait, write)
from private_fixture import PROPS

UNKNOWN = [(0, 0), (0, 0)]
MODE = {1: 2, 3: 6, 11: 14, 75: 30}


def now():
    return time.clock_gettime_ns(time.CLOCK_BOOTTIME)


def grant(root, value=True, marker=b"1\n"):
    current = root/"run/a22x-selected"
    receipt = current/"selection.json"
    old = json.loads(receipt.read_bytes())
    if value is not None:
        old["mm_mode_read"] = value
    else:
        old.pop("mm_mode_read", None)
    put(receipt, encoded(old))
    put(root/"run/a22x-selector.lock", sha(receipt).encode(), 0o600)
    flag = current/"mm.mode.read"
    if marker is not None:
        put(flag, marker)
    else:
        flag.unlink(missing_ok=True)


def update(path, data):
    # A debugfs read provides a complete record. An O_TRUNC fixture exposes
    # an artificial empty record during the interval before the next write.
    path.chmod(0o600)
    fd = os.open(path, os.O_WRONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        os.fchmod(fd, 0o400)
        old_size = os.fstat(fd).st_size
        assert os.pwrite(fd, data, 0) == len(data)
        if len(data) < old_size:
            os.ftruncate(fd, len(data))
    finally:
        os.close(fd)


def record(slot, *, mode=None, stamp=0, seq=None, serial=None, phase=None, faults=0):
    active = stamp + 1 if stamp else 0
    received = stamp + 2 if stamp else 0
    kind = 2 if stamp else 0
    phase = (2 if stamp else 0) if phase is None else phase
    value = mode if phase == 2 else -1
    seq = (10 + slot if stamp else 0) if seq is None else seq
    serial = int(stamp != 0) if serial is None else serial
    channel, epoch, event = ((193, 1, 2), (195, 5, 9))[slot - 1]
    return (f"version=1 slot={slot} channel={channel} run_ns={RUN} card_epoch={epoch} "
            f"card_event={event} id={serial} seq={seq} phase={phase} type={kind} "
            f"requested=0 value={value} sent_ns={stamp} active_ns={active} "
            f"received_ns={received} faults={faults}\n").encode()


def node(root, slot):
    return root/f"n084/net_mode{slot}_v1"


def prepare(root, selected=1, enabled=True):
    if enabled:
        grant(root)
    put(root/"var/lib/a22x-modem/network-mode", b"30\n", 0o600)
    put(root/"etc/a22x/data-sim", f"{selected}\n".encode())
    put(root/"n084/data_lane",
        f"lane={selected-1} phase=5 want=0 step=0 fail=0 switches=0\n".encode(), 0o600)
    dual(root/"n084")
    for slot in (1, 2):
        put(node(root, slot), record(slot), 0o400)
    refresh(root/"n084", 0)


def observed(f):
    managed = f.mm(MROOT, OM, "GetManagedObjects")
    return [tuple(map(int, managed[m][MODEM]["CurrentModes"])) for m in (M1, M2)]


def read(n, slot):
    assert n.read(slot, "raw", False) == b" 080a02"


def claims(root):
    return list((root/"run").glob("a22x-mode-*"))


def reference_case(m, modes):
    """Run the pinned D18 publisher. Its emit only records the committed values."""
    from types import SimpleNamespace
    d = object.__new__(m.Modemd)
    s = d.sim2 = object.__new__(m.AutomaticSecond)
    line = s.line = object.__new__(m.AutomaticCard)
    line.bus = d.bus = object()
    line.generation = RUN // 1_000_000
    d.present = d.owns_bus_name = True
    d.sim_prev = "READY"
    s._checking, s.flight, s.owner = False, None, d
    sample = SimpleNamespace(epoch=5, events=11, status="READY", cs=6, ps=6, cs_act=33, ps_act=33)
    line.last = s.last = SimpleNamespace(run_ns=RUN, sample=sample, boundary=9, card_event=9,
                                        cs_event=10, ps_event=11)
    s.candidate = line.witness(line.last)
    first = m.PROPS[m.MODEM][m.MM_MODEM]
    first["CurrentModes"] = m.V("(uu)", (0, 0))
    second = {"CurrentModes": m.V("(uu)", (0, 0))}
    line.objects = {m.MODEM2: {m.MM_MODEM: second}}
    changes = []
    def emit(path, interface, name, args):
        assert interface == PROPS and name == "PropertiesChanged"
        changes.append((path, args.unpack()[1]["CurrentModes"],
                        [fields["CurrentModes"].unpack() for fields in (first, second)]))
    d.emit = emit
    expected = [(MODE[v], 0) for v in modes]
    assert d.publish_modes(tuple(MODE[v] for v in modes))
    assert d.publish_modes(tuple(MODE[v] for v in modes))
    assert not d.publish_modes(None)
    assert changes == [(p, v, pair) for pair in (expected, UNKNOWN)
                       for p, v in zip((M1, M2), pair)]
    return changes


def events(f):
    pump()
    return [(str(path), tuple(map(int, fields[1]["CurrentModes"])))
            for path, iface, method, sig, fields in f.signals
            if iface == PROPS and method == "PropertiesChanged" and sig == "sa{sv}as"
            and fields[0] == MODEM and "CurrentModes" in fields[1]]


def check_public(f, expected, nr=(0, 0)):
    assert observed(f) == expected
    for i, modem in enumerate((M1, M2)):
        fields = f.mm(modem, PROPS, "GetAll", "s", MODEM)
        assert tuple(fields["CurrentModes"]) == expected[i]
        assert f.get(modem, MODEM, "CurrentModes") == expected[i]
        assert fields["SupportedModes"] == ([(v, 0) for v in MODE.values()] if i == 0 else [])
        access = LTE | (NR if nr[i] else 0)
        assert fields["AccessTechnologies"] == access
        assert f.mm(modem, SIMPLE, "GetStatus")["access-technologies"] == access
        lines = f.cli("-m", modem, "-K").splitlines()
        current = [s.split(":", 1)[1].strip() for s in lines
                   if s.startswith("modem.generic.current-modes ")]
        technologies = [s.split(":", 1)[1].strip() for s in lines
                        if s.startswith("modem.generic.access-technologies.value[")]
        names = ", ".join(f"{n}g" for n in range(2, 6) if expected[i][0] & (1 << (n-1)))
        assert current == [f"allowed: {names}; preferred: none"], current
        assert technologies == (["lte", "5gnr"] if nr[i] else ["lte"])


def no_set(f):
    from qualify import own
    for modem in (M1, M2):
        own(f, modem, MODEM, "SetCurrentModes", "org.freedesktop.ModemManager1.Error.Core.Unsupported",
            "(uu)", (30, 0))


def publish(options, m, selected, modes, revoke):
    expected = [(MODE[v], 0) for v in modes]
    python = reference_case(m, modes)
    with pair(options, prepare_inputs=lambda root: prepare(root, selected)) as (f, n, root):
        pump()
        f.signals.clear()
        stamps = {}
        assert observed(f) == UNKNOWN
        for slot in (3-selected, selected):
            try:
                read(n, slot)
            except AssertionError as error:
                raise AssertionError((selected, slot, modes, revoke, len(claims(root)), n.count,
                                      f.service.poll(), snapshot(f)[0])) from error
            assert observed(f) == UNKNOWN
            stamp = stamps[slot] = now()
            update(node(root, slot), record(slot, mode=modes[slot-1], stamp=stamp))
        wait(lambda: observed(f) == expected)
        assert events(f) == [row[:2] for row in python[:2]], events(f)
        assert n.count == 2 and len(claims(root)) == 1
        assert claims(root)[0].stat().st_mode & 0o7777 == 0o600
        assert claims(root)[0].read_bytes() == b""
        no_set(f)
        check_public(f, expected)
        if revoke == "id":
            state = root/"n084/state"
            baseline = state.read_bytes()
            for nr in ((1, 0), (1, 1), (0, 1), (0, 0)):
                update(state, baseline.replace(b"scg=0", f"scg={nr[0]}".encode()))
                refresh(root/"n084", nr[1])
                snapshot(f)
                check_public(f, expected, nr)
            # Retain exactly the same completed pair after the kernel ages
            # its records. Expired records alone can never create a pair.
            n.quiet(5.1)
            assert observed(f) == expected
            for slot in (1, 2):
                update(node(root, slot), record(slot, phase=3, stamp=stamps[slot]))
            n.quiet(.32)
            assert observed(f) == expected
            update(node(root, selected), record(selected, serial=2, mode=11, stamp=now()))
        elif revoke == "secondary":
            secondary(root/"n084", epoch=6, boundary=12)
        elif revoke == "primary":
            card(root/"n084", event=3)
        elif revoke == "selector":
            (root/"etc/a22x/data-sim").unlink()
        elif revoke == "preference":
            put(root/"var/lib/a22x-modem/network-mode", b"14\n", 0o600)
        elif revoke == "node":
            old = node(root, selected)
            write(old, old.read_text("ascii"))
        elif revoke == "fault":
            update(node(root, selected), record(selected, stamp=stamps[selected],
                                                mode=modes[selected-1], faults=1))
        elif revoke == "session":
            put(root/"sys/devices/virtual/net/a22x0/ifalias", b"test 2001:db8::33 v4=192.0.2.3 dns4=192.0.2.7\n")
        else:
            raise AssertionError(revoke)
        def invalidated():
            managed = f.mm(MROOT, OM, "GetManagedObjects")
            # A card change can straddle the two source reads. Require the
            # unaffected peer to be present with no usable old mode, and
            # wait for both restored lines before accepting invalidation.
            if revoke in ("primary", "secondary"):
                target, peer = (M1, M2) if revoke == "primary" else (M2, M1)
                if target not in managed:
                    assert tuple(managed[peer][MODEM]["CurrentModes"]) == (0, 0)
                    return False
            return [tuple(managed[m][MODEM]["CurrentModes"]) for m in (M1, M2)] == UNKNOWN

        wait(invalidated)
        if revoke not in ("primary", "secondary"):
            assert events(f) == [row[:2] for row in python], events(f)
        n.quiet(.19)
        assert len(claims(root)) == 1
        assert not list((root/"var/lib/a22x-mm-native").glob("pending.*")), (selected,revoke)
        if revoke == "id":
            f.shutdown()
            f.start()
            n.quiet(.4)
            assert observed(f) == UNKNOWN and len(claims(root)) == 1


def deny(options):
    refused_count = 0
    with pair(options, prepare_inputs=lambda root: prepare(root, enabled=False)) as (f, n, root):
        no_set(f)
        assert observed(f) == UNKNOWN
        n.quiet(.32)
        assert not claims(root)
        f.shutdown()
        for value, marker in ((True, None), (None, b"1\n"), (True, b"1"), (True, b"0\n"),
                              (False, b"1\n"), (1, b"1\n"), ("true", b"1\n")):
            grant(root, value, marker)
            refused(f)
            refused_count += 1
        assert not claims(root)
        n.quiet(.15)
    return refused_count


def incomplete(options, case):
    with pair(options, prepare_inputs=prepare) as (f, n, root):
        read(n, 2)
        stamp = now()
        if case in ("sibling", "stale", "gap", "fault", "unknown", "timeout"):
            update(node(root, 2), record(2, mode=11, stamp=stamp))
            read(n, 1)
            if case == "sibling":
                update(node(root, 2), record(2, serial=2, mode=11, stamp=now()))
            if case != "timeout":
                update(node(root, 1), record(1, stamp=stamp-6_000_000_000 if case == "stale" else now(),
                    mode=255 if case == "unknown" else 75, serial=3 if case == "gap" else 1,
                    faults=int(case == "fault")))
            else:
                n.quiet(5.15)
                update(node(root, 1), record(1, mode=75, stamp=now()))
        elif case == "swap":
            secondary(root/"n084", epoch=6, boundary=12)
            update(node(root, 2), record(2, mode=11, stamp=stamp))
        elif case == "first-failed":
            update(node(root, 2), record(2, mode=11, serial=2, stamp=stamp))
        else:
            raise AssertionError(case)
        n.quiet(.35)
        assert observed(f) == UNKNOWN and not events(f)
        assert n.count == (1 if case in ("swap", "first-failed") else 2)


def main():
    from authority_provider import arguments, reference
    from itertools import product
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--contract", type=Path, required=True)
    options = parser.parse_args()
    m, _ = reference(options).modules()
    denied = deny(options)
    revocations = ("id", "secondary", "primary", "selector", "preference", "node", "fault", "session")
    for i, modes in enumerate(product(MODE, repeat=2)):
        publish(options, m, 1 + (i // 8), modes, revocations[i % len(revocations)])
    bad = ("sibling", "stale", "gap", "fault", "unknown", "timeout", "swap", "first-failed")
    for case in bad:
        incomplete(options, case)
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), slots=2, result="OFFLINE_PASS",
        python=options.daemon_sha256, pairs=16, valid_get=32, malformed_grant=denied,
        refusals=len(bad), invalidations=16, restart=2, nr_changes=8, mmcli=48, set_writes=0)))


if __name__ == "__main__":
    main()
