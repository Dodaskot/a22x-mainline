"""Verify admission and no replay after legacy, single-target oFono controls."""
import json

from owner_mm_pair import (CALL, ERR, FDO, MODEMS, OF, SYSROOT, VC, VOICE, Deferred,
                           arguments, discovery, pair, refused, roster, sha, snapshot, wait)


def lifecycle(options, slot, mode):
    with pair(options) as (f, peer, _):
        radios = discovery(f)
        radio, other = radios[slot], radios[3 - slot]
        modem = MODEMS[slot]

        def calls():
            return {str(p): str(d["State"]) for p, d in f.of(radio, VC, "GetCalls")}

        def request(path, iface, method):
            return Deferred(f, path, OF + "." + iface, method, name=OF)

        peer.event(3, 0x0202, seq=1, slot=slot, tag=0)
        assert not peer.read(7, slot)
        incoming = roster(1, 0, 5, b"00000001")
        peer.event(2, 0x0206, b"\x01" + incoming, seq=2, tag=0)
        wait(lambda: len(calls()) == 1)
        path, = calls()
        active, = f.mm(modem, VOICE, "ListCalls")
        assert calls() == {path: "incoming"}
        assert f.get(active, CALL, "State") == 3 and not peer.markers()
        f.of(other, VC, "HangupAll")
        peer.quiet()
        answer = request(path, "VoiceCall", "Answer")
        assert not peer.read(2, slot)
        answer.waiting()
        if mode in ("reject", "unknown"):
            peer.ack(2 if mode == "reject" else 3)
            answer.end(ERR + ("Failed" if mode == "reject" else "Timedout"))
            peer.quiet()
            assert calls() == {path: "incoming"}
            assert [(op, lane) for op, lane, _, _ in peer.log] == [(7, slot), (2, slot)]
            return dict(slot=slot, mode=mode, state="incoming", tx=[7, 2])
        peer.ack()
        answer.end()
        assert calls() == {path: "incoming"} and snapshot(f)[1][active] == (slot, 1, True)
        peer.event(3, 0x0205, b"\x00\x00\x01\x03", seq=3, tag=0)
        wait(lambda: calls() == {path: "active"})
        assert snapshot(f)[1][active] == (slot, 1, False)
        refused(f, ERR + "NotAvailable", path, "VoiceCall", "Answer")
        if mode.startswith("dual"):
            peer.event(3, 0x0202, seq=4, tag=0)
            assert not peer.read(7, slot)
            live = roster(1, 0, 1, b"00000001")
            peer.event(2, 0x0206, b"\x02" + live + roster(2, 0, 6, b"00000002"), seq=5, tag=0)
            wait(lambda: sorted(calls().values()) == ["active", "waiting"])
            if mode == "dual-all":
                refused(f, ERR + "NotImplemented", radio, VC, "HangupAll")
            elif mode == "dual-one":
                refused(f, ERR + "NotImplemented", path, "VoiceCall", "Hangup")
            peer.quiet()
            peer.event(3, 0x0205, b"\x00\x00\x02\x04", seq=6, tag=0)
            assert not peer.read(7, slot)
            peer.event(2, 0x0206, b"\x01" + live, seq=7, tag=0)
            wait(lambda: calls() == {path: "active"})
            assert snapshot(f)[1][active] == (slot, 1, False)
        end = request(radio, VC, "HangupAll") if mode == "all" else request(path, "VoiceCall", "Hangup")
        # Distinguish the old local latch from a new, explicit successful
        # release. The waiting leg must have ended before this request.
        codes = [7, 2, 7, 7] if mode.startswith("dual") else [7, 2]
        if options.previous and mode in ("dual-all", "dual-one"):
            end.end(ERR + "InProgress")
            assert calls() == {path: "active"} and len(peer.markers()) == 1
            reply = "blocked-before-fix"
        else:
            assert not peer.read(3, slot)
            codes.append(3)
            end.waiting()
            if mode == "lost-release":
                peer.ack(3)
                end.end(ERR + "Timedout")
                peer.ack()
                # Simulate another client after an uncertain submission.
                # It must never reach the synthetic peer.
                refused(f, ERR + "InProgress", path, "VoiceCall", "Hangup")
                assert peer.markers()
                reply = "uncertain-blocked"
            else:
                peer.ack()
                end.end()
                wait(lambda: not calls() and not peer.markers())
                refused(f, FDO + "UnknownObject", path, "VoiceCall", "GetProperties")
                reply = "ok"
        peer.quiet()
        assert [(op, lane) for op, lane, _, _ in peer.log] == [(op, slot) for op in codes]
        return dict(slot=slot, mode=mode, states=sorted(calls().values()), reply=reply,
                    tx=codes, markers=len(peer.markers()))


def run(options):
    assert options.mm6
    modes = ("one", "all", "reject", "unknown", "lost-release", "dual-control", "dual-all",
             "dual-one")
    results = [lifecycle(options, s, m) for s in (1, 2) for m in modes]
    assert sha(options.mm) == options.mm_sha256 and sha(options.owner) == options.owner_sha256
    print(json.dumps(dict(result="REPRODUCED" if options.previous else "OFFLINE_PASS",
                          owner=options.owner_sha256, mm=options.mm_sha256, qemu=bool(SYSROOT),
                          scenarios=results, physical="NOT_RUN", retries=0), sort_keys=True))


if __name__ == "__main__":
    run(arguments())
