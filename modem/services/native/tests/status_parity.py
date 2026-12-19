"""Match typed Rust SMS acknowledgments to SHA-bound D18 status handling.

No daemon constructor, hardware transport, bus, event files or message store.
Use generated status bytes only. Persist counters and checksums, never bodies.
"""
from collections import Counter
import contextlib
import hashlib
import io
from itertools import product
import json
import subprocess
from types import SimpleNamespace
from unittest.mock import patch

from reference import Source
from runner import command, executable, SYSROOT


CENTRE = bytes([3, 0x91, 0x21, 0xf3]) + bytes(8)
LOOKUP = (0x040a, 2, CENTRE)
SUBMIT = (0x0401, 3, bytes([0, 0, 0, 17]))


def forbidden(*_, **__):
    raise AssertionError("unexpected external action")


class Radio:
    """One generation per synthetic line. Record only counts and final state."""
    def __init__(self, m, slot, length):
        self.m, self.lane = m, slot - 1
        self.generation = [11, 12]
        self.lookups = self.submissions = self.verdict = 0
        self.clock, self.floor = 0.0, 100
        self.d = d = object.__new__(m.Modemd)
        d.calls, d.sms, d.outbox, d.objects = {}, {}, [], {}
        d.announced, d.cs_closing = set(), set()
        d.n, d.ref, d.call_lane = 0, 0, 1 - self.lane
        d.owns_bus_name, d.present, d.blocked = True, True, False
        d.sim2 = None
        d.sms_pending, d.sms_uncertain, d.sms_lane = None, set(), 0
        d.sms_centres = {}
        d.centre = d.centre2 = None
        d.export = lambda *_: 1
        d.emit = lambda *_: None
        d.update = lambda path, iface, **values: m.PROPS[path][iface].update(values)
        d.write_transaction = self.transaction
        d.sms_floor = lambda lane: self.floor
        d.sms_clock = lambda: self.clock
        with patch.dict("os.environ", {"A22X_PERSIM_LEGACY_SMS": ""}):
            d.persim = m.PerSim(d)
        d.persim.exported = lambda: True
        d.persim.card_now = lambda n: (self.generation[n], SimpleNamespace(sample=SimpleNamespace(cs=6)))
        modem = (m.MODEM, m.MODEM2)[self.lane]
        self.path, = d.message_call(modem, d.persim.MSG, "Create",
                                    ({"number": "00000001", "text": "a" * length},)).unpack()
        assert self.lookups == self.submissions == 0
        assert d.message_call(self.path, m.I + ".Sms", "Send", (), invocation=self) is None
        assert self.lookups == 1 and not self.submissions

    def transaction(self, raw):
        family, payload = raw.split(" ", 1)
        assert family == ("raw", "raw1")[self.lane]
        if payload == "040a02":
            self.lookups += 1
        else:
            assert payload.startswith("040101")
            self.submissions += 1

    def return_value(self, value):
        assert self.verdict == 0 and value is None
        self.verdict = 1

    def return_dbus_error(self, name, _text):
        assert self.verdict == 0 and name.startswith(self.m.I + ".Error.Core.")
        self.verdict = {"Failed": 2, "Aborted": 3, "Timeout": 4}[name.rsplit(".", 1)[-1]]

    def step(self, op, *args):
        d = self.d
        if op == "event":
            slot, sequence, cmd, kind, body = args
            if slot - 1 == self.lane:
                self.floor = max(self.floor, sequence or 0)
            return d.sms_reply(slot - 1, sequence, cmd, kind, body)
        if op == "timeout":
            self.clock = 30.0
            d.sms_expire()
        elif op == "replace":
            self.generation[self.lane] += 1
            d.sms_expire()
        elif op == "abort":
            d.sms_abort_queue("Aborted")
        else:
            assert op == "start"
        return True

    def report(self, handled):
        m, d = self.m, self.d
        p = m.PROPS[self.path][m.I + ".Sms"]
        return (int(handled), d.sms_pending[2] if d.sms_pending else 0,
                self.lookups, self.submissions, p["State"].unpack(),
                p["MessageReference"].unpack(), int(self.lane in d.sms_uncertain),
                self.verdict)


def event(slot, seq, detail):
    return "event", slot, seq, *detail


def accepted(part):
    return (0x0401, 3, bytes([1, 0, 0, 20 + part])) if part else LOOKUP


def trials():
    for slot, total in product((1, 2), (1, 2, 3)):
        length = (1, 161, 307)[total - 1]
        prefix = [("start", slot, length)]
        for part in range(total + 1):
            # Monotonic lane reader. Replay data older than the current
            # request boundary without allowing the lane to roll back.
            floor = 100 + part
            seq = floor + 1
            happy = accepted(part)
            request = 1 if part else 10
            suffix = [event(slot, seq + 1 + i, accepted(i + part))
                      for i in range(total - part + 1)]
            for op in ("abort", "replace", "timeout"):
                yield op, prefix + [(op,)] + suffix
            for category, row in (
                ("missing", event(slot, None, happy)),
                ("stale", event(slot, floor - 1, happy)),
                ("duplicate", event(slot, floor, happy)),
                ("other_line", event(3 - slot, seq, happy)),
                ("wrong_phase", event(slot, seq, LOOKUP if part else SUBMIT)),
                ("unrelated", event(slot, seq, (0x0202, 3, bytes(4)))),
            ):
                yield category, prefix + [row] + suffix
            for kind in (0, 1, 2, 3, 4, 255):
                yield "kind", prefix + [event(slot, seq, (happy[0], kind, happy[2]))] + suffix
            for status, req in product((0, 1, 0x0123, 0x8000, 0xffff), (1, 10, 4)):
                body = bytes([4, req, 0, status & 255, status >> 8])
                yield "generic", prefix + [event(slot, seq, (0x8001, 3, body))] + suffix
            body = bytes([4, request, 0, 1, 0])
            for n in range(5):
                yield "short_generic", prefix + [event(slot, seq, (0x8001, 3, body[:n]))] + suffix
            for n in range(1 + len(happy[2])):
                detail = (happy[0], happy[1], happy[2][:n])
                yield "length", prefix + [event(slot, seq, detail)] + suffix
            if part:
                for status, reference in product((0, 1, 0x0100, 0x8000, 0xffff), (0, 1, 128, 255)):
                    body = bytes([0, status & 255, status >> 8, reference])
                    yield "submit", prefix + [event(slot, seq, (0x0401, 3, body))] + suffix
            else:
                for n in (*range(14), 255):
                    body = bytes([n]) + CENTRE[1:]
                    yield "centre_length", prefix + [event(slot, seq, (0x040a, 2, body))] + suffix
            prefix.append(event(slot, seq, happy))
        yield "all_parts", prefix + [event(slot, seq + 1, SUBMIT)]


def token(item):
    if item is None:
        return "-"
    if isinstance(item, bytes):
        return item.hex() or "-"
    return str(item)


def compare(source):
    m, _ = source.modules()
    m.open = m._read_text = m._new_events = m.slot2_sample_now = forbidden
    m.CALLS = m.CALLS1 = None
    rows, expected = [], []
    verdicts, counts = Counter(), Counter()
    for category, trial in trials():
        counts[category] += 1
        radio = Radio(m, *trial[0][1:])
        for index, row in enumerate(trial):
            rows.append(" ".join(map(token, row)) + "\n")
            expected.append((category, index, radio.report(radio.step(*row))))
        assert radio.verdict and radio.d.sms_pending is None
        assert not radio.d.outbox and radio.lookups == 1
        verdicts[radio.verdict] += 1
        if category in ("abort", "timeout", "replace"):
            assert radio.verdict == (4 if category == "timeout" else 3)
            assert bool(radio.submissions) == (radio.lane in radio.d.sms_uncertain)
    program = executable("examples/status_oracle")
    run = subprocess.run(command(program), input="".join(rows).encode("ascii"),
                         capture_output=True, timeout=60, check=True)
    actual = run.stdout.splitlines()
    assert len(actual) == len(expected)
    for (category, index, want), got in zip(expected, actual):
        values = tuple(map(int, got.split()))
        assert want == values, (category, index, want, values)
    return dict(**source.evidence(), result="OFFLINE_PASS", physical="NOT_RUN",
                architecture="arm64-qemu" if SYSROOT else "native",
                binary=hashlib.sha256(program.read_bytes()).hexdigest(),
                trials=sum(counts.values()), transitions=len(rows), categories=counts,
                verdicts=dict(zip(("confirmed", "failed", "aborted", "timeout"),
                                  (verdicts[i] for i in range(1, 5)))))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("use Python without -O")
    with contextlib.redirect_stdout(io.StringIO()):
        result = compare(Source("release-ack", git_snapshot=True))
    print(json.dumps(result, sort_keys=True))
