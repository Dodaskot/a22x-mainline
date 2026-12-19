"""Invoke the pinned functions on synthetic state. No daemon imports."""
import ast
import hashlib
from itertools import product
from pathlib import Path
import sys
from types import SimpleNamespace as NS

assert sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
path = Path(sys.argv[1]) / "modemd.py"
raw = path.read_bytes()
assert hashlib.sha256(raw).hexdigest() == "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"
tree = ast.parse(raw).body
SEC = 10**9


def method(cls, name):
    owner, = (n for n in tree if isinstance(n, ast.ClassDef) and n.name == cls)
    fn, = (n for n in owner.body if isinstance(n, ast.FunctionDef) and n.name == name)
    return fn


def defs(nodes, env):
    module = ast.fix_missing_locations(ast.Module(nodes, type_ignores=[]))
    exec(compile(module, "modemd.py", "exec"), env)
    return NS(**env)


def idle():
    ctx = NS()
    props = {0: {".Modem.Modem3gpp.Ussd": {"State": NS(unpack=lambda: 2 if ctx.mask & 32768 else 1)}}}
    api = defs([method("AutomaticSecond", "idle")], dict(PROPS=props, MODEM=0, I=""))
    for mask in range(65536):
        ctx.mask = mask
        b = lambda n: bool(mask & (1 << n))
        ptr = lambda n: 0 if b(n) else None
        owner = NS(owns_bus_name=not b(0), call_current=lambda: b(1), ims_owns_voice=lambda: b(2),
                   ims_stopping=b(3), ims_pending_end=b(4), voice=b(5), outbox=b(6), mms=NS(context=ptr(7)),
                   cs_closing=b(8), ussd_inv=ptr(9), ussi_id=ptr(10), ussi_probe=ptr(11),
                   cs_query=ptr(12), cs_action=ptr(13), cb_pending=ptr(14))
        print("idle", mask, int(api.idle(NS(owner=owner))), sep="\t")


def identity(mode):
    log = []
    ctx = NS(now=2*SEC, status="READY")
    clock = NS(monotonic=lambda: ctx.now / SEC, monotonic_ns=lambda: ctx.now,
               CLOCK_BOOTTIME=None, clock_gettime_ns=lambda _: ctx.now)

    def rows(*_a, **_kw):
        log.append("drain")
        return [(9, (None, None, "ipc0", "0a02/2"), object())] if mode != "waiting" else []

    class Value:
        def __init__(self, _sig, val):
            self.value = val

        def unpack(self):
            return self.value

    props = {"m": {"m": {"Sim": Value("o", "s")}}, "s": {"i.Sim": {}}}
    env = dict(SIM_STATUS="status", SIM="s", MODEM="m", MM_MODEM="m", MM_SIM="i.Sim", I="i",
               SEC=object(), _read_text=lambda _: "SIM1 "+ctx.status, CB_PROFILE_MODE="local-v1",
               RADIO_OFF="flight", os=NS(path=NS(exists=lambda _: mode == "insert_off")),
               time=clock, print=lambda *_a, **_kw: None, _new_events=rows, V=Value,
               imsi_answer=lambda _: object(), home_plmn=lambda _: "00101", operator=lambda _: "",
               PROPS=props, XML={"i.Sim": ""}, _CARD_LABELS=set(),
               GLib=NS(Error=RuntimeError, timeout_add=lambda ms, _: ms == 3000))
    api = defs([method("Modemd", "sync_primary_sim"), method("Modemd", "sim_identity")], env)

    class Driver:
        sim_identity = api.sim_identity
        sync_primary_sim = api.sync_primary_sim
        imsi_received = primary_missing = cb_done = False
        imsi_seq = home = _data_removed_ms = None
        imsi_high = sim1_gen = 0
        imsi_at = -1e9
        persim = object()
        present = True
        sim_id = 1
        cb_pages = {}
        cb_seen = set()
        bus = NS(unregister_object=lambda _: None)
        ussd_inv = object() if mode == "ussd" else None
        sim_lock = lambda self: 2 if mode == "lock" else 1
        _sec_head = lambda self: 8
        _withdraw_internet = ussi_reset = radio_back_on = lambda self: None
        export = lambda *_: 1

        def __setattr__(self, key, value):
            if key == "initial_pending":
                log.append("initial.clear")
            elif key == "sim1_gen":
                log.append("service.reset")
            elif key == "home" and self.home is not None and value is None:
                log.append("home.clear")
            elif key == "cb_done" and value is False:
                log.append("alerts.clear")
            object.__setattr__(self, key, value)

        def _nm_forget(self):
            if not log or log[-1] != "forget":
                log.append("forget")

        def command(self, _):
            log.append("query" if ctx.status == "READY" else "reselect")

        def update(self, obj, interface, **fields):
            props[obj][interface].update(fields)
            if fields.get("OperatorIdentifier") and fields["OperatorIdentifier"].unpack():
                assert fields["OperatorIdentifier"].unpack() == "00101"
                log.append("home.publish")

    d = Driver()
    assert d.sim_identity() is None
    if mode not in ("lock", "ussd", "no_packet"):
        ctx.now = 3*SEC
        if mode == "ussd_drain":
            d.ussd_inv = object()
        assert d.sim_identity() is None
        if mode in ("remove", "error", "insert", "insert_off"):
            ctx.now = 4*SEC
            ctx.status = "CARD_ERROR" if mode == "error" else "ABSENT"
            assert d.sim_identity() is None
            if mode.startswith("insert"):
                ctx.now = 5*SEC
                ctx.status = "PIN_REQUIRED"
                assert d.sim_identity() is None
    print("identity", mode, ",".join(log)+"|none", sep="\t")


def initial():
    class Base:
        def initial(self, data):
            pass

    cls = ast.ClassDef(name="AutomaticCard", bases=[ast.Name(id="Base", ctx=ast.Load())], keywords=[],
                       body=[method("AutomaticCard", "initial")], decorator_list=[], type_params=[])
    api = defs([cls], dict(Base=Base))
    for mask in range(1024):
        b = lambda n: bool(mask & (1 << n))
        line = api.AutomaticCard()
        line.dormant = None
        line.clock = lambda: SEC
        line.closed, line.active_query = b(7), b(8)
        line.mode = 2 if b(9) else 0
        line.last = NS(sample=NS(status="READY"), cs_event=int(b(6)), ps_event=0)
        line.domains = NS(current=lambda _: not b(3), cs=(1, 0 if b(4) else 255), ps=(1, 0 if b(5) else 255))
        assert line.initial(dict(op=2 if b(0) else 1, enabled=2 if b(1) else 0, fenced=b(2))) is None
        print("initial", mask, f"{int(line.dormant is not None)}|none", sep="\t")


def advance():
    event = NS(run_ns=SEC, boundary=1, card_event=1, cs_event=0, ps_event=0,
               sample=NS(status="READY", epoch=1, events=1, cs=None, ps=None, cs_act=None, ps_act=None))
    key = SEC, 1, 1
    bus = object()
    ctx = NS()

    class LocalSlot2:
        def poll(self, *_):
            ctx.log.append("passive")

    class Card:
        def __init__(self, selection):
            assert selection == ",".join(map(str, key))
            self.contact = None
            self.spent = self.closed = False
            self.bus = bus
            self.last = event
            self.objects = True
            self._dormant = (event, SEC) if ctx.mask & 4 else None
            ctx.log.append("create")

        def poll(self, *_):
            ctx.log.append("settings")

        @property
        def dormant(self):
            return self._dormant

        @dormant.setter
        def dormant(self, value):
            ctx.log.append("clear")
            self._dormant = value

    def enable(line, *_):
        line.dormant = None

    follows, = (n for n in tree if isinstance(n, ast.FunctionDef) and n.name == "slot2_follows")
    oracle = defs([follows, method("AutomaticSecond", "advance"), method("AutomaticSecond", "detach")],
                  dict(LocalSlot2=LocalSlot2, AutomaticCard=object))
    for t, delta, mask in product((3*SEC-1, 3*SEC, 17*SEC-1, 17*SEC), (0, 99_999_999, 100_000_000), range(32)):
        ctx.log, ctx.mask = [], mask
        probe = NS(generation_of=lambda _: 1, witness=lambda _: key, crosscheck=lambda _: event)
        prof = NS(reset=lambda: ctx.log.append("detach"), track=lambda *_: ctx.log.append("track"),
                  interrupt_registration=lambda: ctx.log.append("interrupt"))
        obj = NS(probe=probe, owner=NS(bus=bus, owns_bus_name=True), elapsed=lambda: t+delta,
                 clock=lambda: t, flight=(True,) if mask & 8 else None, line=None,
                 candidate=key, quiet=SEC, wake=0, fence=None, line_type=Card, last=event,
                 profile=prof, quiet_ns=2*SEC, max_age=8*SEC, awake=lambda: not mask & 16,
                 idle=lambda: not mask & 1, port=lambda _: not mask & 2, enable=enable)
        obj.detach = lambda: oracle.detach(obj)
        assert oracle.advance(obj, bus, {}) is None
        print("advance", f"{t}.{delta}.{mask}", ",".join(ctx.log)+"|none", sep="\t")


idle()
for scenario in ("ready", "lock", "ussd", "ussd_drain", "waiting", "remove", "error", "insert", "insert_off", "no_packet"):
    identity(scenario)
initial()
advance()


def repeated_poll(mode):
    import errno

    log = []
    event = NS(run_ns=SEC, boundary=1, card_event=1, cs_event=0, ps_event=0,
               sample=NS(status="READY", epoch=1, events=1, cs=None, ps=None, cs_act=None, ps_act=None))
    key = SEC, 1, 1
    bus = object()
    ctx = NS(now=3*SEC, count=0)

    def deferred(seconds):
        assert seconds == 0.024
        ctx.now += 24_000_000
        log.append("delay.24")

    def snapshot(*_):
        ctx.count += 1
        if mode in ("again", "again_twice") and (ctx.count == 2 or mode == "again_twice" and ctx.count == 3):
            raise BlockingIOError(errno.EAGAIN, "deferred")
        if mode == "fault" and ctx.count == 2:
            raise OSError("unavailable")
        return event

    class LocalSlot2:
        def poll(self, *_):
            log.append("passive")

    class Card:
        def __init__(self, selection):
            assert selection == ",".join(map(str, key))
            self.contact = None
            self.spent = self.closed = False
            self.bus = bus
            self.last = event
            self.objects = True
            self.dormant = None
            log.append("create")

        def poll(self, *_):
            log.append("settings")
            if mode == "closed":
                self.objects = False
            elif mode == "lost":
                self.last = None
            elif mode == "callback":
                raise RuntimeError()

        def withdraw(self):
            assert self.interrupted and self.closed and self.contact is self.ready_key is self.mode is self.dormant is None
            log.append("withdraw")

    follows, = (n for n in tree if isinstance(n, ast.FunctionDef) and n.name == "slot2_follows")
    oracle = defs([follows, *[method("AutomaticSecond", n) for n in ("advance", "detach", "poll")]],
                  dict(LocalSlot2=LocalSlot2, AutomaticCard=object, GLib=NS(Error=RuntimeError),
                       time=NS(sleep=deferred)))
    probe = NS(generation_of=lambda _: 1, witness=lambda _: key, crosscheck=snapshot)
    prof = NS(reset=lambda: log.append("detach"), track=lambda *_: log.append("track"),
              interrupt_registration=lambda: log.append("interrupt"))
    obj = NS(probe=probe, owner=NS(bus=bus, owns_bus_name=True), elapsed=lambda: ctx.now,
             clock=lambda: ctx.now, flight=None, line=None, candidate=key, quiet=SEC, wake=0,
             fence=None, line_type=Card, last=event, profile=prof, quiet_ns=2*SEC, max_age=8*SEC,
             awake=lambda: True, idle=lambda: ctx.now < 17*SEC or mode != "contact", port=lambda _: True)
    obj.detach = lambda: oracle.detach(obj)
    obj.advance = lambda *args: oracle.advance(obj, *args)
    assert oracle.poll(obj, bus, {}) is None
    ctx.now = 17*SEC
    old = obj.line
    if mode == "contact":
        old.contact = object()
    if mode == "bus":
        obj.owner.owns_bus_name = False
    assert oracle.poll(obj, bus, {}) is None
    if obj.line is None:
        assert old.bus is None and obj.candidate is obj.quiet is obj.wake is None
    print("repeat", mode, ",".join(log)+f"|{int(obj.line is not None)}|none", sep="\t")


for mode in ("ready", "again", "again_twice", "closed", "lost", "contact", "bus", "fault", "callback"):
    repeated_poll(mode)
