"""Exercise the shared SEC cursor on synthetic files and a private D-Bus."""
import json

from staged import PROGRAM, SYSROOT, card, refused, secondary, sha, snapshot, wait, write
from n084 import USSD, mono, pair
from ussd import SLOTS, Invocation, check_frame


def begin(f, nodes, slot, modem):
    assert f.get(modem, USSD, "State") == 1
    assert not f.get(modem, USSD, "NetworkRequest")
    request = Invocation(f, modem, False, "Initiate", "*123#")
    check_frame(nodes.read(slot, "0c0801"), "Initiate")
    wait(lambda: f.get(modem, USSD, "State") == 2)
    assert len(nodes.marker()) == 1
    return request


def change_peer(slot, modem, peer):
    with pair() as (f, nodes):
        request = begin(f, nodes, slot, modem)
        if slot == 1:
            secondary(nodes.root, epoch=8, boundary=21)
        else:
            card(nodes.root, event=9)
        wait(lambda: snapshot(f)[0][peer][2] > 1)
        assert snapshot(f)[0][modem][2] == 1
        request.waiting()
        # One atomic snapshot, more rows than the budget for a single turn.
        first = nodes.seq["sec"] + 1
        rows = [f"{i} {mono()} ipc{slot-1} 8001/2 0c07032481" for i in range(first, first+38)]
        rows.append(f"{first+38} {mono()} ipc{2-slot} 0c08/3 0144044c617465")
        rows.append(f"{first+39} {mono()} ipc{slot-1} 0c08/3 014404446f6e65")
        write(nodes.root/"sec", "\n".join(rows)+"\n")
        nodes.seq["sec"] += len(rows)
        request.end(("Done",))
        assert not nodes.marker()
        for path in (modem, peer):
            assert f.get(path, USSD, "State") == 1
            assert not snapshot(f)[0][path][3] & 8
        nodes.quiet()
        assert nodes.count == 1


def gap(slot, modem):
    with pair() as (f, nodes):
        request = begin(f, nodes, slot, modem)
        nodes.add("sec", f"ipc{slot-1} 0c08/3 014404446f6e65", advance=2)
        wait(lambda: f.service.poll() is not None)
        assert f.service.returncode == 73 and len(nodes.marker()) == 1
        refused(f)
        nodes.quiet()
        assert nodes.count == 1
        assert ("Done",) not in request.rows


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    for slot, modem, peer in SLOTS:
        change_peer(slot, modem, peer)
        gap(slot, modem)
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), slots=2, result="OFFLINE_PASS",
                          surviving_peer_changes=2, rows_per_batch=40, refused_gaps=2,
                          refused_restarts=2, physical="NOT_RUN", retries=0), sort_keys=True))
