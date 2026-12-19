"""Exercise the actual fd128e7 inbox consumer, without its constructor."""
import contextlib
import io
from types import SimpleNamespace
from unittest.mock import patch

from reference import Snapshot, SOURCES, Source
from store_fixture import Row, VERSION


SNAPSHOT = Snapshot(VERSION,
    "a79d5cf3bfa6a802b0f700d54f2c277b4ad0d691f716af1dc1a7811eeca08034",
    "3e49b2d5c2ee8c6313a00ddbc5ee90f268f33a76a77f20ad06f3ca5748cce135",
    "8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1")


def forbidden(*_, **__):
    raise AssertionError("unexpected external action")


def deliver(number, lane, text, part=None, more=False):
    # Synthetic SMS-DELIVER. Use a reserved local test sender and UTC.
    address = bytes([8, 0x81, 0, 0, 0, 0x10])
    when = bytes([0x62, 0x21, 0x51, 0x21, 0, 0, 0])
    header = bytes([5, 0, 3, 10, 2, part]) if part else b""
    user = header + text.encode("utf-16-be")
    flags = (64 if header else 0) | (4 if more else 0)
    body = bytes([0, flags]) + address + bytes([0, 8]) + when + bytes([len(user)]) + user
    return Row(number, lane, (bytes([2, 1, 0, 0, number, len(body)]) + body).hex())


def messages():
    return [deliver(1, 0, "один"), deliver(2, 1, "один"),
            deliver(3, 0, "один"),   # same bytes except IPC id
            deliver(4, 1, "один", more=True),  # different TP-MMS, consumer dedup
            deliver(5, 0, "A", part=2), deliver(6, 1, "Б", part=2),
            deliver(7, 1, "2", part=1), deliver(8, 0, "1", part=1)]


def consume(f):
    with patch.dict(SOURCES, {"storage": SNAPSHOT}):
        m, _ = Source("storage", git_snapshot=True).modules()
    m.INBOX, m.READ = f.inbox, f.root / "read"
    m.open = m._read_text = m._new_events = m.slot2_sample_now = forbidden
    m.CALLS = m.CALLS1 = None
    d = object.__new__(m.Modemd)
    d.calls, d.sms, d.outbox, d.objects = {}, {}, [], {}
    d.announced, d.cs_closing = set(), set()
    d.n, d.ref, d.call_lane, d.sim2 = 0, 0, 0, None
    d.owns_bus_name, d.present, d.blocked = True, True, False
    d.export = lambda *_: 1
    d.command = d.write_transaction = forbidden
    d.mms = SimpleNamespace(check=lambda: None, collect=lambda *_: False, deliver=lambda _: None)
    events = []
    d.emit = lambda path, iface, name, args: events.append((path, iface, name, args.unpack()))
    d.update = lambda path, iface, **values: m.PROPS[path][iface].update(values)
    with patch.dict("os.environ", {"A22X_PERSIM_LEGACY_SMS": ""}):
        d.persim = m.PerSim(d)
    d.persim.exported = lambda: True
    d.persim.card_now = lambda n: (11 + n, SimpleNamespace(sample=SimpleNamespace(cs=6)))
    with contextlib.redirect_stdout(io.StringIO()):
        assert d.sms_poll()
        assert len(d.sms) == 4 and len(list(m.READ.glob("*.hex"))) == 1
        assert d.sms_poll() and len(d.sms) == 4
        for lane, modem in enumerate((m.MODEM, m.MODEM2)):
            listed, = d.message_call(modem, d.persim.MSG, "List", ()).unpack()
            assert len(listed) == 2
            added = [payload[0] for path, iface, name, payload in events
                     if (path, iface, name) == (modem, d.persim.MSG, "Added") and payload[1] is True]
            assert sorted(listed) == sorted(added)
            assert all(d.persim.lane_of(path) == lane for path in listed)
            props = [m.PROPS[path][m.I + ".Sms"] for path in listed]
            assert all(p["State"].unpack() == 3 for p in props)
            assert {p["Text"].unpack() for p in props} == {"один", ("1A", "2Б")[lane]}
    return dict(daemon=SNAPSHOT.daemon, received=4, added=4, modem_count=2, duplicates=0)
