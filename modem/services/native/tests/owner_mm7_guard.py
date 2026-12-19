"""Guarded oFono admission against private Rust MM only.

The selected MM profile is deliberately separate. Its own tests must reject
competing oFono ownership. No host paths, host bus or real markers are used.
"""
import json
import subprocess

from owner_mm7 import (Deferred, MM, MODEMS, MESSAGES, MSG, NUMBER, OF, SMS, SYSROOT,
                       arguments, bridge, card, discovery, draft, invalidated, names,
                       owner_args, secondary, sha, snapshot, upstream, wait)
from io_fixture import pair
from owner_service import Profile, manager


def signature(path):
    stat = path.stat()
    return path.read_bytes(), stat.st_ino, stat.st_ctime_ns, stat.st_mode


def require_output(f, cmd, expected):
    assert f.address == "unix:path=" + str(f.socket) and f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    assert cmd.count("--bus-socket") == 1 and cmd[cmd.index("--bus-socket") + 1] == str(f.socket)
    previous = f.bus.name_has_owner(OF)
    result = subprocess.run(cmd, capture_output=True, timeout=8, env=f.environment, text=True)
    assert f.bus.name_has_owner(OF) == previous
    if expected == "PREPARED":
        assert result.returncode == 0 and result.stdout == "PREPARED\n" and not result.stderr, result
    else:
        assert result.returncode != 0 and not result.stdout and result.stderr == "Error: " + expected + "\n", result


def move(f, root, slot):
    if slot == 1:
        card(root, event=9)
    else:
        secondary(root, epoch=8, boundary=21)
    lines, children = snapshot(f)
    assert not children and lines[MODEMS[slot]][2] == 2 and lines[MODEMS[3-slot]][2] == 1


def exercise(options, extended, scenario, slot):
    modem = MODEMS[slot]
    with pair(options.mm, voice=extended) as (f, peer, root), manager(f, f.service.pid):
        identity = f.bus.get_name_owner(MM)
        start = snapshot(f)
        assert not start[1] and [start[0][m][2:] for m in MODEMS.values()] == [(1, 0x47), (1, 0x47)]
        p = Profile(f, owner_args(f, options.owner))
        p.init()
        assert not f.bus.name_has_owner(OF)
        if scenario == "pending":
            stored = draft(f, modem)
            request = Deferred(f, stored, SMS, "Send")
            peer.lookup(slot)
            peer.read(5, slot, part=1, total=1)
            assert snapshot(f)[1][stored] == (slot, 1, True)
            require_output(f, p.prepare, "Reconcile")
            assert not p.pending.exists() and not p.active.exists()
            request.waiting()
            peer.quiet()
            peer.sms()
            request.end()
            assert f.get(stored, SMS, "State") == 5 and not peer.markers()
            applied = "refused-pending"
        else:
            require_output(f, p.prepare, "PREPARED")
            p.record(p.pending)
            prepared = signature(p.pending)
            assert not p.active.exists()
            if scenario == "before":
                move(f, root, slot)
                require_output(f, p.service, "Reconcile")
                assert not p.active.exists() and signature(p.pending) == prepared
                applied = "refused-generation"
            else:
                with bridge(f, p.service) as worker:
                    ofono = f.bus.get_name_owner(OF)
                    active = signature(p.active)
                    assert active[0] == prepared[0] and not p.pending.exists()
                    old = discovery(f)
                    move(f, root, slot)
                    wait(lambda: names(f).get(slot, "").endswith("_g2"))
                    fresh = discovery(f)
                    assert fresh[3-slot] == old[3-slot] and fresh[slot] != old[slot]
                    invalidated(f, old[slot])
                    upstream(f, options.scripts, "list-modems", fresh)
                    peer.quiet()
                    queued = f.of(fresh[slot], MESSAGES, "SendMessage", "ss", NUMBER, "new")
                    assert queued.startswith(fresh[slot] + "/message_")
                    assert not peer.read(4, slot, generation=2)
                    from io_fixture import CENTRE
                    peer.event(2, 0x040a, CENTRE, 1)
                    peer.seq[slot] = 1
                    peer.read(5, slot, generation=2, part=1, total=1)
                    message, = f.mm(modem, MSG, "List")
                    assert snapshot(f)[1][message] == (slot, 2, True)
                    assert not f.mm(MODEMS[3-slot], MSG, "List")
                    peer.sms()
                    wait(lambda: not f.of(fresh[slot], MESSAGES, "GetMessages"))
                    assert f.get(message, SMS, "State") == 5
                    assert worker.poll() is None and f.bus.get_name_owner(OF) == ofono
                    assert signature(p.active) == active and not p.pending.exists()
                assert signature(p.active) == active and not p.pending.exists()
                applied = "accepted-current"
        assert not f.bus.name_has_owner(OF) and f.bus.get_name_owner(MM) == identity
        assert f.service.poll() is None
        peer.quiet()
        assert not peer.markers()
        expected = [] if scenario == "before" else [(4, slot), (5, slot)]
        assert [(op, lane) for op, lane, _, _ in peer.log] == expected
        return dict(scenario=scenario, slot=slot, extended=extended, admission=applied,
                    mm_same=True, frames=len(peer.log), repeated_writes=0)


def run(opt):
    assert opt.mm6 and not opt.previous
    rows = [exercise(opt, profile, scenario, s) for profile in (False, True)
            for s in (1, 2) for scenario in ("before", "after", "pending")]
    assert sha(opt.mm) == opt.mm_sha256 and sha(opt.owner) == opt.owner_sha256
    print(json.dumps(dict(result="OFFLINE_PASS", bus="private dbus-daemon", qemu=bool(SYSROOT),
                          mm=opt.mm_sha256, owner=opt.owner_sha256, guarded=rows,
                          physical="NOT_RUN", selected_mm="NOT_RUN"), sort_keys=True))


if __name__ == "__main__":
    run(arguments())
