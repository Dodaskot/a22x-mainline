"""Private selected MM fixture. No desktop helper, host bus or radio access."""
import argparse
import contextlib
import json
import os
import subprocess
import tempfile
from pathlib import Path
import zlib
import xml.etree.ElementTree as ET

import dbus
from gi.repository import GLib

from adapters import primary_reply
from audio import pair
from modes import update
from profiles import inputs, markers, received
from data import Network, spin
from n084 import CORE, own
from selected import put
from staged import M1, M2, MROOT, MM, MODEM, OM, RUN, card, refused, secondary, sha, snapshot
from private_fixture import INTROSPECT, PROPS

CELL = MODEM + ".CellBroadcast"
CBM = MM + ".Cbm"
BASE = MROOT + "/CBM"
UNKNOWN = "org.freedesktop.DBus.Error.UnknownObject"
SERIAL = 0xc379
CHANNEL = 4380


def record(seq, serial, body, page=0, channel=CHANNEL):
    text = body.encode("utf-16-be")
    assert len(text) <= 82
    frame = (bytes([1, 88]) + serial.to_bytes(2, "big") + channel.to_bytes(2, "big")
             + bytes([0x48, page]) + text.ljust(82, b"\0"))
    return f"{seq} 101 ipc0 040d/3 {frame.hex()}\n".encode()


class Source:
    def __init__(self, root, missing):
        self.nodes = root / "n084"
        self.events = root / "run/cb.events"
        self.journal = root / "var/lib/a22x-mm-native-cb.v1"
        self.rows = [record(1, 42, "retained")]
        if missing != "cb0":
            put(self.nodes / "cb0", b"".join(self.rows), 0o400)
        if missing != "cb_heads":
            put(self.nodes / "cb_heads", b"v1 1 0\n", 0o400)
        put(self.events, b"", 0o600)

    def push(self, serial, body, page=0, channel=CHANNEL):
        self.rows.append(record(len(self.rows) + 1, serial, body, page, channel))
        update(self.nodes / "cb0", b"".join(self.rows[-32:]))
        update(self.nodes / "cb_heads", f"v1 {len(self.rows)} 0\n".encode())

    def seen(self, expected):
        spin(lambda: self.events.read_bytes() == expected, 10)


@contextlib.contextmanager
def joined(options, missing=None):
    adapters = missing != "flag"
    source = reader = None

    def setup(root):
        nonlocal source, reader
        inputs(root, failure=True)
        (root / "etc/a22x/data-sim").write_text("1\n")
        reader = os.open(root / "n084/home_request_v1", os.O_RDWR | os.O_NONBLOCK | os.O_CLOEXEC)
        stack.callback(os.close, reader)
        (root / "run").chmod(0o700)
        source = Source(root, missing)
        if missing != "helper":
            put(root / "run/cb-test-only", options.helper.read_bytes(), 0o700)

    with contextlib.ExitStack() as stack:
        with pair(options, prepare_inputs=setup, adapters=adapters, stable_events=True) as (f, n, _):
            nm = Network(f, 0)
            try:
                if adapters:
                    # Complete the independent synthetic HOME transaction before
                    # changing any generation or restarting the selected owner.
                    spin(lambda: received(reader), 7)
                    assert len(os.read(reader, 4096)) == 168
                    primary_reply(source.nodes)
                    spin(lambda: not markers(source.nodes.parent), 6)
                yield f, source
                assert not nm.writes
                n.quiet(.01)
            finally:
                nm.close()


def fields(f, path, interface):
    return f.mm(path, PROPS, "GetAll", "s", interface)


def paths(f):
    listing = f.mm(M1, CELL, "List")
    assert str(listing.signature) == "o"
    return list(map(str, listing))


def take(f):
    f.mm(MROOT, OM, "GetManagedObjects")
    loop = GLib.MainContext.default()
    while loop.pending():
        loop.iteration(False)
    frames, f.signals = f.signals, []
    return frames


def xml(f, path):
    return ET.fromstring(f.mm(path, INTROSPECT, "Introspect"))


def schema(interface):
    def args(item):
        return [(a.get("direction"), a.get("type")) for a in item.findall("arg")]
    return ({p.get("name"): (p.get("type"), p.get("access")) for p in interface.findall("property")},
            {m.get("name"): args(m) for m in interface.findall("method")},
            {s.get("name"): args(s) for s in interface.findall("signal")})


def match(f, path, interface):
    declared = ET.parse("/usr/share/dbus-1/interfaces/" + interface + ".xml")
    query = "interface[@name='" + interface + "']"
    assert schema(xml(f, path).find(query)) == schema(declared.find(query))


def events(f):
    result = []
    for path, iface, name, sig, args in take(f):
        if iface == CELL:
            assert path == M1 and name in ("Added", "Deleted") and sig == "o"
            result.append((name, str(args[0])))
        if iface == PROPS and args[0] in (CELL, CBM):
            assert name == "PropertiesChanged" and sig == "sa{sv}as" and not args[2]
            if args[0] == CELL:
                assert path == M1 and set(args[1]) == {"CellBroadcasts"}
                assert str(args[1]["CellBroadcasts"].signature) == "o"
                result.append(("List", list(map(str, args[1]["CellBroadcasts"]))))
            else:
                assert set(args[1]) == {"State", "Text"} and args[1]["State"] == 2
                result.append(("Received", str(path)))
        if iface == OM and name == "InterfacesRemoved" and args[0] == M1:
            result.append(("Removed", str(args[0])))
    return result


def journal(s):
    data = (s.journal / "receipts").read_bytes()
    assert data.startswith(b"A22CB001") and int.from_bytes(data[8:16], "little") == RUN
    assert zlib.crc32(data[:-4]) == int.from_bytes(data[-4:], "little")
    assert len(data) == 84 + 32 * int.from_bytes(data[72:80], "little")
    assert not any(token in data for token in (b"unknown", b"hold", b"discard", "два".encode()))
    return list(data[108:-4:32])


def count(f, n):
    spin(lambda: len(paths(f)) == n, 8)
    seen = paths(f)
    assert len(seen) == n and len(set(seen)) == n
    assert f.get(M1, CELL, "CellBroadcasts") == seen
    assert all(p.startswith(BASE + "/") and p.rsplit("/", 1)[1].isdigit() for p in seen)
    children = {BASE + "/" + node.get("name") for node in xml(f, BASE).findall("node")}
    assert children == set(seen)
    return seen


def check(f, path, serial, body=None, channel=CHANNEL):
    actual = fields(f, path, CBM)
    assert set(actual) == {"State", "MessageCode", "Channel", "Update", "Text"}
    assert all(isinstance(actual[k], dbus.UInt32) for k in actual if k != "Text")
    assert actual["State"] == (1 if body is None else 2) and actual["Text"] == (body or "")
    assert actual["Channel"] == channel and actual["MessageCode"] == ((serial >> 4) & 1023)
    assert actual["Update"] == (serial & 15)


def report(case, **evidence):
    print(json.dumps({"case": case, **evidence}, sort_keys=True), flush=True)


def admission(options):
    for missing in ("flag", "helper", "cb0", "cb_heads"):
        with joined(options, missing) as (f, s):
            assert CELL not in f.mm(MROOT, OM, "GetManagedObjects")[M1]
            assert CELL not in f.mm(M1, INTROSPECT, "Introspect")
            assert not s.journal.exists() and not s.events.read_bytes()
            report("inactive-" + missing, active=False)


def lifecycle(options):
    with joined(options) as (f, s):
        before = snapshot(f)[0]
        managed = f.mm(MROOT, OM, "GetManagedObjects")
        assert set(managed) == {M1, M2} and CELL in managed[M1] and CELL not in managed[M2]
        match(f, M1, CELL)
        assert not count(f, 0) and not s.events.read_bytes()
        assert str(f.get(M1, CELL, "Channels").signature) == "(uu)"
        assert not f.get(M1, CELL, "Channels")
        own(f, M1, CELL, "SetChannels", CORE + "Unsupported", "a(uu)", [(1, 5)])
        own(f, M1, CELL, "Delete", "org.freedesktop.DBus.Error.InvalidArgs", "s", "/")
        own(f, M1, CELL, "Delete", CORE + "NotFound", "o", M2)
        own(f, M2, CELL, "List", "org.freedesktop.DBus.Error.UnknownInterface")
        assert not events(f)
        report("api", empty=True, channels="unsupported", stale_delete="NotFound", slots=[1])

        s.push(SERIAL, "два", 0x22)
        p, = count(f, 1)
        match(f, p, CBM)
        assert p in f.cli("-m", "0", "--cell-broadcast-list-cbm")
        check(f, p, SERIAL)
        assert events(f) == [("List", [p]), ("Added", p)]
        s.push(SERIAL, "два", 0x22)
        assert count(f, 1) == [p] and not events(f) and not s.events.read_bytes()
        secondary(s.nodes, epoch=6, boundary=12)
        spin(lambda: snapshot(f)[0][M2][2] > before[M2][2])
        assert snapshot(f)[0][M1] == before[M1] and count(f, 1) == [p] and not events(f)
        s.push(SERIAL, "од\0ин", 0x12)
        spin(lambda: f.get(p, CBM, "State") == 2)
        check(f, p, SERIAL, "од\ufffdиндва")
        s.seen(b"C")
        spin(lambda: journal(s) == [2])
        assert events(f) == [("Received", p)]
        s.push(SERIAL, "discard")
        assert count(f, 1) == [p] and not events(f)
        check(f, p, SERIAL, "од\ufffdиндва")
        f.cli("-m", "0", "--cell-broadcast-delete-cbm=" + p)
        assert not count(f, 0)
        assert events(f) == [("List", []), ("Deleted", p)]
        own(f, p, PROPS, "GetAll", UNKNOWN, "s", CBM)
        own(f, M1, CELL, "Delete", CORE + "NotFound", "o", p)
        s.push(SERIAL, "discard")
        assert not count(f, 0) and not events(f) and s.events.read_bytes() == b"C"
        report("out-of-order", pages=[2, 2, 1], state=[1, 2], same_path=True,
               peer_change="retained", signals=["Added", "Received", "Deleted"], effects=1)

        s.push(20, "discard", 0x12)
        q, = count(f, 1)
        assert p != q
        f.mm(M1, CELL, "Delete", "o", q)
        assert events(f) == [("List", [q]), ("Added", q), ("List", []), ("Deleted", q)]
        s.push(20, "partial", 0x22)
        s.seen(b"CC")
        spin(lambda: journal(s) == [2, 2])
        assert not count(f, 0) and not events(f)
        report("delete-partial", readded=False, completion_effects=1)

        s.push(21, "a", 0x12)
        r, = count(f, 1)
        s.push(21, "b", 0x12)
        assert not count(f, 0)
        assert events(f) == [("List", [r]), ("Added", r), ("List", []), ("Deleted", r)]
        assert s.events.read_bytes() == b"CC"
        report("conflicting-page", published_body=False, effects=0)

        s.push(22, "unknown")
        u, = count(f, 1)
        check(f, u, 22, "unknown")
        s.seen(b"CCU")
        spin(lambda: journal(s) == [2, 2, 4])
        s.push(22, "discard")
        assert count(f, 1) == [u] and s.events.read_bytes() == b"CCU"
        assert events(f) == [("List", [u]), ("Added", u)]
        report("unknown", receipts=journal(s), retries=0)

        s.push(23, "hold")
        s.seen(b"CCUH")
        u2, h = count(f, 2)
        assert u == u2 and journal(s) == [2, 2, 4, 1]
        s.push(24, "fragment", 0x12)
        x, y, z = count(f, 3)
        assert x == u and y == h
        assert events(f) == [("List", [u, h]), ("Added", h),
                             ("List", [u, h, z]), ("Added", z)]
        card(s.nodes, status="CARD_NOT_PRESENT", event=3)
        spin(lambda: M1 not in snapshot(f)[0])
        assert journal(s) == [2, 2, 4, 4]
        assert events(f) == [("List", []), ("Deleted", u), ("Deleted", h), ("Deleted", z),
                             ("Removed", M1)]
        for retired in (u, h, z):
            own(f, retired, PROPS, "GetAll", UNKNOWN, "s", CBM)
        s.push(25, "discard")
        # Both selected data-plane witnesses must name the successor
        # before the same modem path can be exported again.
        for key, old, new in (
                ("dual_v1", b"channel=193 boundary=2 card_event=2 cs_event=3 ps_event=4 epoch=1 events=4",
                 b"channel=193 boundary=4 card_event=4 cs_event=5 ps_event=6 epoch=2 events=6"),
                ("home_v1", b"channel=193 epoch=1 card_event=2 serial=1 phase=3 event=52",
                 b"channel=193 epoch=2 card_event=4 serial=0 phase=0 event=0")):
            node = s.nodes / key
            assert old in node.read_bytes()
            update(node, node.read_bytes().replace(old, new))
        card(s.nodes, event=4)
        spin(lambda: M1 in snapshot(f)[0])
        assert snapshot(f)[0][M1][2] > before[M1][2]
        assert not count(f, 0) and not events(f) and not journal(s)
        s.push(24, "new", 0x22)
        fresh, = count(f, 1)
        check(f, fresh, 24)
        assert fresh not in (p, q, r, u, h, z)
        assert events(f) == [("List", [fresh]), ("Added", fresh)]
        assert s.events.read_bytes() == b"CCUH" and not journal(s)
        report("generation", retired=3, retired_before_modem=True, hold="unknown",
               stale=[], retained_rows_replayed=0, paths_reused=0)


def restart(options):
    with joined(options) as (f, s):
        s.push(51, "confirmed")
        s.seen(b"C")
        spin(lambda: journal(s) == [2])
        s.push(52, "unknown")
        s.seen(b"CU")
        spin(lambda: journal(s) == [2, 4])
        s.push(53, "hold")
        s.seen(b"CUH")
        old = count(f, 3)
        assert journal(s) == [2, 4, 1]
        take(f)
        f.shutdown()
        assert journal(s) == [2, 4, 1]
        f.start()
        assert not count(f, 0) and journal(s) == [2, 4, 4]
        for path in old:
            own(f, path, PROPS, "GetAll", UNKNOWN, "s", CBM)
        for serial in (51, 52, 53):
            s.push(serial, "discard")
            assert not count(f, 0) and s.events.read_bytes() == b"CUH"
        assert not events(f)
        s.push(51, "other channel", channel=4381)
        p, = count(f, 1)
        check(f, p, 51, "other channel", 4381)
        assert p not in old
        s.seen(b"CUHC")
        spin(lambda: journal(s) == [2, 4, 4, 2])
        assert events(f) == [("List", [p]), ("Added", p)]
        report("restart", before=[2, 4, 1], after=[2, 4, 4], retried=0,
               reused_paths=0, new_channel_effects=1)


def faulty_source(options):
    with joined(options) as (f, s):
        take(f)
        row = record(2, 60, "discard")
        update(s.nodes / "cb0", b"".join(s.rows) + row.replace(b"ipc0", b"ipc1"))
        update(s.nodes / "cb_heads", b"v1 2 0\n")
        assert not count(f, 0) and not events(f) and not journal(s)
        update(s.nodes / "cb_heads", b"invalid\n")
        assert not count(f, 0) and not events(f) and not s.events.read_bytes()
        s.push(60, "correct")
        p, = count(f, 1)
        check(f, p, 60, "correct")
        s.seen(b"C")
        spin(lambda: journal(s) == [2])
        assert events(f) == [("List", [p]), ("Added", p)]
        report("faulty-source", invalid_publications=0, corrected_effects=1)


def refused_state(options):
    with joined(options) as (f, s):
        f.shutdown()
        receipts = s.journal / "receipts"
        before = receipts.read_bytes()
        put(s.journal / "receipts.new", b"unfinished", 0o600)
        refused(f)
        assert receipts.read_bytes() == before and not s.events.read_bytes()
        report("incomplete-journal", admitted=False, effects=0)


def build_helper(directory):
    helper = directory / "cb-test-only"
    subprocess.run(["cc", "-std=c17", "-Wall", "-Wextra", "-Werror", "-Os", "-s",
                    "-Wl,--build-id=none", Path(__file__).with_name("cb_helper.c"),
                    "-o", helper], check=True)
    assert sha(helper) == "f0313a625b9ac114fc6ed5d797d745e759aec5c492cc329f409a3a5423380f68"
    return helper


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    options = parser.parse_args()
    assert __debug__ and os.geteuid() == 0 and os.environ.get("TMPDIR") == "/tmp"
    assert not ({"DBUS_SESSION_BUS_ADDRESS", "DBUS_SYSTEM_BUS_ADDRESS"} & os.environ.keys())
    with tempfile.TemporaryDirectory(prefix="cb-build-") as directory:
        options.helper = build_helper(Path(directory))
        lifecycle(options)
        restart(options)
        faulty_source(options)
        refused_state(options)
        admission(options)


if __name__ == "__main__":
    main()
