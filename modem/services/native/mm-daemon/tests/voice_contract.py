"""Differential CS management on both slots against a SHA-locked D18 Modemd.

Use original Python admission, call/list mapping, command encoder and per-SIM
routing. Modemd is never constructed. Its final file operation, timers and
media actions terminate at in-memory test doubles inside the private lab.
"""
import argparse
import contextlib
import io
import json
from pathlib import Path
from types import SimpleNamespace

from voice_selected import (M1, M2, PROGRAM, SYSROOT, CORE, VOICE, CALL, Deferred,
                            dual, one, own, grant, pair, row, sha)
from authority_provider import arguments, reference


class Capture(io.StringIO):
    def __init__(self, path, mode, accepted, out):
        super().__init__()
        assert path == accepted and mode == "w"
        self.out = out

    def close(self):
        if not self.closed:
            self.out.append(self.getvalue())
        super().close()


class D18:
    def __init__(self, m, slot, modem, active, waiter=None):
        self.m = m
        self.slot = slot
        self.d = d = object.__new__(m.Modemd)
        d.present, d.blocked, d.owns_bus_name = True, False, True
        d.volte_path, d.multi_paths, d.multi_draining = None, {}, False
        d.cs_action, d.cs_query, d.cs_recheck, d.cs_closing = None, None, False, {}
        d.call_lane, d.cs_enabled, d.voice_attempts = slot-1, True, {}
        d.dtmf, d.dtmf_path, d.dtmf_on = [], None, False
        d.calls = {str(active):1}
        if waiter:
            d.calls[str(waiter)] = 2
        d.persim = p = object.__new__(m.PerSim)
        p.owner = d
        p.owner_of = {path:(slot-1, 1) for path in d.calls}
        p.require = lambda lane, generation: self.check(lane == slot-1 and generation == 1)
        assert p.lane_for(modem) == slot-1 and p.VOICE == VOICE
        for path, ident in d.calls.items():
            first = ident == 1
            fields = dict(m.CALL_PROPS, Direction=m.V("i", 2 if first else 1),
                          State=m.V("i", 4 if first else 6),
                          StateReason=m.V("i", 3 if first else 2),
                          Number=m.V("s", "" if first else "00000002"))
            m.PROPS[path] = {CALL:fields}
        d._sec_head = lambda: 1
        d.ims_owns_voice = lambda: False
        d.require_local_audio = d.audio = lambda: None
        d.announce = d.emit = lambda *_: None
        d.update = lambda path, interface, **values: m.PROPS[path][interface].update(values)
        d.cs_hold_capabilities()
        self.sent, self.timers = [], []
        d.write_transaction = self.sent.append
        m.open = lambda path, mode: Capture(path, mode, m.CALLS, self.sent)
        m.GLib = SimpleNamespace(timeout_add=lambda delay, *_: self.timers.append(delay))

    @staticmethod
    def check(value):
        assert value

    def invoke(self, route):
        with contextlib.redirect_stdout(io.StringIO()):
            target, interface, method, _, *args = route
            assert self.d.voice_call(target, interface, method, args) is None

    def compare(self, f):
        for path in self.d.calls:
            for field in ("State", "StateReason", "Direction", "A22xCanHold"):
                assert self.d.call_value(path, field) == f.get(path, CALL, field), field
        return 4*len(self.d.calls)


def compare(args, m, slot, modem, other, method):
    with pair(args, prepare_inputs=grant) as (f, n, root):
        if method == "A22xSetHeld":
            active, waiter = one(f, n, root, slot, modem), None
            route = (active, CALL, method, "b", True)
            post = [row(1, 1, 2)]
        else:
            active, waiter = dual(f, n, root, slot, modem)
            route = (modem, VOICE, method, "")
            post = [row(1, 1, 2), row(2, 0, 1, b"00000002")]
            if method == "HangupAndAccept":
                post.pop(0)
            elif method in ("Accept", "Hangup"):
                route = (waiter, CALL, method, "")
                if method == "Hangup":
                    post = [row(1, 1, 1)]
            elif method == "release-active":
                route = (active, CALL, "Hangup", "")
                post.pop(0)

        ref = D18(m, slot, modem, active, waiter)
        fields = ref.compare(f)
        try:
            ref.invoke((other, VOICE, "HoldAndAccept", ""))
        except m.PerSimRefused:
            pass
        else:
            raise AssertionError("wrong subscription accepted")
        own(f, other, VOICE, "HoldAndAccept", CORE+"WrongState")
        assert not ref.sent
        ref.invoke(route)
        assert ref.timers == [800, 3000]
        request = Deferred(f, *route)
        request.waiting()
        tx, = ref.sent
        port, body = tx.split(" ")
        assert port == "raw" and body.startswith("0c0703")
        # D18's command() adds the second-port suffix to raw 02 and raw 16
        # only. Match all 85 bytes, while requiring the actual slot here.
        assert n.read(slot, "0c0703") == bytes.fromhex(body[6:]) and len(body) == 176
        fields += ref.compare(f)
        request.waiting()
        inventory = bytes([len(post)]) + b"".join(post)
        ref.d.cs_list(inventory)
        n.call(slot, "020602" + inventory.hex())
        request.end()
        fields += ref.compare(f)
        assert not ref.d.cs_action and len(ref.sent) == 1
        n.quiet(.03)
        return fields


def main():
    if not __debug__:
        raise SystemExit(2)
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--contract", type=Path, required=True)
    args = parser.parse_args()
    m, _ = reference(args).modules()
    matches, traces = 0, 0
    for slot, modem, other in ((1, M1, M2), (2, M2, M1)):
        for method in ("HoldAndAccept", "HangupAndAccept", "A22xSetHeld", "Accept", "Hangup", "release-active"):
            matches += compare(args, m, slot, modem, other, method)
            traces += 1
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), slots=2, result="OFFLINE_PASS",
                          python=args.daemon_sha256, traces=traces, wrong_slot=traces, fields=matches,
                          bodies=traces, source_port_differences=traces//2, physical="NOT_RUN", retries=0),
                     sort_keys=True))


if __name__ == "__main__":
    main()
