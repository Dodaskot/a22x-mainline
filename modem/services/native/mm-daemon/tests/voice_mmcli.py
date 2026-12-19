"""Stock mmcli clients, isolated D-Bus and a selected, synthetic n084 FIFO."""
import argparse
import json
from pathlib import Path

from voice_selected import (M1, M2, PROGRAM, SYSROOT, CALL, CORE, VOICE, Deferred,
                            dual, grant, pair, pending, read, row, sha, table)
from n084 import mono
from staged import refused
from ussd_selected import command


def exercise(options, slot, modem, release, fail):
    with pair(options, prepare_inputs=grant) as (f, n, root):
        first, second = dual(f, n, root, slot, modem)
        initial = pending(root)
        paths = f.cli("-m", modem, "--voice-list-calls")
        assert first in paths and second in paths
        option = "--voice-hangup-and-accept" if release else "--voice-hold-and-accept"
        with command(f, modem, option) as req:
            read(n, slot, 2 if release else 4)
            assert len(pending(root)-initial) == 1
            n.quiet(.04)
            assert req.poll() is None
            if fail:
                n.sec(slot, "8001/2", "0c07032481")
                assert not n.read(slot, "020602")
                table(n, slot, row(1, 1, 1), row(2, 0, 6, b"00000002"))
            else:
                rows = [] if release else [row(1, 1, 2)]
                table(n, slot, *rows, row(2, 0, 1, b"00000002"))
            out, err = req.communicate(timeout=6)
            if fail:
                assert req.returncode and CORE+"Failed" in err and not out
                assert pending(root) == initial
            else:
                assert not req.returncode and not err and out.strip() == "operation successful"
        assert f.get(first, CALL, "State") == (4 if fail else 7 if release else 5)
        assert f.get(second, CALL, "State") == (6 if fail else 4)
        n.quiet(.06)


def crossing(options, slot, modem):
    with pair(options, prepare_inputs=grant) as (f, n, root):
        first, _ = dual(f, n, root, slot, modem)
        req = Deferred(f, modem, VOICE, "HangupAll")
        read(n, slot, 1)
        n.call(slot, "02050300000204")
        assert not n.read(slot, "020602")
        req.waiting()
        # The proof of a sole survivor has already been superseded by a
        # new incoming indication in this same atomic snapshot.
        node = "calls" if slot == 1 else "calls1"
        path = n.root/node
        lines = path.read_text().splitlines()
        for data in ("02060201"+row(1, 1, 1).hex(), "020203"):
            n.seq[node] += 1
            lines.append(f"{n.seq[node]} {mono()} {data}")
        n.publish(node, lines[-8:])
        req.end(CORE+"WrongState")
        n.quiet(.1)
        assert f.get(first, CALL, "State") == 4 and pending(root)
        f.shutdown()
        refused(f)
        n.quiet(.03)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    args = parser.parse_args()
    for slot_, modem_ in ((1, M1), (2, M2)):
        for release_ in (False, True):
            for fail_ in (False, True):
                exercise(args, slot_, modem_, release_, fail_)
        crossing(args, slot_, modem_)
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), slots=2, result="OFFLINE_PASS",
                          mmcli=16, accepted=4, refused=4, stale_survivor=2, physical="NOT_RUN", retries=0),
                     sort_keys=True))
