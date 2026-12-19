"""Immutable synthetic witnesses. Run intact D17 functions, never a modem or bus."""
import argparse
import ast
from collections import Counter
import hashlib
import itertools
import json
from pathlib import Path
import subprocess
from types import SimpleNamespace as Obj
from typing import NamedTuple

ROOT = Path(__file__).resolve().parents[3] / "modem-userspace/root-usr/lib/a22x/lib"
DAEMON = ROOT / "a22x-d17-auto-v1/a22x-modemd.py"
CODEC = ROOT / "a22x-modem/a22x_sms.py"
PINS = {"040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9",
        "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9"}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def reference(source):
    codec = CODEC.read_bytes()
    assert sha(codec) == "8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1"
    assert sha(source) in PINS
    namespace = {}
    exec(compile(codec, CODEC, "exec"), namespace)
    names = {"_SmsLease", "_SmsCapture", "_Sms2Complete", "_SmsOrigin", "_SmsArrival", "_SmsPart",
             "_SmsReceipt", "_SmsTransfer", "_SmsUnit", "_sms_uint", "_sms_check", "_sms_group",
             "_sms_ordered", "_sms_confirm", "_sms_materialize", "_Sms2Inbox", "Modemd", "SMS_PROPS"}
    selected = []
    for node in ast.parse(source).body:
        name = getattr(node, "name", None)
        if isinstance(node, ast.Assign):
            name = getattr(node.targets[0], "id", None)
        if name in names:
            if name == "Modemd":
                node.body = [m for m in node.body if getattr(m, "name", "") == "sms_received"]
            selected.append(node)
    assert len(selected) == len(names)
    scope = dict(a22x_sms=Obj(**namespace), I="MM", V=lambda _, value: value, NamedTuple=NamedTuple)
    exec(compile(ast.Module(selected, []), DAEMON.name, "exec"), scope)
    return Obj(**scope)


def packet(text="A", group=None, pid=0, dcs=8):
    header = b""
    if group:
        ref, total, index = group
        if ref < 256:
            header = bytes([5, 0, 3, ref, total, index])
        else:
            header = bytes([6, 8, 4, (ref >> 8) & 255, ref & 255, total, index])
    data = header + text.encode("utf-16-be" if dcs == 8 else "ascii")
    body = bytes([0, 64 if header else 0, 2, 129, 0, pid, dcs]) + bytes.fromhex("62215121436500")
    body += bytes([len(data)]) + data
    return bytes([2, 1, 0, 0, 0, len(body)]) + body


def suite():
    def begin(secondary=0, mask=3, floor=0):
        return f"begin {secondary} {mask} {floor}"

    def row(name, slot, token, ticket=1, count=1, *, series="s", copy="e",
            group=None, text="A", dcs=8, ports=0, fault="-", frame=None, pid=0):
        raw = frame if frame is not None else packet(text, group, pid, dcs)
        return " ".join(map(str, ["record", name, slot, token, series, copy, *(group or ("-", 1, 1)),
                                  pid, dcs, ports, ticket, count, raw.hex(), fault]))

    def cut(ids="-", count=(0, 0), sealed=("-", "-"), revision=2, mask=3, fault="-"):
        return " ".join(map(str, ["cut", revision, mask, ids, *count, *sealed, fault]))

    def lane(slot, x, empty):
        return (empty, x) if slot else (x, empty)

    def test(name, rows, verdict="accepted", secondary=False, mask=3, floor=0):
        return name, [begin(int(secondary), mask, floor), cut(revision=1, mask=mask), *rows], verdict

    for mask in (0, 4):
        yield test("mask", [cut(mask=mask)], "rejected")
    yield test("inactive-arrival", [row("a", 0, "a"), cut("a", (1, 0), ("a", "-"), mask=2)], "rejected")
    yield test("mask-restored", [cut(mask=1), cut(revision=3, mask=3)], "rejected")
    yield test("nonzero-floor", [row("a", 0, "a", count=10), cut("a", (10, 0), ("a", "-"))], floor=9)
    yield test("excess-count", [row("a", 1, "a"), cut("a", (0, 2), ("-", "a"))], "rejected")
    for fault in ("owner", "new-owners", "race-owners", "race-receipt", "race-parts", "race-capture"):
        yield test(fault, [row("a", 0, "a"), cut("a", (1, 0), ("a", "-"), fault=fault)], "rejected")
    for slot in (0, 1):
        counts, seal = lane(slot, 1, 0), lane(slot, "a", "-")
        first = [row("a", slot, "a"), cut("a", counts, seal)]
        yield test("one", first)
        yield test("unicode", [row("a", slot, "a", text="Ї"), cut("a", counts, seal)])
        yield test("repeat-proof", first + [cut("a", counts, seal, fault="same")])
        yield test("no-growth", first + [cut("a", counts, seal, revision=3)], "rejected")
        yield test("withdraw", first + [cut(revision=3, mask=1 << (1-slot))])
        yield test("wrong-revision", [first[0], cut("a", counts, seal, revision=4)], "rejected")
        yield test("cross-delivery", [first[0], cut("a", counts, seal[::-1])], "rejected")
        yield test("missing-marker", [first[0], cut("a", (0, 0), seal)], "rejected")
        yield test("reused-token", [first[0], cut("a,a", lane(slot, 2, 0), seal)], "rejected")
        yield test("unknown-position", [first[0], cut("a", counts, lane(slot, "b", "-"))], "rejected")
        for fault in ("arrival-epoch", "part-epoch", "token", "part-lease", "lease"):
            yield test(fault, [row("a", slot, "a", fault=fault), cut("a", counts, seal)], "rejected")
        for fault in ("marker", "sender", "transfer", "authority"):
            yield test(fault, [first[0], cut("a", counts, seal, fault=fault)],
                       "rejected" if fault == "marker" else "unmatched")
        for fault in ("origin-epoch", "unit-token"):
            yield test(fault, [row("a", slot, "a", fault=fault), cut("a", counts, seal)], "unmatched")
        for item in (dict(ports=1), dict(dcs=4)):
            yield test("format", [row("a", slot, "a", **item), cut("a", counts, seal)], "rejected")
        for g in ((256, 2, 1), (131072, 1, 1), (1, 1, 0), (1, 1, 2), (1, 0, 1)):
            yield test("invalid-group", [row("a", slot, "a", group=g, frame=packet()), cut("a", counts, seal)], "rejected")
        for frame in (b"\x00", packet()[:-1], packet("\0"), packet(group=(1, 2, 1)),
                      packet(pid=2), packet(dcs=0), b"\x02\x01\0\0\x01"+packet()[5:]):
            yield test("packet", [row("a", slot, "a", frame=frame), cut("a", counts, seal)], "unmatched")
        for ticket in (0, 2**64-1):
            yield test("invalid-ticket", [row("a", slot, "a", ticket=ticket), cut("a", counts, seal)], "unmatched")
        yield test("gsm", [row("a", slot, "a", dcs=0), cut("a", counts, seal)])
        yield test("equal-copy", first + [row("b", slot, "b", 2, 2),
                   cut("a,b", lane(slot, 2, 0), seal, revision=3)])
        yield test("conflicting-copy", first + [row("b", slot, "b", 2, 2, text="B"),
                   cut("a,b", lane(slot, 2, 0), seal, revision=3)], "unmatched")
        tail = [row("b", slot, "b", 2, 2, series="t", copy="f", text="B")]
        for fault in ("-", "new-units"):
            yield test("extend-prefix", first + tail + [
                cut("a,b", lane(slot, 2, 0), lane(slot, "a;b", "-"), revision=3, fault=fault)],
                "accepted" if fault == "-" else "unmatched")
        yield test("replace-prefix", first + [row("c", slot, "a")] + tail + [
            cut("c,b", lane(slot, 2, 0), lane(slot, "a;b", "-"), revision=3)], "rejected")
        for ref, order in itertools.product((0, 255, 65536, 131071), itertools.permutations((1, 2, 3))):
            records = [row(str(k), slot, str(k), j, j, group=(ref, 3, k),
                           copy=f"copy{k}", text=chr(64+k)) for j, k in enumerate(order, 1)]
            ids = ",".join(map(str, order))
            yield test("permutation", records + [cut(ids, lane(slot, 3, 0), lane(slot, "1,2,3", "-"))])
            yield test("incomplete", records + [cut(ids.split(",")[0], counts)])
        for series, copy, index in [("t", "e2", 2), ("s", "e", 2), ("s", "e2", 1)]:
            yield test("conflict", [row("a", slot, "a", group=(1, 2, 1)),
                       row("b", slot, "b", 2, 2, group=(1, 2, index), series=series, copy=copy),
                       cut("a,b", lane(slot, 2, 0), lane(slot, "a,b", "-"))], "rejected")
        for n in (255,):
            ids = [str(x) for x in range(n, 0, -1)]
            records = [row(key, slot, key, i, i, group=(1, n, int(key)), copy="e"+key)
                       for i, key in enumerate(ids, 1)]
            yield test("max-parts", records + [cut(",".join(ids), lane(slot, n, 0),
                       lane(slot, ",".join(reversed(ids)), "-"))])
        for n in (16, 17):
            ids = [str(x) for x in range(1, n+1)]
            records = [row(key, slot, key, key, key, series="s"+key, copy="e"+key) for key in ids]
            yield test("delivery-bound", records + [cut(",".join(ids), lane(slot, n, 0),
                       lane(slot, ";".join(ids), "-"))], "accepted" if n == 16 else "rejected")
    both = [row("a", 0, "a"), row("b", 1, "b", 2, 1, series="t", text="B"), cut("a,b", (1, 1), ("a", "b"))]
    yield test("both", both)
    for slot in (0, 1):
        key = "ab"[slot]
        yield test("retained", both + [cut(key, lane(slot, 1, 0), lane(slot, key, "-"), 3, 1<<slot)])
    yield test("cross-series", [row("a", 0, "a"), row("b", 1, "b", 2, 1), both[2]], "rejected")
    yield test("ordinal", both[:2] + [cut("a,b", (1, 1), ("a", "b"), fault="row-ordinal")], "rejected")
    for fault in ("-", "excluded"):
        yield test("ticket-gap", [row("a", 0, "a"), row("b", 0, "b", 3, 2, copy="f", series="t"),
                   cut("a,b", (2, 0), ("a;b", "-"), mask=1, fault=fault)],
                   "unmatched" if fault == "-" else "accepted", mask=1)
    for fault in ("-", "floor"):
        yield test("secondary", [row("a", 1, "a"), cut("a", (0, 1), ("-", "a"), mask=2, fault=fault)],
                   "accepted" if fault == "-" else "rejected", secondary=True, mask=2)
    yield test("secondary-multipart", [row("a", 1, "a", group=(1, 1, 1)),
               cut("a", (0, 1), ("-", "a"), mask=2)], "unmatched", secondary=True, mask=2)


class Trial:
    def __init__(self, m, secondary, mask, floor):
        self.m = m
        self.tokens = {}
        self.records = {}
        self.leases = (None if secondary == "1" else m._SmsLease(193, 7, 1, 2, 3),
                       m._SmsLease(195, 7, 1, 2, 3))
        self.box = box = m._Sms2Inbox()
        box.source = box.authority = self
        box.secondary_only, box.mask, box.floor = secondary == "1", int(mask), int(floor)
        box.lease, box._receipt, box.transfer = self.leases[1], None, None
        box.d = Obj(_sms2=box)
        box.d.sms_received = m.Modemd.sms_received.__get__(box.d)

    def token(self, key):
        return self.tokens.setdefault(key, object())

    def race(self, kind, value):
        if self.fault == kind:
            self.reads += 1
            if self.reads == 2:
                # A lookalike value cannot stand in for the sealed object.
                return value._replace() if hasattr(value, "_replace") else tuple(list(value))
        return value

    def receipt(self, slot):
        assert slot == 2
        return self.race("race-receipt", self.proof)

    def completed(self, slot):
        assert slot == 2
        return self.proof.capture._replace() if self.fault == "race-capture" else self.proof.capture

    def parts(self):
        return self.race("race-parts", self.proof.decoded)

    def owners(self):
        return self.race("race-owners", self.proof.leases)

    def baseline(self):
        return int(self.fault == "floor")

    def excluded(self, previous, current, mask):
        return self.fault == "excluded" and (previous, current, mask) == (1, 3, 1)

    def sender(self, value):
        return self.token("sender") if self.fault != "sender" and value == "00" else None

    def matches(self, transfer):
        return self.fault != "authority"

    def record(self, name, slot, token, series, copy, ref, total, idx, pid, dcs, ports, ticket, count, raw, fault):
        m, o = self.m, self.leases[int(slot)]
        origin = m._SmsOrigin(*o[1:], int(count), 2 if fault == "origin-epoch" else 1, o.channel)
        arrival = m._SmsArrival(self.token(token), o._replace() if fault == "lease" else o,
                                2 if fault == "arrival-epoch" else 1, self.token(series), self.token(copy))
        part = m._SmsPart(self.token("other" if fault == "token" else token),
                          o._replace() if fault in ("part-lease", "lease") else o,
                          2 if fault == "part-epoch" else 1, self.token("sender"),
                          None if ref == "-" else (int(ref), int(total), int(idx)),
                          (int(pid), int(dcs), () if ports == "0" else (1,)))
        unit = m._SmsUnit(self.token("other" if fault == "unit-token" else token), origin, int(ticket), bytes.fromhex(raw))
        self.records[name] = (arrival, part, unit)

    def cut(self, revision, mask, ids, a, b, first, second, fault):
        m, box = self.m, self.box
        self.fault, self.reads = fault, 0
        records = [self.records[x] for x in ids.split(",") if x != "-"]
        done = tuple(tuple(tuple(self.token(v) for v in group.split(",")) for group in lane.split(";")
                           if group != "-") for lane in (first, second))
        markers = tuple(m._SmsOrigin(*o[1:], int(n), 2 if fault == "marker" else 1, o.channel) if n != "0" else None
                        for o, n in zip(self.leases, (a, b)))
        rows = tuple(m._Sms2Complete(box.lease, 0 if fault == "row-ordinal" else n+1) for n in range(len(done[1])))
        batch = m._SmsCapture(self, box.lease, 3, int(revision), rows)
        self.proof = m._SmsReceipt(batch, tuple(list(self.leases)) if fault == "new-owners" else self.leases,
               0 if fault == "owner" else 1, markers, tuple(r[0] for r in records),
               tuple(r[1] for r in records), done, int(mask))
        if fault == "same":
            self.proof = box._receipt
            batch = self.proof.capture
        try:
            checked = m._sms_confirm(box, batch)
        except ValueError:
            return "rejected"
        assert checked is self.proof
        box._receipt = checked
        units = tuple(r[2]._replace() if fault == "new-units" else r[2] for r in records)
        transfer = m._SmsTransfer(checked._replace() if fault == "transfer" else checked, units)
        try:
            pending = m._sms_materialize(box, transfer)
        except ValueError:
            return "unmatched"
        box.transfer = transfer
        result = ["accepted"]
        for lane, props in pending:
            assert props["Number"] == "00" and props["Timestamp"] == "2026-12-15T12:34:56+00:00"
            assert (props["PduType"], props["State"], props["Storage"]) == (1, 3, 2)
            fields = ("State", "PduType", "Number", "Text", "Data", "SMSC", "Validity", "Class",
                      "TeleserviceId", "ServiceCategory", "DeliveryReportRequest", "MessageReference",
                      "Timestamp", "DischargeTimestamp", "DeliveryState", "Storage")
            assert set(fields) == set(props)
            values = dict(props, Data=props["Data"].hex(), Validity="{0},{1}".format(*props["Validity"]),
                          DeliveryReportRequest=int(props["DeliveryReportRequest"]))
            result.append(f"{lane}:" + ",".join(str(values[k]) for k in fields))
        return " ".join(result)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--sysroot", type=Path)
    parser.add_argument("--source", type=Path, default=DAEMON)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    source = args.source.read_bytes()
    ns = reference(source)
    program, expected = [], []
    counts = Counter()
    for case, rows, verdict in suite():
        program.extend(rows)
        trial = Trial(ns, *rows[0].split()[1:])
        for line in rows[1:]:
            command, *params = line.split()
            if command == "record":
                trial.record(*params)
            else:
                result = trial.cut(*params)
                if line != rows[-1] or len(rows) == 2:
                    assert result.split()[0] == "accepted", (case, "bad prerequisite")
                expected.append((case, result))
        assert result.split()[0] == verdict, (case, result, verdict)
        counts[case] += 1
    runner = ["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []
    raw = ("\n".join(program)+"\n").encode()
    got = subprocess.run([*runner, args.binary], input=raw, stdout=subprocess.PIPE, check=True, timeout=60)
    values = got.stdout.decode().splitlines()
    assert len(values) == len(expected)
    results = []
    for (name, want), actual in zip(expected, values):
        assert actual == want, (name, want, actual)
        results.append(dict(name=name, python=want, rust=actual))
    report = dict(source_sha256=sha(source), binary_sha256=sha(args.binary.read_bytes()), input_sha256=sha(raw),
                  output_sha256=sha(got.stdout), trials=sum(counts.values()), decisions=len(results),
                  counts=counts, verdicts=Counter(row.split()[0] for row in values), rows=results)
    args.out.write_text(json.dumps(report, indent=2, sort_keys=True)+"\n")
    del report["rows"], report["counts"]
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main()
