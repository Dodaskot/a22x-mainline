"""Inspect both legs, one audio lease and its private helpers during a swap."""
import argparse
import json
from pathlib import Path

from audio import control, exited, props
from io_fixture import Deferred
from n084 import CALL, CORE, VOICE, own
from staged import M1, M2, PROGRAM, SYSROOT, sha, snapshot, wait
from voice_fixture import row
from voice_selected import dual, grant, pair, pending, read, table


def identities(root):
    # These are the synthetic children inside the same private PID namespace.
    return tuple((root / name).read_bytes() for name in ("voice.pid", "wake.pid"))


def exact(f, root, children):
    states = props(f)
    assert states["Speaker"] and states["Mute"]
    assert identities(root) == children
    assert (root / "run/a22x-voice-ctl").read_bytes() == b"route=speaker\nmute=1\n"
    for helper in children:
        assert Path("/proc", str(int(helper))).is_dir()


def change(options, slot, modem, operation):
    release = operation != "hold"
    with pair(options, prepare_inputs=grant) as (f, n, root):
        first, second = dual(f, n, root, slot, modem)
        assert control(f, "SetSpeaker", True)
        assert control(f, "SetMute", True)
        children = identities(root)
        exact(f, root, children)
        before = pending(root)
        assert len(before) == 2
        outgoing, waiting = row(1, 1, 1), row(2, 0, 6, b"00000002")
        table(n, slot, outgoing, waiting)
        # Repeated, identical lists are observations only.
        n.quiet(.04)
        exact(f, root, children)
        assert pending(root) == before
        request = Deferred(f, modem, VOICE, "HangupAndAccept" if release else "HoldAndAccept")
        read(n, slot, 2 if release else 4)
        assert len(pending(root) - before) == 1
        for path in (first, second):
            assert snapshot(f)[1][path] == (slot, 1, True)
        own(f, first, CALL, "SendDtmf", CORE+"InProgress", "s", "1")
        exact(f, root, children)
        request.waiting()
        if operation == "refusal":
            n.sec(slot, "8001/2", "0c07032481")
            request.end(CORE+"Failed")
            assert not n.read(slot, "020602")
            table(n, slot, outgoing, waiting)
            n.quiet(.05)
            assert pending(root) == before
            assert (f.get(first, CALL, "State"), f.get(second, CALL, "State")) == (4, 6)
            exact(f, root, children)
            return
        next_list = [] if release else [row(1, 1, 2)]
        next_list.append(row(2, 0, 1, b"00000002"))
        table(n, slot, *next_list)
        request.end()
        assert (f.get(first, CALL, "State"), f.get(second, CALL, "State")) == (7 if release else 5, 4)
        assert not snapshot(f)[1][second][2]
        exact(f, root, children)
        table(n, slot, *next_list)
        n.quiet(.06)
        exact(f, root, children)
        n.call(slot, "02050300000204")
        wait(lambda: f.get(second, CALL, "State") == 7)
        if not release:
            assert not n.read(slot, "020602")
            n.call(slot, "02050300000104")
            wait(lambda: f.get(first, CALL, "State") == 7)
        wait(lambda: exited(root) and not pending(root))
        assert not any(props(f).values())
        assert not (root / "run/a22x-voice-ctl").exists()
        n.quiet(.06)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    inputs = parser.parse_args()
    for slot_, modem_ in ((1, M1), (2, M2)):
        for mode_ in ("hold", "release", "refusal"):
            change(inputs, slot_, modem_, mode_)
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), slots=2,
                          result="OFFLINE_PASS", physical="NOT_RUN", pairs=4,
                          refusals=2, tone_blocks=6, helper_replacements=0,
                          mixer_resets=4, helpers="synthetic host"), sort_keys=True))
