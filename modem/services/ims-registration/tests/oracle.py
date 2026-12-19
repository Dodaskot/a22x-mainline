"""Evaluate the original, allowlisted methods against in-memory fixtures only."""
import ast
from collections import deque
from pathlib import Path
import re
import struct
from types import SimpleNamespace

BASE = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
SECOND = 10**9
METHODS = {
    "ArrivalClock": {"sample", "observe"},
    "ArrivedText": {"attach"},
    "DeliveryTimes": {"__init__", "emit", "udp", "tcp"},
    "RefreshExchange": {"leg", "transmit", "wait_time", "tick"},
    "Ims": {"retire", "_paths", "read_timeout", "queued_cancel", "_defer_request"},
}


class Time:
    CLOCK_BOOTTIME = 1

    def __init__(self):
        self.now = 0

    def clock_gettime_ns(self, _):
        return self.now

    def clock_gettime(self, _):
        return self.now / SECOND

    def monotonic(self):
        return self.now / SECOND


class PathStub:
    def __init__(self):
        self.sent = 0
        self.closed = False
        self.esp = self

    def close(self):
        self.closed = True

    def send(self, _):
        self.sent += 1


def original(name):
    source = (BASE / name / "ims.py").read_text(encoding="utf-8")
    keep = []
    for node in ast.parse(source).body:
        if isinstance(node, ast.FunctionDef) and node.name in {"header", "headers"}:
            keep.append(node)
        if isinstance(node, ast.ClassDef) and node.name in METHODS:
            methods = [n for n in node.body if isinstance(n, ast.FunctionDef)
                       and n.name in METHODS[node.name]]
            assert {n.name for n in methods} == METHODS[node.name]
            constants = [n for n in node.body if isinstance(n, ast.Assign)
                         and n.targets[0].id in {"OPTION", "MAX_DRIFT_NS", "__slots__"}]
            node.body = [*constants, *methods]
            keep.append(node)
    assert {node.name for node in keep} == {*METHODS, "header", "headers"}
    # No import of either script. No socket, reader, real time or external owner.
    scope = dict(time=Time(), socket=SimpleNamespace(MSG_CTRUNC=1, MSG_TRUNC=2, SOL_SOCKET=1),
                 struct=struct, re=re)
    exec(compile(ast.Module(body=keep, type_ignores=[]), name, "exec"), scope)
    return SimpleNamespace(**scope)


def emit(*values):
    print(*values, sep="\t")


def clock_cases(p):
    for right in [-1, 0, 1, 999_999, 1_000_000, 1_000_001]:
        edges = iter([100, 100 + right])
        p.time.clock_gettime_ns = lambda _: next(edges)
        p.time.time_ns = lambda: 10 * SECOND
        emit("sample", right, int(p.ArrivalClock.sample() is not None))
    del p.time.clock_gettime_ns

    def observe(clock, now, offset, sec, ns, mode):
        clock.sample = lambda: (now, now + offset, offset)
        stamp = struct.pack("=qq", sec, ns)
        fields = [(1, 64, stamp if mode != "short" else stamp[:15])]
        if mode == "many":
            fields *= 2
        if mode == "none":
            fields.clear()
        answer = clock.observe(fields, int(mode == "truncated"))
        emit("stamp", now, offset, sec, ns, mode, -1 if answer is None else answer[1])

    c = p.ArrivalClock()
    c.since = c.offset = 100 * SECOND
    for mode in ["short", "none", "many", "truncated", "one"]:
        observe(c, 5*SECOND, 100*SECOND, 102, 3, mode)
    for sec, ns in [(99, 999999999), (100, 0), (100, -1), (100, SECOND),
                    (105, 0), (105, 1), (-1, 0), (2**63-1, 0)]:
        observe(c, 5*SECOND, 100*SECOND, sec, ns, "one")
    for now in [60*SECOND-1, 60*SECOND]:
        observe(c, now, 100*SECOND, 100, 0, "one")
    for drift in [2_000_000, 2_000_001, 2_000_001, 2_000_001]:
        observe(c, 61*SECOND, 100*SECOND+drift, 160, 1, "one")
    observe(c, 62*SECOND, 100*SECOND+2_000_001, 161, 2_000_001, "one")


def delivery_cases(p):
    seen = []
    clock = p.DeliveryTimes(seen.append, 1, 2, 3)
    cases = [(SECOND, SECOND, 0), (SECOND+1, SECOND, 1), (2*SECOND, 0, 2), (3*SECOND, 4*SECOND, 0)]
    cases += [(i*SECOND, 0, 0) for i in range(4, 33)]
    cases += [(i*SECOND, i*SECOND, age) for i, age in [(60, 0), (61, SECOND), (62, 1), (121, 0)]]
    for now, received, age in cases:
        p.time.now = now
        seen.clear()
        clock.emit("udp-invite", (received, age) if received or age else None)
        emit("emit", now, received, age, seen[0].split()[-1] if seen else -1)
    for i, message in enumerate(["INVITE ", "CANCEL ", "NOTIFY ", "INFO ",
                                 "SIP/2.0 200 OK\r\ncseq:\t123\tSubscribe\r\n\r\n",
                                 "SIP/2.0 200 OK\r\n\r\nCSeq: 33 SUBSCRIBE",
                                 "SIP/2.0 403 Test\r\nCSeq: 33 SUBSCRIBE\r\n\r\n"]):
        seen.clear()
        clock.udp(message, None)
        arrived = p.ArrivedText.attach(message, (3, 1))
        emit("udp", i, seen[0].split()[2] if seen else "-", int(hasattr(arrived, "timing")))
    for local, words, size, flags in [(1, 5, 20, 2), (1, 5, 20, 0x12), (0, 5, 20, 2),
                                      (1, 6, 20, 2), (1, 4, 20, 2), (1, 5, 19, 2),
                                      (1, 15, 60, 0x82), (1, 5, 20, 0x04)]:
        seen.clear()
        header = bytearray(68)
        struct.pack_into("!HH", header, 8, 1, 2)
        header[20:22] = bytes([words << 4, flags])
        clock.tcp(3 if local else 4, header, size+8, None)
        emit("tcp", local, words, size, flags, seen[0].split()[2] if seen else "-")


def exchange_cases(p):
    for delay in [4, 6]:
        p.time.now = 0
        exchange = p.RefreshExchange()
        exchange.done = False
        exchange.keys = None
        path = PathStub()
        exchange.leg(path, "public-fixture", delay)
        for t in [0, delay*SECOND - 1_000_000, delay*SECOND, 2*delay*SECOND, 3*delay*SECOND]:
            p.time.now = t
            exchange.tick()
            emit("timer", delay, t, path.sent, round(exchange.wait_time() * SECOND), int(exchange.done))

    for ttl, used in [(0, 1), (10, 0), (10, 1), (32, 1), (60, 1)]:
        p.time.now = 0
        actor, old, new = p.Ims(), PathStub(), PathStub()
        actor.transactions = {1: old} if used else {}
        actor.old_paths = {}
        actor.protected_path = lambda: new
        actor.refresh_exchange = None
        actor.retire(old, ttl)
        for t in [0, 10, 31, 32, 33]:
            p.time.now = t*SECOND
            paths = actor._paths()
            emit("paths", ttl, used, t, len(paths), round(actor.read_timeout(90)*SECOND))


def pending_cases(p):
    actor = p.Ims()
    actor.pending = deque(maxlen=32)
    actor._read_network = lambda _: None
    for method, call, age in [("INVITE", "a", 3), ("INVITE", "a", 4), ("CANCEL", "b", 9),
                              ("OPTIONS", "x", 5), ("CANCEL", "a", 7)]:
        message = (f"{method} sip:test@example.invalid SIP/2.0\r\nCall-ID: {call}\r\n"
                   f"Via: SIP/2.0/UDP test;branch=key\r\nCSeq: 1 {method}\r\n\r\n")
        actor._defer_request(p.ArrivedText.attach(message, (10, age)))
    matched = actor.queued_cancel(actor.pending[0])
    emit("queue", matched.timing[1], *(getattr(m, "timing", (0, 0))[1] for m in actor.pending))


for source in ["a22x-volte", "a22x-volte2"]:
    emit("lane", source)
    current = original(source)
    clock_cases(current)
    delivery_cases(current)
    exchange_cases(current)
    pending_cases(current)
