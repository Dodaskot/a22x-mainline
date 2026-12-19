"""Private selected MM, synthetic driver and local-only MMSC over a socket pair."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import socket
import time

from adapters import primary_reply
from audio import pair
from data import BEARER, BEARERS, Network, U, cli, counts, spin
from inbox import clean, listing, push, quiet, requests, row
from io_fixture import pump
from n084 import CORE, own
from private_fixture import MSG, PROPS, SMS
from profiles import inputs, markers, received
from staged import M1, M2, MROOT, MM, MODEM, OM, PROGRAM, RUN, SIMPLE, SYSROOT, sha, snapshot

MMS = MROOT + "/Bearer/1"
B0 = BEARERS[0]
URL = b"http://mmsc.test/notification"
NOTICE = bytes.fromhex("010601be8c8298") + b"fixture\0" + bytes.fromhex("8d9183") + URL + b"\0"
INTRO = "org.freedesktop.DBus.Introspectable"


def retrieve(data):
    """Use only connected AF_UNIX endpoints. Never resolve a host or open a route."""
    assert data == NOTICE and data.endswith(URL + b"\0")
    payload = bytes.fromhex("8c848d91") + b"synthetic"
    with contextlib.ExitStack() as stack:
        client, server = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        for endpoint in (client, server):
            stack.callback(endpoint.close)
            endpoint.settimeout(1)
        client.sendall(b"GET /notification HTTP/1.1\r\nHost: mmsc.test\r\n\r\n")
        client.shutdown(socket.SHUT_WR)
        assert server.makefile("rb").read() == b"GET /notification HTTP/1.1\r\nHost: mmsc.test\r\n\r\n"
        header = b"Content-Type: application/vnd.wap.mms-message"
        server.sendall(b"HTTP/1.1 200 OK\r\n" + header + b"\r\n\r\n" + payload)
        server.shutdown(socket.SHUT_WR)
        headers, body = client.makefile("rb").read().split(b"\r\n\r\n")
        assert headers == b"HTTP/1.1 200 OK\r\n" + header and body == payload


def wap(seq, slot=1, part=None):
    udh = bytes.fromhex("05040b841234")
    data = NOTICE
    if part is not None:
        udh += bytes((0, 3, 7, 2, part))
        data = NOTICE[:15] if part == 1 else NOTICE[15:]
    frame = bytearray((2, seq, 0, 0, 0, 0, 0, 64, 2, 129, 0x21, 0, 4))
    frame.extend(bytes.fromhex("62215121436500"))
    frame.extend((1 + len(udh) + len(data), len(udh)))
    frame.extend(udh + data)
    frame[5] = len(frame) - 6
    return f"{seq} {slot-1} {frame.hex()}\n"


@contextlib.contextmanager
def selected(options, *, adapters=True, link=True, prepare_fixture=None):
    with contextlib.ExitStack() as stack:
        fds = []

        def setup(root):
            inputs(root, failure=True)
            (root / "run").chmod(0o700)
            (root / "etc/a22x/data-sim").write_text("1\n")
            if link:
                path = root / "run/mms-link.v1"
                path.touch(mode=0o600)
            if prepare_fixture is not None:
                prepare_fixture(root)
            for name in ("home_request_v1", "inbox"):
                fd = os.open(root / "n084" / name, os.O_RDWR | os.O_NONBLOCK | os.O_CLOEXEC)
                stack.callback(os.close, fd)
                fds.append(fd)

        with pair(options, prepare_inputs=setup, adapters=adapters,
                  stable_events=prepare_fixture is not None) as (f, n, root):
            nm = Network(f, 0)
            try:
                home, inbox = fds
                if adapters:
                    spin(lambda: received(home), 9)
                    assert len(os.read(home, 4096)) == 168
                    primary_reply(root / "n084")
                    spin(lambda: not markers(root))
                spin(lambda: "GetSettings" in nm.calls)
                nm.state = 100
                cli(f, "-m", "0", "--simple-connect=ip-type=ipv4v6")
                assert f.get(B0, BEARER, "Connected") and f.get(M1, MODEM, "State") == 11
                yield f, n, root, inbox, nm
                assert not nm.writes and clean(root)
                assert set(counts(root)) == {"ip", "iptables", "ip6tables"}
                n.quiet(.04)
            finally:
                nm.close()


def witness(f, serial, *, life=14, address=41, gen=None, card=2, run=RUN):
    generation = gen if gen is not None else snapshot(f)[0][M1][2]
    now = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
    return (f"v1-run={run} generation={generation} card={card} serial={serial} "
            f"issued_ns={now} until_ns={now+int(life*1_000_000_000)} ipv4=192.0.2.{address} "
            "home=00101 operator=00101 primary=data.test apn=mms.test cid=4 interface=mms0 "
            "role=mms identity=1 isolated=1 confirmed=1\n").encode("ascii")


def put(root, record):
    path = root / "run/mms-link.v1"
    with path.open("r+b", buffering=0) as writer:
        assert writer.write(record) == len(record)
        writer.truncate()


def active(f):
    return MMS in f.get(M1, MODEM, "Bearers")


def verify(f, up, address=41):
    paths = [B0, MMS] if up else [B0]
    assert list(f.mm(M1, MODEM, "ListBearers")) == paths
    assert not list(f.mm(M2, MODEM, "ListBearers"))
    for fields in [f.mm(M1, PROPS, "GetAll", "s", MODEM),
                   f.mm(MROOT, OM, "GetManagedObjects")[M1][MODEM]]:
        assert list(fields["Bearers"]) == paths
        assert fields["MaxBearers"] == fields["MaxActiveBearers"] == 1 + up
    xml = f.mm(MROOT + "/Bearer", INTRO, "Introspect")
    assert ('name="1"' in xml) == up
    if not up:
        own(f, MMS, PROPS, "GetAll", "org.freedesktop.DBus.Error.UnknownObject", "s", BEARER)
        return
    p = f.mm(MMS, PROPS, "GetAll", "s", BEARER)
    assert p["Connected"] and p["Interface"] == "mms0"
    assert p["Properties"] == {"apn": "mms.test", "apn-type": U(8)}
    assert p["Ip4Config"] == {"method": U(2), "address": f"192.0.2.{address}", "prefix": U(24)}
    assert p["Ip6Config"] == {"method": U(0)}
    assert not (p["Stats"] or p["Multiplexed"] or p["Suspended"] or p["ReloadStatsSupported"])
    assert p["ProfileId"] == -1 and p["IpTimeout"] == 20 and p["BearerType"] == 1
    assert tuple(p["ConnectionError"]) == ("", "")
    assert f.get(B0, BEARER, "Ip4Config")["address"] == "192.0.2.3"


def positive(options):
    with selected(options) as (f, n, root, fd, nm):
        spool = root / "var/lib/a22x-sms"
        verify(f, False)
        put(root, witness(f, 1))
        spin(lambda: active(f))
        verify(f, True)
        before = counts(root)
        for path, iface, method, sig, args in [
            (MMS, BEARER, "Connect", "", ()), (MMS, BEARER, "Disconnect", "", ()),
            (M1, MODEM, "DeleteBearer", "o", (MMS,)),
            (M1, SIMPLE, "Disconnect", "o", (MMS,)),
            (M1, SIMPLE, "Connect", "a{sv}", ({"apn": "MMS.TEST"},)),
            (M1, MODEM, "CreateBearer", "a{sv}", ({"apn-type": U(8)},)),
        ]:
            own(f, path, iface, method, CORE + "Unsupported", sig, *args)
        assert counts(root) == before and not nm.writes
        put(root, witness(f, 2, address=42))
        spin(lambda: active(f) and f.get(MMS, BEARER, "Ip4Config")["address"] == "192.0.2.42")
        verify(f, True, 42)
        push(n, fd, [wap(1, part=2), wap(2, part=1), wap(3, part=1), row(4, 2, "B")])
        spin(lambda: len(listing(f, M1)) == len(listing(f, M2)) == 1)
        binary, = listing(f, M1)
        other, = listing(f, M2)
        p = f.mm(binary, PROPS, "GetAll", "s", SMS)
        assert p["Storage"] == 2 and not p["Text"] and p["State"] == 3
        assert not f.get(other, SMS, "Data") and f.get(other, SMS, "Text") == "B"
        assert snapshot(f)[1][binary][0] == 1
        retrieve(bytes(p["Data"]))
        requests(f, [(M1, binary)])
        assert not listing(f, M1) and listing(f, M2) == [other]
        assert len(list((spool / "read").glob("*.sim1.hex"))) == 3
        assert not list((spool / "inbox").glob("*.sim1.hex"))
        push(n, fd, [wap(5)])
        spin(lambda: len(listing(f, M1)) == 1)
        remaining, = listing(f, M1)
        assert bytes(f.get(remaining, SMS, "Data")) == NOTICE
        put(root, b"")
        spin(lambda: not active(f) and not listing(f, M1))
        verify(f, False)
        assert len(list((spool / "inbox").glob("*.sim1.hex"))) == 1
        assert len(list((spool / "read").glob("*.sim1.hex"))) == 3
        quiet(fd)
        pump()
        changes = [(path, args[0], args[1]) for path, iface, key, sig, args in f.signals
                   if iface == PROPS and key == "PropertiesChanged" and sig == "sa{sv}as"]
        assert any(p == M1 and i == MODEM and d.get("MaxBearers") == 2 for p, i, d in changes)
        assert any(p == MMS and i == BEARER and d.get("Connected") == False for p, i, d in changes)
        assert any(p == MMS and i == BEARER and "Ip4Config" in d for p, i, d in changes)
        for target in [binary, remaining]:
            for event in ["Added", "Deleted"]:
                assert sum(path == M1 and iface == MSG and key == event and args[0] == target
                           for path, iface, key, sig, args in f.signals) == 1


def reoffer(options):
    with selected(options) as (f, n, root, fd, _):
        put(root, witness(f, 1, life=4))
        spin(lambda: active(f))
        push(n, fd, [wap(1)])
        spin(lambda: len(listing(f, M1)) == 1)
        first, = listing(f, M1)
        assert bytes(f.get(first, SMS, "Data")) == NOTICE
        spin(lambda: not active(f) and not listing(f, M1))
        own(f, first, PROPS, "GetAll", "org.freedesktop.DBus.Error.UnknownObject", "s", SMS)
        assert len(list((root / "var/lib/a22x-sms/inbox").glob("*.sim1.hex"))) == 1
        put(root, witness(f, 2))
        spin(lambda: active(f) and len(listing(f, M1)) == 1)
        second, = listing(f, M1)
        assert second != first and bytes(f.get(second, SMS, "Data")) == NOTICE
        quiet(fd)
        requests(f, [(M1, second)])
        assert not listing(f, M1)
        assert len(list((root / "var/lib/a22x-sms/read").glob("*.sim1.hex"))) == 1
        quiet(fd)


def boundaries(options):
    with selected(options) as (f, n, root, fd, _):
        for record in [witness(f, 1, gen=99), witness(f, 1, card=9), witness(f, 1, run=RUN + 1),
                       witness(f, 1, life=0), witness(f, 1, life=16),
                       witness(f, 1).replace(b"isolated=1", b"isolated=0"),
                       witness(f, 1).replace(b"confirmed=1", b"confirmed=0")]:
            put(root, record)
            time.sleep(.21)
            verify(f, False)
        put(root, witness(f, 2, life=1.5))
        spin(lambda: active(f))
        spin(lambda: not active(f))
        put(root, witness(f, 2))
        time.sleep(.25)
        verify(f, False)
        push(n, fd, [row(1, 1, "A")])
        spin(lambda: len(listing(f, M1)) == 1)
        plain, = listing(f, M1)
        assert f.get(plain, SMS, "Text") == "A" and not f.get(plain, SMS, "Data")
        put(root, witness(f, 3))
        spin(lambda: active(f))
        (root / "run/mms-link.v1").unlink()
        spin(lambda: not active(f))
        verify(f, False)
        assert listing(f, M1) == [plain]
        quiet(fd)
    with selected(options, adapters=False) as (f, n, root, fd, _):
        put(root, witness(f, 1))
        time.sleep(.25)
        verify(f, False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    opt = parser.parse_args()
    assert __debug__
    positive(opt)
    reoffer(opt)
    boundaries(opt)
    print(json.dumps({"result": "OFFLINE_PASS", "qemu": bool(SYSROOT), "program": sha(PROGRAM),
                      "private_bus": True, "fake_mmsc": 1, "wireless": "NOT_RUN",
                      "durable_archive_files": 4, "withdrawn_inbox_files": 1, "blocked_mutations": 6,
                      "reconfirmed_after_expiry": 1, "duplicate_ack": 0,
                      "real_mmsc": "NOT_RUN"}, sort_keys=True))
