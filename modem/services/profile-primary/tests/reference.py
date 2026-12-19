"""Extract the original pure decisions with isolated, memory-only MM ports."""
import ast
import itertools
import os
from pathlib import Path
import runpy
import sys
import tempfile
from types import SimpleNamespace as NS


BASE = Path.cwd().parent / "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1"
SOURCE = BASE / "a22x-modemd.py"
TREE = ast.parse(SOURCE.read_bytes(), str(SOURCE)).body
NANO = 10**9


def method(class_name, name):
    cls, = (n for n in TREE if isinstance(n, ast.ClassDef) and n.name == class_name)
    fn, = (n for n in cls.body if isinstance(n, ast.FunctionDef) and n.name == name)
    return fn


def extract(nodes, scope):
    module = ast.Module(body=nodes, type_ignores=[])
    exec(compile(ast.fix_missing_locations(module), str(SOURCE), "exec"), scope)
    return NS(**scope)


def primary(root):
    # Reuse the isolated loader of the same unmodified local APN oracle.
    api, _ = runpy.run_path("../profile-service/tests/reference.py")["load"](root)
    ctx = NS()

    class Sink:
        def __enter__(self):
            return self

        def __exit__(self, *_):
            pass

        def write(self, text):
            ctx.output = text
            if not ctx.ok:
                raise OSError()
            return len(text)

    def opened(path, mode):
        assert path == "ctl" and mode == "w"
        return Sink()

    def read(path):
        if path == "override":
            raise FileNotFoundError()
        return {"ctl": ctx.ctl, "state": ctx.state, "sim": "SIM1 READY"}[path]

    def submit(request):
        body = bytes.fromhex(request.split()[1])[-320:]
        assert len(body) == 320 and body[:2] == bytes((1, 1))
        ctx.output = body.hex()

    props = {0: {".Modem.Modem3gpp.Ussd": {"State": NS(unpack=lambda: 1 if ctx.block != 13 else 2)},
                 ".Modem": {"CurrentModes": NS(unpack=lambda: (8 if ctx.block != 14 else 0, 0))}}}
    wanted, = (n for n in TREE if isinstance(n, ast.FunctionDef) and n.name == "apn_wanted")
    scope = dict(apn_auto=api.apn_auto, initial_profile=api.initial_profile, APN_TYPES=api.APN_TYPES,
                 print=lambda *_a, **_kw: None, APN_FILE="override", APN_CTL="ctl",
                 SIM_STATUS="sim", STATE="state", RADIO_OFF=2, SWITCH=3, I="", MODEM=0,
                 PROPS=props, SIPC_2G={1, 2, 3}, _read_text=read, open=opened,
                 time=NS(monotonic_ns=lambda: ctx.now, monotonic=lambda: ctx.now/NANO),
                 os=NS(path=NS(exists=lambda p: p == ctx.block, lexists=lambda _: False)))
    f = extract([wanted, method("Modemd", "apn_sync"), method("Modemd", "initial_check")], scope)
    old = "type=0x02 apn=old.test user_len=0 pass_len=0 pending=0 auth=0x00 reopen=0 set=8"
    new = "type=0x06 apn=data.test user_len=0 pass_len=0 pending=0 auth=0x00 reopen=0 set=9"
    state = "t_first=1000 state=2 act=3 registered=12 pdn=5 blocked=0 stop=0 finished=0 error=0 sms_bad=0 sms_seen=1 sms_acked=1"
    ctx.index = None

    def case(index=0, session=False, ok=True, start=old, follow=new, clock=17*NANO,
             block=0, report=state, reopen=None):
        if ctx.index != index:
            ctx.index = index
            data = [b'{"data_profiles_v1":{"00101":["ipv4v6","Data.test"]}}',
                    b'{"data_profiles_v1":{"00101":["ipv6","Test.invalid"]}}',
                    b'{"data_profiles_v1":{"00101":null}}', b'{}',
                    b'{"data_profiles_v1":{"00101":["ip","Test.invalid"]}}'][index]
            (root/"index").write_bytes(data)
            api._data_profiles.cache_clear()
        ctx.output, ctx.now, ctx.ok, ctx.ctl = "", 2*NANO, ok, start
        ctx.block, ctx.state = block, report
        obj = NS(home="00101", sim_prev="READY", imsi_received=True, initial_pending=None,
                 session=session, apn_written=None, apn_at=-1e9, command=submit,
                 owns_bus_name=block != 1, call_current=lambda: block == 4,
                 ims_owns_voice=lambda: block == 5, ims_registered=block == 6,
                 ims_stopping=block == 7, voice=block == 8, outbox=block == 9,
                 mms=NS(context=0 if block == 10 else None), ussd_inv=0 if block == 11 else None,
                 ussi_id=0 if block == 12 else None)
        obj.initial_check = lambda want, cur: f.initial_check(obj, want, cur)
        f.apn_sync(obj)
        prior = (ctx.output, int(obj.initial_pending is not None))
        ctx.output, ctx.now, ctx.ctl = "", clock, follow
        obj.session = reopen if reopen is not None else session
        f.apn_sync(obj)
        print("P", index, int(session), int(ok), start, follow, clock, block, report,
              int(obj.session), *prior, ctx.output, int(obj.initial_pending is not None), sep="\t")

    for args in itertools.product(range(5), (False, True), (False, True),
                                  (old, old+" epoch=1", old.replace("set=8", "set=4294967295"),
                                   old.replace("set=8", "set=0008"), old.replace("set=8", "set=-1"),
                                   old.replace("pending=0", "pending=1"), new), (new, old)):
        case(*args)
    for act, reg, mask, block, t in itertools.product((1, 2, 3, 33, 99), (1, 2, 6), (0, 8, 12),
                                                      (0, 1, 7), (17*NANO-1, 17*NANO)):
        report = state.replace("act=3", f"act={act}").replace("state=2", f"state={reg}").replace("registered=12", f"registered={mask}")
        case(report=report, block=block, clock=t)
    for block in range(15):
        case(block=block)
    for key in ("blocked", "stop", "finished", "error", "sms_bad"):
        case(report=state.replace(key+"=0", key+"=1"))
    for source, change in (("pdn=5", "pdn=0"), ("sms_seen=1", "sms_seen=3"), ("t_first=1000", "t_first=0")):
        case(report=state.replace(source, change))
    for source, change in (("auth=0x00", "auth=0x01"), ("pending=0", "pending=1"),
                           ("type=0x06", "type=6"), ("set=9", "set=09"), ("set=9", "set=10"),
                           ("user_len=0", "user_len=1"), ("pass_len=0", "pass_len=2"), ("reopen=0", "reopen=1")):
        case(follow=new.replace(source, change))
    for clock, reopen in itertools.product((62*NANO-1, 62*NANO), (False, True)):
        case(follow=old, clock=clock, reopen=reopen)


def initial():
    class Base:
        def initial(self, data):
            pass

    cls = ast.ClassDef(name="AutomaticCard", bases=[ast.Name(id="Base", ctx=ast.Load())],
                       keywords=[], body=[method("AutomaticCard", "initial")],
                       decorator_list=[], type_params=[])
    api = extract([cls], dict(Base=Base))
    for mask in range(1 << 10):
        yes = lambda n: bool(mask & (1 << n))
        line = api.AutomaticCard()
        line.dormant = None
        line.clock = lambda: NANO
        line.closed, line.active_query = yes(7), yes(8)
        line.mode = 2 if yes(9) else 0
        line.last = NS(sample=NS(status="READY"), cs_event=int(yes(6)), ps_event=0)
        line.domains = NS(current=lambda _: not yes(3), cs=(1, 0 if yes(4) else 255),
                          ps=(1, 0 if yes(5) else 255))
        line.initial(dict(op=2 if yes(0) else 1, enabled=2 if yes(1) else 0, fenced=yes(2)))
        print("I", mask, int(line.dormant is not None), sep="\t")


def advance():
    event = NS(run_ns=NANO, boundary=1, card_event=1, cs_event=0, ps_event=0,
               sample=NS(status="READY", epoch=1, events=1, cs=None, ps=None, cs_act=None, ps_act=None))
    key = (NANO, 1, 1)
    bus = object()
    ctx = NS()

    class LocalSlot2:
        def poll(self, *_):
            ctx.poll = "Passive"

    class Card:
        def __init__(self, _selection):
            self.contact = None
            self.spent = self.closed = False
            self.bus = bus
            self.last = event
            self.objects = True
            self.dormant = (event, ctx.at) if ctx.dormant else None
            ctx.created = True

        def poll(self, *_):
            ctx.poll = "Settings"

    def detach():
        obj.candidate = obj.quiet = obj.wake = obj.line = None
        ctx.detach = True

    def track(*_):
        ctx.track = True

    def interrupt():
        ctx.interrupted = True

    def enable(line, *_):
        line.dormant = None

    follows, = (n for n in TREE if isinstance(n, ast.FunctionDef) and n.name == "slot2_follows")
    oracle = extract([follows, method("AutomaticSecond", "advance")],
                     dict(LocalSlot2=LocalSlot2, AutomaticCard=object))
    for now, delta, mask in itertools.product((3*NANO-1, 3*NANO, 17*NANO-1, 17*NANO),
                                              (0, 99_999_999, 100_000_000), range(32)):
        ctx.poll, ctx.created, ctx.track = "Wait", False, False
        ctx.interrupted, ctx.detach = False, False
        ctx.dormant, ctx.at = bool(mask & 4), NANO
        probe = NS(generation_of=lambda _: 1, witness=lambda _: key, crosscheck=lambda _: event)
        obj = NS(probe=probe, owner=NS(bus=bus, owns_bus_name=True), elapsed=lambda: now+delta,
                 clock=lambda: now, flight=(True,) if mask & 8 else None, line=None,
                 candidate=key, quiet=NANO, wake=0, fence=None, line_type=Card, last=event,
                 profile=NS(track=track, interrupt_registration=interrupt), quiet_ns=2*NANO,
                 max_age=8*NANO, awake=lambda: not mask & 16, idle=lambda: not mask & 1,
                 port=lambda _: not mask & 2, enable=enable, detach=detach)
        oracle.advance(obj, bus, {})
        flags = [ctx.created, ctx.detach, ctx.interrupted or ctx.detach, ctx.track,
                 bool(ctx.created and ctx.dormant and obj.line.dormant is None)]
        print("A", now, delta, mask, ctx.poll, *map(int, flags), sep="\t")


if __name__ == "__main__":
    assert sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
    with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as scratch:
        primary(Path(scratch))
        initial()
        advance()
