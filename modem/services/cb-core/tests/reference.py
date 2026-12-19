"""Generate deterministic, synthetic D11 comparisons on the build host only.

Extract only the relevant unmodified definitions. Never import or start the
daemon. The reader, clocks, output and notification sink are all in memory.
"""
import ast
import io
import json
import random
import re
from binascii import unhexlify
from pathlib import Path
from string import digits
from types import SimpleNamespace
from typing import NamedTuple

BASE = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
SOURCE = BASE / "a22x-d17-auto-v1/a22x-modemd.py"
SMS = BASE / "a22x-modem/a22x_sms.py"
RNG = random.Random(1155)
INVOCATION = "0123456789abcdef" * 2
HOME = "00101"
STATUS = "SIM1 READY events=3 latest=READY query=INIT\n"
STATE = "stop=0 blocked=0 finished=0 error=0 registered=4 domain=2 state=2 t_first=7\n"
REPORTS = '{"PLMN": "00102"}\n'
SCOPE = dict(home=HOME, serving="00102", roaming=False)
RULE = dict(**SCOPE, ranges=[[0, 1], [259, 65535]])
PROFILE = dict(version=1, slot=1, invocation=INVOCATION, first_ms=7, sim_events=3,
               issued_ns=9, expires_ns=20_000_000_000, **SCOPE, rules=[RULE])
START = 10
END = START + 5_000_000_000


def hexed(value):
    return (value.encode() if isinstance(value, str) else value).hex()


def emit(*fields):
    print(*fields, sep="\t")


def extract(path, names, env, owner=None):
    nodes = ast.parse(path.read_text(encoding="utf-8")).body
    if owner:
        nodes = next(n.body for n in nodes if isinstance(n, ast.ClassDef) and n.name == owner)
    keep = []
    for node in nodes:
        if isinstance(node, ast.Assign):
            name = node.targets[0].id if isinstance(node.targets[0], ast.Name) else None
        else:
            name = getattr(node, "name", None)
        if name in names:
            keep.append(node)
    assert len(keep) == len(names)
    exec(compile(ast.Module(keep, type_ignores=[]), str(path), "exec"), env)


def no_log(*args):
    raise OSError("no log sink")


clock = SimpleNamespace(ns=0, ms=0, CLOCK_BOOTTIME=0)
clock.clock_gettime_ns = lambda _: clock.ns
clock.clock_gettime = lambda _: clock.ns / 1e9
clock.monotonic_ns = lambda: clock.ms * 1_000_000
sms = dict(digits=digits)
extract(SMS, {"GSM", "EXT", "septets", "gsm", "pack7", "to7"}, sms)
sms = SimpleNamespace(**sms)
memory = {}
logs = []
ns = dict(NamedTuple=NamedTuple, unhexlify=unhexlify, re=re, json=json, a22x_sms=sms, time=clock, open=no_log,
          print=lambda *args, **kw: logs.append(args[0]), CB_LOG=None, CB_HEADS=0, CB_ROWS=1,
          _read_text=memory.__getitem__, CB_PROFILE_MODE="local-v1",
          os=SimpleNamespace(environ={"INVOCATION_ID": INVOCATION}),
          _cb_document=lambda: json.dumps(PROFILE).encode())
extract(SOURCE, {"_new_events", "CBContext", "CBOffer", "_cb_pairs", "_cb_net", "_cb_number", "cb_context",
                 "_cb_key", "_cb_ranges", "cb_select", "cb_text", "cb_page_parse"}, ns)
methods = {"_cb_offer", "cb_setup", "cb_head", "cb_read", "cb_poll", "cb_page"}
extract(SOURCE, methods, ns, "Modemd")
CONTEXT = ns["cb_context"](HOME, STATUS, STATE, REPORTS)


class Sink:
    def __init__(self):
        self.cb_seq = self.cb_pending = None
        self.cb_pages, self.cb_seen = {}, {}
        self.cb_dedicated = self.fault = False
        self.alerts, self.payloads = [], []
        self.context, self.finished = CONTEXT, None

    def _cb_context(self):
        if self.finished is not None:
            clock.ns = self.finished
        return self.context

    def _radio_fault(self):
        self.fault = True

    def _radio_deadline(self):
        pass

    def command(self, value):
        # Record only the synthetic payload. There is no transport.
        self.payloads.append(value.split()[1][6:])

    def notify_user(self, title, body):
        self.alerts.append(hexed(title) + ":" + hexed(body))


for method in methods:
    setattr(Sink, method, ns[method])


def codecs():
    for dcs in range(256):
        for size in (0, 1, 7, 81, 82):
            raw = RNG.randbytes(size)
            emit("T", dcs, raw.hex(), hexed(ns["cb_text"](dcs, raw)))
    for i in range(128):
        raw = sms.pack7([27, i, 27])
        emit("T", 0, raw.hex(), hexed(ns["cb_text"](0, raw)))
    for pp in range(256):
        raw = bytes([1, 88, 8, 7, 6, 5, RNG.randrange(256), pp]) + RNG.randbytes(82)
        for data in (raw, raw[:RNG.randrange(90)], raw + b"tail"):
            page = ns["cb_page_parse"](data)
            expected = ",".join(map(str, page[:4])) + ":" + hexed(page[4]) if page else "-"
            emit("P", data.hex(), expected)


def context(home=HOME, status=STATUS, state=STATE, reports=REPORTS):
    selected = ns["cb_context"](home, status, state, reports)
    result = ",".join(str(int(v)) if isinstance(v, bool) else str(v) for v in selected) if selected else "-"
    emit("C", *map(hexed, [home, status, state, reports]), result)


def contexts():
    for home in ("", "00001", "999999", "+0101", "00101\n", "１２３４５", "1234567"):
        context(home=home)
    for n in ("", "0", "03", "9", "4294967294", "4294967295", "+3", "10000000000"):
        for latest in ("READY", "INIT_COMPLETE", "PB_INIT_COMPLETE", "PIN"):
            context(status=STATUS.replace("=3", "=" + n).replace("=READY", "=" + latest))
        context(state=STATE.replace("t_first=7", "t_first=" + n))
    for reg in range(17):
        for domain in (1, 2, 3, 4):
            for state in (2, 3, 6):
                context(state=STATE.replace("registered=4", f"registered={reg}")
                        .replace("domain=2", f"domain={domain}").replace("state=2", f"state={state}"))
    for report in ("", REPORTS, REPORTS.strip(), REPORTS.replace("00102", "0010200"),
                   '"PLMN"', '"PLMN": "001020"', '"PLMN": "00102"', '"PLMN": 12345'):
        for prefix in ("", REPORTS):
            context(reports=prefix + report + "\n")
    for item in (STATUS, STATE, REPORTS):
        for at in range(len(item)):
            mutated = item[:at] + item[at+1:]
            context(status=mutated if item == STATUS else STATUS, state=mutated if item == STATE else STATE,
                    reports=mutated if item == REPORTS else REPORTS)


def select(doc, now=10):
    raw = doc if isinstance(doc, bytes) else json.dumps(doc).encode()
    offer = ns["cb_select"](raw, CONTEXT, INVOCATION, now)
    expected = "-" if not offer else ",".join(map(str, [offer.issued_ns, offer.expires_ns] +
                                                    [v for interval in offer.ranges for v in interval]))
    emit("S", raw.hex(), now, expected)


def policies():
    fields = list(PROFILE.items())
    for _ in range(32):
        RNG.shuffle(fields)
        select(dict(fields))
    for name in PROFILE:
        select({k: v for k, v in PROFILE.items() if k != name})
        for value in (0, -1, 1.0, False, None, "1", [], {}, 2**64, 2**32-1):
            select(dict(PROFILE, **{name: value}))
    for now in (0, 1, 8, 9, 10, 19_999_999_999, 20_000_000_000, 2**64-1):
        select(PROFILE, now)
    for n in range(10):
        for step in (0, 1, 2, 3):
            select(dict(PROFILE, rules=[dict(RULE, ranges=[[i*step, i*step+1] for i in range(n)])]))
    other = dict(RULE, serving="00103")
    for rules in ([other], [RULE, other], [other, RULE], [RULE, RULE], [RULE, other, other],
                  [RULE, dict(other, ranges=[[2, 0]])], [RULE, dict(other, extra=5)]):
        select(dict(PROFILE, rules=rules))
    base = json.dumps(PROFILE).encode()
    for i in range(len(base)):
        select(base[:i] + base[i+1:])
        select(base[:i] + bytes([RNG.randrange(256)]) + base[i+1:])
    for name in list(PROFILE) + ["ranges"]:
        field = json.dumps(name).encode()
        escaped = b'"\\u%04x' % ord(name[0]) + field[2:]
        select(base.replace(field, escaped))
        select(base.replace(field, escaped + b': 1, ' + field))
    select(base.ljust(16384))
    select(base.ljust(16385))


def frame(serial, channel, pp, body="A", kind=1, dcs=0x48):
    return bytes([kind, 88]) + serial.to_bytes(2, "big") + channel.to_bytes(2, "big") + bytes([dcs, pp]) + \
        body.encode("utf-16-be").ljust(82, b"\0")


def assemble():
    sink = Sink()

    def push(data, stamp=0):
        clock.ns = stamp * 1_000_000_000
        sink.alerts.clear()
        sink.cb_page(data)
        emit("A", clock.ns, data.hex(), ",".join(sink.alerts))

    for channel in (4380, 4393, 4398, 4399, 4381, 0, 65535):
        for i in (0, 1, 86_399, 86_400):
            push(frame(1, channel, 0, "A\0Б😀"), i)
    for n in range(2, 16):
        order = list(range(1, n+1))
        RNG.shuffle(order)
        for i in order:
            raw = frame(n, 2, i*16+n, str(i))
            push(raw)
            push(raw + b"extra")
    for serial in range(280):
        push(frame(serial, 89, 0x11))
    for serial in range(40):
        push(frame(serial, 91, 0x12))
    for serial in reversed(range(40)):
        push(frame(serial, 91, 0x22))
    for i in range(800):
        data = frame(RNG.randrange(30), 97, RNG.choice([0x12, 0x22, 0x13, 0x33]),
                     str(i % 5), RNG.choice([1, 1, 2]))
        push(data if i % 53 else b"", 0 if i < 400 else 300)


def snapshots():
    good = "1 102 ipc0 8001/2 041a030080\n"
    page = "2 108 ipc0 040d/3 " + frame(1, 4380, 0).hex() + "\n"
    cases = []
    for code in ("0080", "0180", "0100", "00", "FFFF", "ff3f"):
        for stamp in (0, 99, 100, 101, 102, 210, 5100, 5101, 2**32):
            cases.append((2, f"1 {stamp} ipc0 8001/2 041a03{code}\n" + page))
    for prefix in ("", good, good.rstrip(), good.replace("ipc0", "ipc1"), good.replace("041a", "041b"),
                   "1 1 ipc0 041a/3 00\n", "1 1 ipc0 040d/3\n", "1 1 ipc0 040d/3 00\n"):
        cases.extend([(2, prefix + page), (1, prefix + page), (1, prefix), (0, prefix)])
    cases.append((3, good + good.replace("1 102", "2 102") + page.replace("2 108", "3 108")))
    cases.append((33, "".join(f"{n} 1 ipc0 041a/3 00\n" for n in range(2, 33))
                  + page.replace("2 108", "33 108")))
    for high, rows in cases:
        for now, final, active in ((12, 12, True), (12, 12, False), (END, END, True),
                                   (END, END+1, True), (END+1, END+1, True)):
            sink = Sink()
            memory[0] = "v1 0 0\n"
            clock.ns, clock.ms = START, 100
            logs.clear()
            sink.cb_setup()
            assert len(sink.payloads) == 1
            head = f"v1 {high} 9\n"
            memory[0], memory[1] = head, rows
            clock.ns, clock.ms = now, 210
            sink.finished = final
            sink.context = CONTEXT if active else None
            assert sink.cb_read()
            result = "P" if sink.cb_pending is not None else "U"
            if sink._cb_outstanding is None:
                result = next(re.search(r"\(([0-9a-f]{4})\)", s)[1] for s in logs if "by the modem" in s)
            emit("D", now, final, int(active), hexed(head), hexed(rows), sink.payloads[0],
                 sink.cb_seq, int(sink.fault), result, ",".join(sink.alerts))


def legacy():
    token = object()
    row = "1 1 ipc0 040d/3 " + frame(123, 4398, 0).hex() + "\n"
    other = "2 4 ipc0 040d/3 " + frame(124, 4399, 0).hex().upper() + "\n"

    def snapshot(path, *args, **kwargs):
        if path is token:
            return io.BytesIO(text.encode("ascii"))
        return no_log()

    ns["open"] = snapshot
    for first in ("", row, row * 2, row + "bad\n", "1 0 ipc1 040d/3\n", "0 1 ipc0 041a/3 00\n"):
        for second in ("", row, other, other[:-1], other + other, other + other.replace(" ", "   "),
                       "3 4 ipc0 040d/3\n", "4 0 ipc0 0c08/3 000001\n", "4 0 ipc0 0c08/3 000001ff\n",
                       "bad\n", "5 1 ipc0 041a/3 0\n", "6 1 ipc0 040d/3 zz\n",
                       "4294967295 4294967295 ipc0 041a/3 00\n", "4294967296 0 ipc0 041a/3 00\n"):
            text = first + second
            sink = Sink()
            sink.cb_poll([])
            sink.cb_poll([r for _, r, _ in ns["_new_events"](token, 0)])
            try:
                rows = ns["_new_events"](token, 0, boundary=True)
                head = rows[-1][0] if rows else 0
            except OSError:
                head = "-"
            emit("L", hexed(text), sink.cb_seq, head, ",".join(sink.alerts))
    ns["open"] = no_log


if __name__ == "__main__":
    codecs()
    contexts()
    policies()
    assemble()
    snapshots()
    legacy()
