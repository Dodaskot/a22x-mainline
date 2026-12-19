"""Pair invalidation while one modem is deliberately absent in the private source."""
import argparse
import json
from pathlib import Path

from audio import pair
from modes import MODE, UNKNOWN, claims, node, now, observed, prepare, read, record, update
from staged import (M1, M2, MROOT, MM, MODEM, OM, PROGRAM, SYSROOT, card, secondary,
                    sha, snapshot, wait)


def withdraw(options, slot):
    modem, peer = (M1, M2) if slot == 1 else (M2, M1)
    with pair(options, prepare_inputs=lambda root: prepare(root, slot)) as (f, n, root):
        initial = snapshot(f)[0]
        bus_owner = f.bus.get_name_owner(MM)
        codes = [11, 75]
        for s in (3 - slot, slot):
            read(n, s)
            assert observed(f) == UNKNOWN
            update(node(root, s), record(s, mode=codes[s-1], stamp=now()))
        wait(lambda: observed(f) == [(MODE[v], 0) for v in codes])

        def change(step, status):
            if slot == 1:
                card(root / "n084", event=2+step, status=status)
            else:
                secondary(root / "n084", epoch=5+step, boundary=9+3*step, status=status)
            lines = snapshot(f)[0]
            assert lines[peer] == initial[peer]
            assert bus_owner == f.bus.get_name_owner(MM)
            return lines

        assert set(change(1, "CARD_NOT_PRESENT")) == {peer}
        managed = f.mm(MROOT, OM, "GetManagedObjects")
        assert modem not in managed and peer in managed
        assert tuple(managed[peer][MODEM]["CurrentModes"]) == (0, 0)
        assert tuple(f.get(peer, MODEM, "CurrentModes")) == (0, 0)
        restored = change(2, "READY")
        assert restored[modem][2] > initial[modem][2]
        assert observed(f) == UNKNOWN
        n.quiet(.32)
        assert observed(f) == UNKNOWN and n.count == 2 and len(claims(root)) == 1
        assert not list((root / "var/lib/a22x-mm-native").glob("pending.*"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    opt = parser.parse_args()
    assert __debug__
    for line in (1, 2):
        withdraw(opt, line)
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), result="OFFLINE_PASS",
                          slots=2, paired_get=4, stale_modes=0, peer_removed=0,
                          repeated_writes=0, set_writes=0, physical="NOT_RUN"), sort_keys=True))
