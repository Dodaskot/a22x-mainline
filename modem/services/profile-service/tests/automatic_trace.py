"""Ordered traces from unmodified pinned Python methods and inert MM ports."""
import ast
import hashlib
from pathlib import Path, PurePosixPath
import re
import stat
import struct
import sys
from types import SimpleNamespace as NS

assert sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
root = Path(sys.argv[1])
SEC = 10**9
KEY = SEC, 1, 3


def source(name, digest):
    data = (root / name).read_bytes()
    assert hashlib.sha256(data).hexdigest() == digest
    return ast.parse(data).body


primary = source("modemd.py", "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9")
secondary = source("automatic.py", "3e49b2d5c2ee8c6313a00ddbc5ee90f268f33a76a77f20ad06f3ca5748cce135")
cls, = (n for n in secondary if isinstance(n, ast.ClassDef) and n.name == "AutomaticProfile")
driver, = (n for n in primary if isinstance(n, ast.ClassDef) and n.name == "Modemd")
fallback, = (n for n in driver.body if isinstance(n, ast.FunctionDef) and n.name == "sim2_home_fallback")


def fixture(path, mode):
    events = []
    note = events.append
    bus = object()
    pair = struct.pack("<4Q", 1, 9, SEC, 1)
    event = NS(run_ns=SEC, boundary=1, card_event=3, cs_event=4, ps_event=5,
               sample=NS(status="READY", epoch=1, cs=2, ps=2, cs_act=3, ps_act=3))
    state = dict(d17q_reg1=1, d17d_lost=0, d17d_flags=0, d17d_run=SEC, d17e_run=SEC)
    props = {"DeviceIdentifier": NS(unpack=lambda: "" if mode == "device" else "fixture")}
    line = NS(bus=bus, last=event, witness=lambda _: KEY, active_query=False, objects={1: {2: props}},
              generation=1000, note=lambda name, *_: note(name.removeprefix("profile-")))
    line.refresh_mode = lambda: note("publish" if line.profile_home else "clear")
    owner = NS(bus=bus, owns_bus_name=True, ims_registered=False)
    parent = NS(owner=owner, now=3*SEC, line=line, flight=None, quiet=SEC, quiet_ns=2*SEC, wake=0,
                awake=lambda: True, idle=lambda: True, port=lambda _: True, status=lambda: state,
                probe=NS(generation_of=lambda _: 1000, crosscheck=lambda _: event))
    parent.clock = parent.elapsed = lambda: parent.now
    api = NS(APN_FILE="override", SWITCH="switch", PROVIDERS=None, APNS_CONF=None, DATA_PROFILE_FILE=None,
             _data_profiles=None, MODEM=0, MODEM2=1, MM_MODEM=2, CALLS="submit",
             PROPS={0: {2: {"CurrentModes": NS(unpack=lambda: (8, 0))}}})
    api.apn_auto = lambda _: True
    buf = bytearray(320)
    buf[:2] = bytes([1, 1])
    buf[4:13] = b"data.test"
    buf[105:111] = bytes([21, 0, 0, 0, 6, 2])

    def build(home, want):
        assert home == "00101" and want
        if not any(x == "build" for x in events):
            note("build")
        return None if mode == "missing" else bytes(buf)

    api.initial_profile = build

    def exists(file):
        if file in ("override", "switch"): return file == mode
        return ("-lookup-" in str(file) and path == "restore"
                or "-attach-" in str(file) and mode == "attached")

    def opened(file, flags, *perm):
        if file == api.CALLS:
            return 3
        if "-pair-" in str(file):
            return 2
        if "-attach-" in str(file):
            note("claim.attach")
            if mode == "claim_error":
                raise OSError()
            return 4
        assert "-lookup-" in str(file)
        note("claim.lookup")
        return 1

    def read(fd, n):
        assert fd == 2 and n == 33
        note("restore."+pair.hex())
        return pair

    def write(fd, data):
        if fd == 2:
            assert data == pair
            note("claim.pair."+data.hex())
        else:
            assert fd == 3 and len(data) == 651
            note("submit."+data[-640:].decode("ascii"))
            if mode == "unknown":
                return 0
        return len(data)

    metadata = NS(st_uid=0, st_gid=0, st_mode=stat.S_IFREG | 0o600, st_nlink=1)
    fake = NS(path=NS(lexists=exists, samestat=lambda a, b: a is b), open=opened,
              O_RDONLY=1, O_WRONLY=2, O_CLOEXEC=4, O_NOFOLLOW=8, O_NONBLOCK=16, O_EXCL=32, O_CREAT=64,
              fstat=lambda _: metadata, stat=lambda *_a, **_kw: metadata, close=lambda _: None,
              read=read, write=write)
    timers = []

    def schedule(ms, callback, *args):
        timers.append((ms, callback, args))
        note(f"delay.{ms}")

    class Reader:
        def __init__(self, _owner):
            pass

        def close(self):
            pass

    class Transaction:
        def __init__(self, reader, slot, valid, resolve):
            assert slot == 1
            self.slot, self.valid, self.resolve = slot, valid, resolve
            self.first = self.done = False
            self.wait = path == "wait"

        def inspect(self):
            if not self.first:
                note("inspect")
                self.first = True
            resolved = self.done or path == "restore"
            receipt = (1, 3, 9) if resolved else (1, 2, 0) if path == "busy" else (0, 0, 0)
            return NS(run=SEC, source=SEC, control=1, ps=2, ps_event=5,
                      cards=((), (1, 1, 3, SEC, 2)), head=9 if resolved else 8,
                      receipts=((0, 0, 0), receipt))

        def begin(self, cut):
            assert self.valid(cut)
            self.origin = cut
            note("begin")

        def poll(self):
            note("poll")
            if self.wait:
                self.wait = False
                return None
            self.done = True
            return self.resolve(1, 8, 9, 9)

        def close(self):
            note("close")

    class Settings:
        def __init__(self, active, glib, clock, callback):
            assert active is bus
            self.callback = callback

        def start(self, device, home, roaming):
            assert home == "00101" and device == "fixture"
            note("settings.roam" if roaming else "settings.home")

        def close(self):
            note("cancel")

    def resolve(reader, slot, lower, upper, index, allowed):
        assert (slot, lower, upper, index) == (1, 8, 9, 9) and "00101" in allowed
        return "00101"

    env = dict(Records=Reader, HomeRead=Transaction, ReadSettings=Settings, matched_home=resolve,
               os=fake, re=re, stat=stat, struct=struct, Path=PurePosixPath, GLib=NS(timeout_add=schedule),
               print=lambda *_a, **_kw: None, networks=lambda *_: {"00101"})
    exec(compile(ast.Module(body=[cls], type_ignores=[]), "automatic.py", "exec"), env)
    profile = env["AutomaticProfile"](parent, api, mode != "homeonly")
    assert not any([profile.card, profile.home, profile.pending, profile.reader, profile.waiting, profile.work])
    return profile, parent, event, events, timers


def report(group, name, p, log):
    line = f"{','.join(log)}|{p.work or 'idle'}|{int(bool(p.home))}|{int(bool(p.waiting or p.pending))}|none"
    print(group, name, line, sep="\t")


def delay(p, log):
    if p.next > p.parent.now:
        log.append(f"delay.{(p.next-p.parent.now)//10**6}")


def flow(path, mode):
    p, parent, event, log, timers = fixture(path, mode)
    assert p.track(parent.line, event) is None
    if path == "busy":
        delay(p, log)
        return report("flow", path, p, log)
    while timers:
        ms, callback, args = timers.pop(0)
        parent.now += ms*10**6
        assert callback(*args) is False
    assert p.home == "00101" and parent.line.profile_key == KEY
    delay(p, log)
    parent.now += SEC-1
    assert p.track(parent.line, event) is None and p.waiting is None
    parent.now += 1
    assert p.track(parent.line, event) is None
    if mode == "reset":
        assert p.reset() is None
    elif mode == "cancel":
        assert p.policy_changed() is None
        delay(p, log)
    elif mode not in ("device", "homeonly", "attached"):
        assert p.waiting.callback(p.waiting, mode != "deny") is None
        delay(p, log)
    report("flow", path+"."+mode, p, log)


def fallback_case(mode):
    p, parent, event, log, _ = fixture("fallback", mode)
    p.line, p.work, p.card = parent.line, "held", KEY
    owner = NS(sim2=NS(profile=p), command=lambda _: log.append("request"), _sec_head=lambda: 8)
    env = dict(time=NS(monotonic=lambda: parent.now / SEC), SEC=object(),
               _new_events=lambda *_a, **_kw: [(9, (None, None, "ipc1", "0a02/2"), object())],
               imsi_answer=lambda _: None if mode == "empty" else object(), home_plmn=lambda _: "00101",
               apn_auto=lambda _: mode != "missing", print=lambda *_a, **_kw: None)
    exec(compile(ast.Module(body=[fallback], type_ignores=[]), "modemd.py", "exec"), env)
    assert env["sim2_home_fallback"](owner) is None
    parent.now += 10*SEC+1 if mode == "expired" else SEC
    assert env["sim2_home_fallback"](owner) is None
    assert env["sim2_home_fallback"](owner) is None
    delay(p, log)
    report("fallback", mode, p, log)


for path in ("fresh", "wait", "restore"):
    for mode in ("submit", "unknown", "missing", "deny", "reset", "cancel", "claim_error", "homeonly", "device", "attached"):
        flow(path, mode)
flow("busy", "none")
for mode in ("resolved", "empty", "missing", "expired"):
    fallback_case(mode)


def guards():
    names = ("ok", "line", "flight", "awake", "query", "objects", "idle", "primary", "clock", "port",
             "generation", "reg1", "lost", "witness", "mms", "run", "flags", "override", "switch", "ims",
             "initial", "mode", "owner", "bus")
    for name in names:
        p, parent, event, _, _ = fixture("fresh", name)
        p.line, p.card = parent.line, KEY
        if name == "line": parent.line = None
        if name == "flight": parent.flight = True
        if name == "awake": parent.awake = lambda: False
        if name == "query": parent.line.active_query = True
        if name == "objects": parent.line.objects = {}
        if name == "idle": parent.idle = lambda: False
        if name == "primary": parent.owner.imsi_seq = 1
        if name == "clock": parent.wake = 100_000_000
        if name == "port": parent.port = lambda _: False
        if name == "generation": parent.line.generation = 1001
        if name == "reg1": parent.status()["d17q_reg1"] = 0
        if name == "lost": parent.status()["d17d_lost"] = 1
        if name == "witness": parent.probe.crosscheck = lambda _: None
        if name == "mms": parent.owner.mms = NS(request=True)
        if name == "run": parent.status()["d17d_run"] = 2*SEC
        if name == "flags": parent.status()["d17d_flags"] = 2
        if name == "ims": parent.owner.ims_registered = True
        if name == "initial": parent.owner.initial_pending = True
        if name == "mode": p.api.PROPS[0][2]["CurrentModes"].unpack = lambda: (0, 0)
        if name == "owner": parent.owner.owns_bus_name = False
        if name == "bus": parent.owner.bus = None
        ordinary, legacy, why = p.valid(KEY), p.valid(KEY, legacy=True), p.why(KEY)
        reason = {"ok": "Open", "imsi": "PrimaryQuery"}.get(why, why.capitalize())
        print("guard", name, f"{int(ordinary)}|{int(legacy)}|{reason}", sep="\t")
    from itertools import product
    labels = {None: "Wait", "ps": "Packet", "cs": "Circuit"}
    for cs, ps, ca, pa in product((0, 1, 2, 6), (0, 1, 2, 6), (0, 1, 2, 3, 33, 255), (0, 1, 2, 3, 33, 255)):
        p, parent, event, _, _ = fixture("fresh", "submit")
        p.line, p.card = parent.line, KEY
        v = event.sample
        v.cs, v.ps, v.cs_act, v.ps_act = cs, ps, ca, pa
        states = []
        for parent.now in (3*SEC, 23*SEC-1, 23*SEC):
            states.append(labels[p.registered(event)])
        print("registration", f"{cs}.{ps}.{ca}.{pa}", f"{','.join(states)}|{int(p.valid(KEY))}|{int(p.valid(KEY, True))}", sep="\t")
    for phase, age, bad in product((3, 4), range(10), range(5)):
        p, parent, _, _, _ = fixture("restore", "submit")
        p.line, p.card = parent.line, KEY
        first = NS(run=SEC, cards=((), (1, 1, 3, SEC, 2)), ps=2, ps_event=5, source=SEC, control=1,
                   receipts=((), (1, phase, 9 if phase == 3 else 0)), head=9+age)
        pair = [1, 9, SEC, 1]
        if bad:
            pair[bad-1] += 1
        p.restore.__globals__["os"].read = lambda *_: struct.pack("<4Q", *pair)
        req = NS(inspect=lambda: first, resolve=lambda *_: "resolved")
        try:
            result = p.restore(req, first, KEY)
        except ValueError:
            result = "invalid"
        print("marker", f"{phase}.{age}.{bad}", result, sep="\t")


guards()
