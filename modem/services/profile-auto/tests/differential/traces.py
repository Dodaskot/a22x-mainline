"""Synthetic cross-language profile traces. Only AutomaticProfile is extracted.
No module from the daemon is imported. The reader and settings are in-memory
ports. The two outward writes are replaced before invoking the first method.
"""
from collections import Counter
from itertools import product
from pathlib import Path, PurePosixPath
import ast
import runpy
import stat
import struct
import sys
from types import SimpleNamespace as NS

base = runpy.run_path(str(Path(__file__).with_name("reference.py")))
fixture, env, fake = (base[k] for k in ("fixture", "env", "fake"))
SEC, KEY = base["SEC"], base["KEY"]
env["print"] = lambda *args, **kwargs: None
env["policy_read"] = lambda device, home, roaming: (device, home, roaming)
settings = next(n for n in base["source"].body if isinstance(n, ast.ClassDef) and n.name == "ReadSettings")
exec(compile(ast.Module([settings], type_ignores=[]), str(base["REF"]), "exec"), env)
S = 3 * SEC
counts = Counter()
group = ""


def profile(frame, event, _arg):
    if event == "call" and frame.f_code.co_filename == str(base["REF"]) and frame.f_code.co_firstlineno >= base["cls"].lineno:
        name = frame.f_code.co_name
        if not name.startswith("<"):
            counts[group, name] += 1


def emit(inputs, *values):
    print(" ".join(map(str, (group, *inputs))), *values, sep="\t")


def record(cs=2, ps=2, ca=3, pa=3, ce=4, pe=5):
    return NS(run_ns=SEC, card_event=3, boundary=1, cs_event=ce, ps_event=pe,
              sample=NS(status="READY", epoch=1, cs=cs, ps=ps, cs_act=ca, ps_act=pa))


def valid_cases():
    flags = ("ok", "card", "line", "flight", "bus", "owner", "awake", "query",
             "objects", "idle", "primary", "clock", "port", "generation",
             "absent-gen", "reg1", "lost", "cross", "last", "witness", "mms",
             "flags", "run", "erun", "apn", "switch", "ims", "initial", "modes")
    views = ("packet", "conflict", "wait", "circuit", "empty", "CARD_NOT_PRESENT",
             "CARD_ERROR", "PIN_REQUIRED", "PUK_REQUIRED", "CARD_BLOCKED", "LOCKED",
             "UNKNOWN", "NO_REPORT")
    for mode in views:
        for i, first in enumerate(flags):
            others = flags[i:] if mode == "packet" else ("ok",)
            for second, legacy in product(others, (0, 1)):
                a, p, current = fixture()
                if mode == "conflict":
                    current.sample.cs = 6
                elif mode in ("wait", "circuit"):
                    current.sample.ps = 1
                elif mode != "packet":
                    current.sample.cs = current.sample.ps = -1
                    current.sample.cs_act = current.sample.ps_act = -1
                    current.cs_event = current.ps_event = 0
                    if mode != "empty":
                        current.sample.status = mode
                        current.card_event = 0 if mode in ("UNKNOWN", "NO_REPORT") else 1
                if mode == "circuit":
                    assert a.registered(current) is None
                    p.now += 20 * SEC
                blocked = {first, second}
                key = a.card = (current.run_ns, current.sample.epoch, current.card_event)
                a.line.witness = lambda row: (row.run_ns, row.sample.epoch, row.card_event)
                for flag in blocked:
                    if flag == "card": key = (SEC, 3, 4)
                    if flag == "line": p.line = None
                    if flag == "flight": p.flight = object()
                    if flag == "bus": p.owner.bus = None
                    if flag == "owner": p.owner.owns_bus_name = False
                    if flag == "awake": p.awake = lambda: False
                    if flag == "query": a.line.active_query = True
                    if flag == "objects": a.line.objects = None
                    if flag == "idle": p.idle = lambda: False
                    if flag == "primary": p.owner.imsi_seq = 1
                    if flag == "clock": p.wake = 100_000_000
                    if flag == "port": p.port = lambda _: False
                    if flag == "generation": a.line.generation = 1001
                    if flag == "absent-gen": p.probe.generation_of = lambda _: None
                    if flag == "reg1": p.status()["d17q_reg1"] = 0
                    if flag == "lost": p.status()["d17d_lost"] = 1
                    if flag == "cross": p.probe.crosscheck = lambda _: None
                    if flag == "last": a.line.last = None
                    if flag == "witness": a.line.witness = lambda _: (SEC, 2, 4)
                    if flag == "mms": p.owner.mms = NS(request=True)
                    if flag == "flags": p.status()["d17d_flags"] = 30
                    if flag == "run": p.status()["d17d_run"] += 1
                    if flag == "erun": p.status()["d17e_run"] += 1
                    if flag == "ims": p.owner.ims_registered = True
                    if flag == "initial": p.owner.initial_pending = True
                    if flag == "modes": a.api.PROPS[0][1]["CurrentModes"].unpack = lambda: (6, 0)
                fake.path.lexists = lambda path: path in blocked
                before = a._cs_since
                why = a.why(key, bool(legacy))
                assert a._cs_since == before
                valid = a.valid(key, bool(legacy))
                emit((mode, first, second, legacy), int(valid), why)
    fake.path.lexists = lambda _: False


def cut(head=8, phase=0, serial=0, event=0):
    return NS(run=SEC, cards=((1, 1, 3, SEC, 2),) * 2, ps=2, ps_event=5,
              source=SEC, control=1, receipts=((0, 0, 0), (serial, phase, event)), head=head)


def cut_cases():
    for field in ("ok", "run", "epoch", "boundary", "event", "stamp", "status",
                  "ps", "ps_event", "source", "control", "head"):
        a, _, current = fixture()
        c = cut()
        if field in ("epoch", "boundary", "event", "stamp", "status"):
            card = list(c.cards[1])
            card[("epoch", "boundary", "event", "stamp", "status").index(field)] += 1
            c.cards = (c.cards[0], tuple(card))
        elif field != "ok":
            setattr(c, field, getattr(c, field) + 1)
        emit((field,), int(a.cut(c, current)), int(a.valid(KEY, cut=c)))


def registration():
    # A quiet observation defers outward work while tracking real transitions.
    for first, interruption, delta in product((2, 6), ("none", "manual", "packet", "loss",
                                                         "roam", "repeat", "record"), (-1, 0, 1)):
        a, p, current = fixture(cs=first, ps=1)
        p.quiet_ns = 120 * SEC
        p.probe.crosscheck = lambda _: p.line.last
        states = []
        def observe(t, event):
            p.now, p.line.last = t, event
            a.track(p.line, event)
            before = a._cs_since
            via = a.registered(event, observe=False)
            why = a.why(a.card)
            assert before == a._cs_since
            states.append(f"{via or '-'}:{why}")
        observe(S, current)
        if interruption == "manual": a.interrupt_registration()
        changed = record(first, 1, ce=6, pe=7)
        if interruption == "packet": changed.sample.ps = first
        if interruption == "loss": changed.sample.cs = 1
        if interruption == "roam": changed.sample.cs = 8 - first
        if interruption == "record":
            a.reset()
        observe(S + SEC, current if interruption == "none" else changed)
        back = record(first, 1, ce=8, pe=9)
        observe(S + 2 * SEC, back)
        observe(S + 20 * SEC + delta, back)
        observe(S + 21 * SEC + delta, back)
        observe(S + 22 * SEC + delta, back)
        emit((first, interruption, delta), ";".join(states))


class Scenario:
    """The port implementations expose outcomes and keep only synthetic ordinals."""
    def __init__(self, mode, enabled=True):
        self.mode = mode
        self.actions = []
        self.rows = []
        self.timer = None
        self.closed = False
        self.a, self.p, self.current = fixture()
        a, p = self.a, self.p
        a.line = a.card = None
        a.enabled = enabled
        p.probe.crosscheck = lambda _: p.line.last
        p.line.note = lambda status, _: self.actions.append(status.removeprefix("profile-"))
        p.line.refresh_mode = lambda: self.actions.append("publish" if p.line.profile_home else "clear")
        p.line.objects = {2: {1: {"DeviceIdentifier": NS(unpack=lambda: "" if self.mode == "nodevice" else "test")}}}
        a.api.MODEM2 = 2
        a.api.PROVIDERS = a.api.APNS_CONF = a.api.DATA_PROFILE_FILE = a.api._data_profiles = None
        env.update(GLib=NS(timeout_add=self.timer_add), networks=lambda *_: {"00101", "001001"},
                   print=lambda *args, **kwargs: None)
        self.root = a.root
        self.reader = NS(close=self.close_reader)
        self.req = NS(inspect=self.inspect, begin=self.begin, poll=self.poll,
                      resolve=self.resolve, close=lambda: None)
        self.origin = cut()
        self.latest = self.origin
        self.result = "00101"
        self.pair = [1, 9, SEC, 1]
        self.metadata = NS(st_uid=0, st_mode=stat.S_IFREG | 0o600, st_nlink=1)
        self.marker = False
        self.attach = False
        self.pending_waits = 0
        self.file_size = 32
        self.claim_error = None
        self.lookup_reads = 0
        fake.path.lexists = lambda path: ((path.name.startswith("a22x-secondary-lookup-") and self.marker) or
                                          (path.name.startswith("a22x-secondary-attach-") and self.attach)) if isinstance(path, PurePosixPath) else False
        fake.fstat = lambda _: self.metadata
        fake.read = lambda fd, size: (struct.pack("<4Q", *self.pair) + b"x")[:min(size, self.file_size)]
        a.reader_type = lambda _: self.reader
        a.transaction = self.transaction
        a.claim = self.claim
        a.submit = self.submit
        a.settings = self.settings
        a.api.apn_auto = lambda _: ()
        a.api.initial_profile = self.build
        self.built = False

    def close_reader(self):
        assert not self.closed
        self.closed = True
        self.actions.append("close")

    def timer_add(self, delay, cb, req, key):
        assert self.timer is None and cb == self.a.poll and req is self.req and key == KEY
        self.timer = self.p.now + delay * 1_000_000, cb

    def transaction(self, reader, slot, guard, _resolve):
        assert reader is self.reader and slot == 1
        self.guard = guard
        return self.req

    def inspect(self):
        self.lookup_reads += 1
        if self.lookup_reads == 1:
            self.actions.append("inspect")
        if self.mode == "inspect-failed": raise ValueError()
        return self.latest

    def claim(self, name, key, data=b""):
        assert key == KEY
        if name == "pair":
            assert len(data) == 32
            self.actions.append("pair." + data.hex())
        else:
            assert not data
            self.actions.append(name)
        if name == self.claim_error: raise OSError()
        if name == "attach": self.attach = True

    def begin(self, current):
        assert current == self.origin and self.guard(current)
        self.req.origin = current
        self.actions.append("begin")
        if self.mode == "begin-rejected": raise ValueError()

    def poll(self):
        self.actions.append("poll")
        if self.pending_waits:
            self.pending_waits -= 1
            return None
        if self.mode == "poll-error": raise ValueError()
        return self.result

    def resolve(self, lane, low, high, event):
        assert lane == 1 and low == event-1 and high == self.origin.head and event == self.pair[1]
        self.actions.append(f"restore.{low}.{high}.{event}")
        if self.mode == "stale-read": self.latest = cut(high+1, 3, 1, 9)
        if self.mode == "stale-guard": self.p.owner.mms = NS(request=True)
        if self.mode == "resolve-failed": raise ValueError()
        return self.result

    def settings(self, bus, _loop, _elapsed, callback):
        assert bus is self.p.owner.bus and callback == self.a.decision
        request = env["ReadSettings"](bus, _loop, _elapsed, callback)
        def advance():
            device, home, roaming = request.request
            assert device == "test" and home == self.a.home
            self.actions.append(f"read.{int(roaming)}")
        request.advance = advance
        request.close = lambda: self.actions.append("cancel")
        return request

    def build(self, _home, _choice):
        if not self.built:
            self.actions.append("build")
        self.built = True
        if self.mode == "missing": return None
        raw = bytearray(320)
        raw[:2], raw[4:8], raw[105:111] = b"\1\1", b"test", bytes((21, 0, 0, 0, 6, 2))
        if self.mode == "bad-format": raw[319] = 1
        if self.mode == "short": raw.pop()
        return bytes(raw)

    def submit(self, body, valid):
        assert len(body) == 320 and valid()
        self.actions.append("submit")
        return self.mode != "uncertain"

    def record(self):
        a = self.a
        left = max(0, a.next - self.p.now)
        if self.timer: left = self.timer[0] - self.p.now
        current = "reader" if a.pending else "policy" if a.waiting else "-"
        if a.waiting: left = a.waiting.stop - self.p.now
        home = {None: 0, "00101": 1, "001001": 2}[a.home]
        assert not a.home or (a.line.profile_key == a.card and a.line.profile_home == a.home)
        self.rows.append(f"{a.work or 'idle'},{home},{current},{left},{'/'.join(self.actions) or '-'}")
        self.actions.clear()

    def track(self, now):
        self.p.now = now
        self.a.track(self.p.line, self.p.line.last)
        self.record()

    def fire(self):
        due, cb = self.timer
        self.timer = None
        self.p.now = due
        assert cb(self.req, KEY) is False
        self.record()

    def restored(self, phase=3, age=0):
        self.marker = True
        self.latest = self.origin = cut(9 + age, phase, 1, 9 if phase == 3 else 0)

    def output(self, *inputs):
        assert not self.actions
        emit(inputs, ";".join(self.rows))


def armed():
    for fault in ("busy1", "busy2", "crossed", "wrong-ps", "wrong-run", "inspect-failed",
                  "lookup-failed", "begin-rejected"):
        s = Scenario(fault)
        if fault in ("busy1", "busy2"):
            rows = list(s.origin.receipts)
            rows[int(fault[-1])-1] = (1, 2, 0)
            s.origin.receipts = tuple(rows)
        if fault == "crossed": s.origin.ps_event += 1
        if fault == "wrong-ps": s.origin.ps = 6
        if fault == "wrong-run":
            s.origin.run -= 1
        if fault == "lookup-failed": s.claim_error = "lookup"
        s.track(S)
        s.track(S + 2*SEC - 1)
        s.output(fault)


def fresh():
    for mode, waits in product(("ok", "six", "phase", "serial", "ordinal", "stale", "blocked",
                                "pair-failed", "stale-callback"), (0, 1, 3)):
        s = Scenario(mode)
        s.track(S)
        if mode == "stale-callback":
            assert s.a.poll(object(), KEY) is False
            assert s.a.poll(s.req, (SEC, 1, 4)) is False
            s.record()
        s.track(S+199_999_999)
        s.pending_waits = waits
        for _ in range(waits):
            s.fire()
            s.track(s.timer[0] - 1)
        s.latest = cut(9, 3, 1, 9)
        if mode == "phase": s.latest = cut(9, 4, 1, 0)
        if mode == "serial": s.latest = cut(9, 3, 2, 9)
        if mode == "ordinal": s.latest = cut(9, 3, 1, 8)
        if mode == "stale": s.latest.ps_event = 6
        if mode == "blocked": s.p.owner.mms = NS(request=True)
        if mode == "pair-failed": s.claim_error = "pair"
        if mode == "six": s.result = "001001"
        s.fire()
        assert s.a.poll(s.req, KEY) is False
        s.record()
        s.output(mode, waits)


def restores():
    variants = ("ok", "six", "uid", "regular", "mode", "links", "long", "short-marker",
                "serial", "event", "source", "control", "zero", "stale-read",
                "stale-guard", "resolve-failed", "disallowed", "malformed")
    for mode, phase, age in product(variants, (3, 4), (0, 1, 7, 8)):
        s = Scenario(mode)
        s.restored(phase, age)
        if mode == "uid": s.metadata.st_uid = 1
        if mode == "regular": s.metadata.st_mode = stat.S_IFDIR | 0o600
        if mode == "mode": s.metadata.st_mode = stat.S_IFREG | 0o640
        if mode == "links": s.metadata.st_nlink += 1
        if mode == "long": s.file_size = 33
        if mode == "short-marker": s.file_size = 31
        if mode in ("serial", "event", "source", "control"):
            s.pair[("serial", "event", "source", "control").index(mode)] += 1
        if mode == "zero": s.pair[1] = 0
        if mode == "six": s.result = "001001"
        if mode == "disallowed": s.result = "00102"
        if mode == "malformed": s.result = "abc"
        s.track(S)
        s.track(S + SEC - 1)
        s.output(mode, phase, age)


def decisions():
    variants = ("ok", "denied", "blocked", "changed", "foreign", "bad-format", "short",
                "missing", "claim-failed", "uncertain", "cancel", "reset", "disabled",
                "existing", "nodevice", "quiet", "packet-only", "modes")
    for mode, roaming, lag in product(variants, (0, 1), (0, 1, 2_999_999_999)):
        s = Scenario(mode, mode != "disabled")
        s.restored()
        s.track(S)
        s.track(S + SEC - 1)
        if mode == "existing": s.attach = True
        if mode == "quiet": s.p.quiet = S
        if mode == "modes": s.a.api.PROPS[0][1]["CurrentModes"].unpack = lambda: (6, 0)
        if mode == "claim-failed": s.claim_error = "attach"
        code = 6 if roaming else 2
        s.p.line.last = record(code, code, pa=33 if mode == "packet-only" else 3, ce=6, pe=7)
        s.track(S + SEC)
        source = s.a.waiting
        if source:
            s.p.now += lag
            if mode == "foreign":
                s.a.decision(object(), True)
                s.record()
            if mode == "blocked": s.p.owner.mms = NS(request=True)
            if mode == "changed": s.p.line.last = record(code, code, ce=8, pe=9)
            if mode == "cancel": s.a.policy_changed()
            if mode == "reset": s.a.reset()
            s.a.decision(source, mode != "denied")
            s.record()
            s.a.decision(source, True)
            s.record()
            if mode in ("cancel", "missing", "denied"):
                s.track(s.a.next-1)
                s.track(s.a.next)
        s.output(mode, roaming, lag)


def circuit():
    # A rejected crosscheck breaks the grace period. A concurrent operation
    # only pauses scheduling, so the very next observation can still qualify.
    for interruption, roaming in product(("port", "generation", "reg1", "lost", "witness",
                                           "idle", "mms", "clock", "flags", "suspend"), (0, 1)):
        s = Scenario(interruption)
        s.restored()
        s.track(S)
        s.p.line.last = record(6 if roaming else 2, 1, ce=6, pe=7)
        start = S + SEC
        s.track(start)
        deadline = start + 20*SEC
        s.track(deadline-1)
        p = s.p
        if interruption == "port": p.port = lambda _: False
        if interruption == "generation": p.line.generation = 1001
        if interruption == "reg1": p.status()["d17q_reg1"] = 0
        if interruption == "lost": p.status()["d17d_lost"] = 1
        if interruption == "witness": p.probe.crosscheck = lambda _: None
        if interruption == "idle": p.idle = lambda: False
        if interruption == "mms": p.owner.mms = NS(request=True)
        if interruption == "clock": p.wake = 100_000_000
        if interruption == "suspend":
            s.a.interrupt_registration()
            p.quiet = deadline
        if interruption == "flags": p.status()["d17d_flags"] = 2
        s.track(deadline)
        p.port = lambda _: True
        p.line.generation = 1000
        p.status().update(d17q_reg1=1, d17d_lost=0, d17d_flags=0)
        p.probe.crosscheck = lambda _: p.line.last
        p.idle = lambda: True
        p.owner.mms = None
        p.wake = 0
        s.track(deadline+1)
        if not s.a.waiting:
            if interruption == "suspend":
                s.track(deadline+20*SEC-1)
                s.track(deadline+20*SEC)
            else:
                s.track(deadline+20*SEC)
                s.track(deadline+20*SEC+1)
        s.output(interruption, roaming)


def exceptional():
    s = Scenario("poll-error")
    s.track(S)
    s.fire()
    s.output("poll-error")


if __name__ == "__main__":
    sys.setprofile(profile)
    for group, run in (("G", valid_cases), ("C", cut_cases), ("R", registration),
                       ("A", armed), ("P", fresh), ("M", restores),
                       ("D", decisions), ("F", circuit), ("U", exceptional)):
        run()
    sys.setprofile(None)
    for (g, name), count in sorted(counts.items()):
        print(g, name, count, sep="\t", file=sys.stderr)
