"""One real D18 method invocation per synthetic poll. No live source or bus."""
import argparse
import ast
import hashlib
import itertools
import json
from pathlib import Path
import runpy
import subprocess
from types import SimpleNamespace as Obj

from differential import DAEMON, fixture, reference

packet = runpy.run_path(str(Path(__file__).resolve().parents[1] / "receipt/tests/differential.py"))["packet"]


def sha(data):
    return hashlib.sha256(data).hexdigest()


def priority(scope, lane, flags):
    t, *_ = fixture(scope, 0)
    d, log = t.d, []
    t.send(lane+1, 1)
    t.now = 30

    def drive(owner):
        assert owner is d and t.calls[0].verdict == 4
        log.append("D")
        if flags & 2:
            raise OSError()

    def stage():
        assert t.calls[0].verdict == 4
        log.append("S")
        if flags & 16:
            raise OSError()

    def close():
        log.append("C")
        d._sms2 = None

    d._secondary_plan = Obj(drive=drive) if flags & 1 else None
    d._sms2 = Obj(store=Obj(stage=stage) if flags & 8 else None, close=close, refresh=lambda: log.append("R"),
                  secondary_only=bool(flags & 32)) if flags & 4 else None
    d._sms_pair_required = bool(flags & 64)
    d.mms.check = lambda: log.append("P")
    assert d.sms_poll()
    assert t.calls[0].verdict == 4 and not d.outbox and not d.sms_uncertain
    return f"P {int(d._secondary_plan is not None)} {int(d._sms2 is not None)} {''.join(log)} Timeout"


def copies(slot, text):
    first = packet(text)
    changed = first[:7] + bytes([first[7] | 4]) + first[8:]
    return [(slot, first), (slot, changed)]


def batches():
    for lane in (0, 1):
        other = 1 - lane
        yield "single", False, False, [(lane, packet())]
        yield "same-message", False, False, copies(lane, "A") + [(other, packet())]
        yield "mms-routing", True, False, [(lane, packet("M")), (other, packet("M"))]
        yield "mms-held", True, False, [(lane, packet("M"))]
        for ref in (0, 131071):
            for order in itertools.permutations((1, 2)):
                batch = []
                for i in order:
                    for side, base in [(lane, 64), (other, 70)]:
                        batch.append((side, packet(chr(base+i), (ref, 2, i))))
                yield "two-lines", False, False, batch
            for pieces in [(1,), (2,), (1, 3)]:
                partial = [(lane, packet(chr(64+i), (ref, 3, i))) for i in pieces]
                yield "late-parts", False, True, partial + [(other, packet("Z"))]


def ingress(scope, mode, hold, late, rows):
    t, _, moved, signals, routed = fixture(scope, mode)
    m, d, p = t.m, t.d, t.d.persim
    d.mms.collect = lambda *a: routed.append(1) or hold
    for i, (lane, raw) in enumerate(rows):
        m.INBOX.append(m.File(i+1, lane+1, 0, raw))
    assert d.sms_poll()
    before = len(d.sms)
    assert len(routed) == sum(lane == 0 for lane, _ in rows)
    if late:
        scope["time"].time = lambda: scope["NOW"] + 2000
        assert d.sms_poll()
    duplicates = len(moved)
    counts = [len(d.message_call(slot, p.MSG, "List", ()).unpack()[0]) for slot in (1, 2)]

    def error(path, interface, method, args=()):
        try:
            d.message_call(path, interface, method, args)
        except m.PerSimRefused as refusal:
            return refusal.error
        raise AssertionError("method unexpectedly succeeded")

    deliveries = []
    for path in list(d.sms):
        v = m.PROPS[path]["MM.Sms"]
        lane = p.lane_of(path)
        targets = p.modems_of(path)
        assert v["Timestamp"].unpack() == "2026-12-15T12:34:56+00:00"
        assert v["Number"].unpack() == "00"
        assert all((slot, "Added", (path, True)) in signals for slot in targets)
        text, state = v["Text"].unpack().encode().hex(), v["State"].unpack()
        send, store = error(path, "MM.Sms", "Send"), error(path, "MM.Sms", "Store")
        if 2-lane not in targets:
            assert error(2-lane, p.MSG, "Delete", [path]) == "InvalidArgs"
        d.message_call(lane+1, p.MSG, "Delete", [path])
        assert all((slot, "Deleted", (path,)) in signals for slot in targets)
        again = error(lane+1, p.MSG, "Delete", [path])
        deliveries.append(f"{lane}:{sum(targets)}:{state}:{text}:{send}:{store}:{again}")
    assert not p.messages_on(0) and not p.messages_on(1)
    return f"I {before} {duplicates} {len(moved)-duplicates} {counts[0]} {counts[1]} {';'.join(sorted(deliveries))}"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--sysroot", type=Path)
    parser.add_argument("--source", type=Path, default=DAEMON)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    scope = reference(args.source)
    scope["Variant"] = scope["V"]
    data = args.source.read_bytes()
    props = scope["names"](ast.parse(data).body, ["SMS_PROPS"])
    exec(compile(ast.Module(props, []), args.source, "exec"), scope)
    expected, commands = [], []
    for lane, flags in itertools.product((0, 1), range(128)):
        expected.append((f"priority-{lane}-{flags}", priority(scope, lane, flags)))
    for mode in range(3):
        for case, hold, late, rows in batches():
            commands.append(f"{mode} {int(hold)} {int(late)} " + " ".join(f"{lane}:{raw.hex()}" for lane, raw in rows))
            expected.append((case, ingress(scope, mode, hold, late, rows)))
    runner = ["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []
    payload = ("\n".join(commands)+"\n").encode()
    got = subprocess.run([*runner, args.binary], input=payload, stdout=subprocess.PIPE, timeout=180, check=True)
    actual = got.stdout.decode().splitlines()
    assert len(expected) == len(actual)
    result = []
    for (name, want), value in zip(expected, actual):
        assert want == value, (name, want, value)
        result.append(dict(name=name, python=want, rust=value))
    report = dict(source_sha256=sha(data), binary_sha256=sha(args.binary.read_bytes()), input_sha256=sha(payload),
                  output_sha256=sha(got.stdout), control=len(expected)-len(commands), batches=len(commands), rows=result)
    args.out.write_text(json.dumps(report, indent=2, sort_keys=True)+"\n")
    del report["rows"]
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main()
