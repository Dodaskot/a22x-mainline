"""Run one private MM with CB, MMS, independent SIM2 SMS, Enable and an idle NM."""
import argparse
import json
import os
import tempfile
from pathlib import Path

import cb
import mms
from data import counts, spin
from enable import CORE, denied
from inbox import clean, listing, push, quiet, requests, row
from private_fixture import SMS
from selected import put
from staged import M1, M2, PROGRAM, SYSROOT, sha, snapshot


def exercise(options):
    broadcast = None

    def prepare(root):
        nonlocal broadcast
        broadcast = cb.Source(root, None)
        put(root / "run/cb-test-only", options.helper.read_bytes(), 0o700)

    with mms.selected(options, prepare_fixture=prepare) as (f, n, root, fd, nm):
        origin = snapshot(f)[0]
        before = counts(root)
        assert not cb.count(f, 0)
        mms.verify(f, False)
        # Interleave two halves of one alert with a witnessed MMS and a peer SMS.
        cb.take(f)
        broadcast.push(cb.SERIAL, "page two", 0x22)
        alert, = cb.count(f, 1)
        cb.check(f, alert, cb.SERIAL)
        assert not broadcast.events.read_bytes()
        mms.put(root, mms.witness(f, 1))
        spin(lambda: mms.active(f))
        mms.verify(f, True)
        push(n, fd, [mms.wap(1, part=2), row(2, 2, "S"), mms.wap(3, part=1)])
        spin(lambda: len(listing(f, M1)) == len(listing(f, M2)) == 1)
        binary, = listing(f, M1)
        peer, = listing(f, M2)
        assert binary != peer and alert not in (binary, peer)
        assert f.get(peer, SMS, "Text") == "S"
        mms.retrieve(bytes(f.get(binary, SMS, "Data")))
        broadcast.push(cb.SERIAL, "page one ", 0x12)
        spin(lambda: f.get(alert, cb.CBM, "State") == 2)
        cb.check(f, alert, cb.SERIAL, "page one page two")
        broadcast.seen(b"C")
        spin(lambda: cb.journal(broadcast) == [2])
        assert cb.events(f) == [("List", [alert]), ("Added", alert), ("Received", alert)]
        # No marker can be changed through Enable while the bearer is connected.
        denied(f, M1, "Enable", "b", [False], CORE + "InProgress")
        assert not (root / "run/a22x-data-off").exists()
        mms.verify(f, True)
        requests(f, [(M1, binary)])
        assert cb.count(f, 1) == [alert] and listing(f, M2) == [peer]
        spool = root / "var/lib/a22x-sms"
        assert len(list((spool / "read").glob("*.sim1.hex"))) == 2
        mms.put(root, b"")
        spin(lambda: not mms.active(f))
        mms.verify(f, False)
        assert cb.count(f, 1) == [alert] and not listing(f, M1)
        f.mm(M1, cb.CELL, "Delete", "o", alert)
        assert not cb.count(f, 0)
        assert cb.events(f) == [("List", []), ("Deleted", alert)]
        broadcast.push(cb.SERIAL, "duplicate")
        quiet(fd)
        assert not cb.count(f, 0) and broadcast.events.read_bytes() == b"C"
        assert listing(f, M2) == [peer] and f.get(peer, SMS, "Text") == "S"
        assert not nm.writes and counts(root) == before and not n.count
        assert clean(root) and snapshot(f)[0] == origin


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    opt = parser.parse_args()
    assert __debug__ and os.geteuid() == 0 and os.environ.get("TMPDIR") == "/tmp"
    assert not ({"DBUS_SESSION_BUS_ADDRESS", "DBUS_SYSTEM_BUS_ADDRESS"} & os.environ.keys())
    with tempfile.TemporaryDirectory(prefix="paired-mm-") as directory:
        opt.helper = cb.build_helper(Path(directory))
        exercise(opt)
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), result="OFFLINE_PASS",
                          slots=2, cb_pages=2, cb_effects=1, archived_parts=2, peer_sms=1,
                          connected_enable_refused=True, nm_writes=0, radio_requests=0,
                          duplicate_commands=0, physical="NOT_RUN"), sort_keys=True))
