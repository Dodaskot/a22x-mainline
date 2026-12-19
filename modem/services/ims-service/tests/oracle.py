"""Generate offline Service traces using the original methods for each SIM.

The source modules are never imported. Only declarations selected by AST are
compiled. All file, radio, time, command, media and descriptor APIs visible
to the service are local test values. The supplied paths contain source only.
"""
import ast
import builtins
from collections import Counter
import itertools
import math
from pathlib import Path
import re
import sys
from types import SimpleNamespace as Record

ROOT = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
METHODS = {"step", "lost", "upkeep"}
BASE = (("p", "q"), "x")
NETWORK = {"t": BASE, "f": BASE, "b": (("p", "z"), "x"), "c": (("p",), "y"), "m": None}
COMMANDS = {"d": ("call", "@7 555"), "q": ("quit", ""), "e": ("multi", "enable"),
            "h": ("hangup", ""), "a": ("answer", ""), "w": ("busy", ""),
            "x": ("garbage", ""), "u": ("ussi", "start a 0000000000000001")}
CODES = {"INVITE", "ACK", "BYE", "CANCEL", "UPDATE", "PRACK", "MESSAGE",
         "NOTIFY", "NOTIFYREG", "OPTIONS", "OTHER", "SIP/2.0"}
COUNTS = Counter()


def load(path):
    tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    names = {"Service", "Commands", "Stop", "SessionLost", "RegistrationMarker",
             "refresh_delay", "outgoing_command"}
    nodes = [n for n in tree.body if isinstance(n, (ast.ClassDef, ast.FunctionDef)) and n.name in names]
    assert {n.name for n in nodes} == names
    const = {"EXPIRES", "NOTIFY_TRANSACTION_LIFE", "RETRY", "CS_RETURN_GRACE", "READY_RADIO_RECHECK", "CHECK"}
    env = {n.targets[0].id: ast.literal_eval(n.value) for n in tree.body
           if isinstance(n, ast.Assign) and isinstance(n.targets[0], ast.Name) and n.targets[0].id in const}
    assert set(env) == const
    def simulated_import(name, *args):
        assert name == "traceback"
        return Record(extract_tb=lambda _: [])
    env.update(math=math, re=re, __builtins__={**vars(builtins), "__import__": simulated_import})
    exec(compile(ast.Module(nodes, type_ignores=[]), str(path), "exec"), env)
    statements = {}
    service = next(n for n in nodes if n.name == "Service")
    for fn in service.body:
        if isinstance(fn, ast.FunctionDef) and fn.name in METHODS:
            statements[fn.name] = {node.lineno for node in ast.walk(fn) if isinstance(node, ast.stmt)
                                   and node is not fn and not (isinstance(node, ast.Expr)
                                   and isinstance(node.value, ast.Constant))}
    return env, statements


class Exchange:
    pcscf = "p"
    refresh_exchange = None
    esp = Record(out=2)

    def __init__(self, case):
        self.case = case
        self.refresh_exchange = None

    def stop_refresh(self):
        self.refresh_exchange = None

    cancel_refresh = stop_refresh

    def read_sockets(self):
        return [2, 4]

    def read_timeout(self, timeout):
        return min(timeout, 2) if self.refresh_exchange else timeout

    def has_pending(self):
        return self.case.source == "pending"

    def start_refresh(self, requested, until):
        assert requested == 7200 and until > self.case.now
        self.refresh_exchange = True
        self.case.trace.append("refresh")

    def poll_refresh(self):
        result, self.case.refresh = self.case.refresh, None
        if result is not None:
            self.refresh_exchange = None
            if result == 0:
                raise ValueError()
            return result
        return None

    def deregister(self):
        self.case.trace.append("withdraw")
        if self.case.mode == "deregister-error":
            raise ValueError()
        return self.case.mode != "refused"


class Dialogs:
    def __init__(self, service):
        self.s = service

    def reset(self, withdraw=False):
        pass

    def timeout(self, timeout):
        return timeout

    def control(self, in_call=False):
        if self.s.cmds.take("ussi"):
            self.s.case.trace.append("lost" if not self.s.registered else ("busy" if in_call else "ussi"))

    def read(self, channel, timeout):
        c = self.s.case
        if c.method == "read-error":
            raise ValueError()
        if c.method == "read-lost":
            c.set_network("f")
            raise c.env["SessionLost"]()
        if c.method == "NONE":
            return None
        return c.method.removesuffix("REG") + " test"


class Wake:
    fd = 3
    due = None
    waiting_for_radio = False

    def __init__(self, case):
        self.case = case

    def release(self):
        self.waiting_for_radio = False

    def hold(self, for_radio=False):
        if for_radio and not self.waiting_for_radio:
            self.case.trace.append("radio")
        self.waiting_for_radio = for_radio

    def plan(self, at):
        self.due = at

    def consume(self):
        self.due = None


def missing(*args):
    raise FileNotFoundError()


class Case:
    def __init__(self, env, life, mode):
        self.env = env
        self.mode = mode
        self.now = 0
        self.network = "t"
        self.refresh = None
        self.trace = []
        self.source, self.method = "empty", "NONE"
        self.stopped = False
        env.update(elapsed=lambda: self.now, on_lte=self.lte,
                   ims_session=lambda: NETWORK[self.network], log=lambda *_: None,
                   select=Record(select=self.select), say=self.say, UssiDialogs=Dialogs,
                   time=Record(monotonic=lambda: self.now, sleep=lambda _: None),
                   co=Record(modem=self.modem), open=missing, MARK="unused",
                   os=Record(path=Record(exists=lambda _: False)),
                   idle_observation=lambda *_: None,
                   I_=Record(subscription_packet=lambda _: self.method == "NOTIFYREG"))
        self.s = s = env["Service"]()
        s.case = self
        s.marker.write = self.write
        s.cmds.poll = self.poll
        s.reply = lambda _, code, *args: self.trace.append(str(code))
        s.incoming = lambda _: self.trace.append("incoming")
        s.outgoing = self.outgoing
        s.register = self.register
        s.set_lifetime = self.set_lifetime
        s.close_ims = lambda _: self.trace.append("close")
        s.renewal_wake = Wake(self) if mode != "no-wake" else None
        if life:
            s.ims = Exchange(self)
            s.session = BASE
            s.registered = True
            s.checked = 0
            self.set_lifetime(life)
            s.subscription = Record(deadline=400, tick=lambda _: None)
        if mode == "legacy" and life:
            s.ims = Record(esp=Record(out=2), deregister=lambda: True)
        if mode == "select-stale":
            s.ready_since = (0, (2,))
        if mode == "no-fds":
            s.cmds.closed = True
            self.network = "f"

    def set_lifetime(self, life):
        self.s.marker.confirmed(life)
        self.s.valid_until = self.now + life
        self.s.refresh_at = self.now + self.env["refresh_delay"](life)
        return life

    def write(self, value):
        if self.mode == "marker-error" and value == 0:
            raise OSError()

    def register(self):
        self.trace.append("initial")
        self.s.session = NETWORK[self.network]
        self.s.ims = Exchange(self)
        self.s.marker.begin()
        if self.mode == "register-error":
            raise ValueError()

    def modem(self, *args):
        if self.mode == "cp-error":
            raise OSError()
        return self.mode != "cp-refused"

    def lte(self):
        if self.mode == "radio-error":
            raise OSError()
        return self.network != "f"

    def set_network(self, network):
        if self.network != network:
            # Explicit new observations invalidate the cached sample in MM.
            self.s.checked = -1e9
            self.network = network

    def outgoing(self, _):
        self.trace.append("call")
        if self.mode == "reader-handoff":
            # The outgoing callback owns subsequent reads of other dialogs.
            assert self.method == "OPTIONS"
            self.s.idle_request(self.method + " test")
        if self.mode == "call-lost":
            self.set_network("f")
            raise self.env["SessionLost"]()
        if self.mode == "call-error":
            raise ValueError()

    def say(self, value):
        if value == "multi ready":
            self.trace.append("multi")
        elif value.startswith("unregistered "):
            self.trace.append(value.split()[1])
        elif value.endswith("fallback not-registered"):
            self.trace.append("fallback")

    def poll(self, timeout):
        if timeout:
            assert timeout == 0.1
            self.trace.append("wait")

    def select(self, fds, _w, _e, timeout):
        if self.source == "select-error":
            raise OSError()
        if self.mode == "select-stale":
            assert timeout == 0
        ready = {"socket": {2}, "coalesced": {2, 3}, "wake": {3},
                 "empty": set(), "pending": set(), "control": {0}, "other": {4}}[self.source]
        return [fd for fd in fds if fd in ready], [], []

    def step(self, args):
        command, self.method, self.source = args.split(":")
        self.s.cmds.queue = [COMMANDS[k] for k in command if k != "-"]
        try:
            self.s.step()
        except self.env["Stop"]:
            self.trace.append("quit")
            self.stopped = True
            self.s.deregister()

    def run(self, operations):
        for op in operations.split(","):
            if op.startswith("t"):
                self.now = int(op[1:])
            elif op.startswith("n"):
                self.set_network(op[1:])
            elif op.startswith("s"):
                self.step(op[1:])
            elif op.startswith("l"):
                self.s.binding_removed(op[1:])
            elif op == "u":
                self.s.upkeep()
            elif op == "e":
                self.s.lost("error")
            elif op == "d":
                self.stopped = True
                self.s.deregister()
            elif op == "g":
                self.s.registered = True
                self.set_lifetime(600)
            elif op == "o":
                self.refresh = 600
                self.s.upkeep()
            elif op == "r":
                self.refresh = 0
                self.s.upkeep()
            else:
                raise AssertionError(op)
        bound = lambda b: "?" if math.isinf(b) else str(int(b))
        state = (int(self.s.registered), int(self.s.usable()), int(self.stopped),
                 self.s.binding_loss or "-", bound(self.s.marker.prior), bound(self.s.marker.current))
        return ",".join(self.trace) + "/" + ",".join(map(str, state))


def cases():
    for active, lte, cmd in itertools.product((0, 600), ("t", "f"), ("-", "d", "x", "h", "a", "w", "e", "u", "q")):
        yield "step", active, "ok", f"n{lte},s{cmd}:OPTIONS:pending"
    for cmds in ("edqu", "edu", "equ", "dq", "eq", "du"):
        for letters in itertools.permutations(cmds):
            for network in ("t", "f"):
                yield "step", 600, "ok", f"n{network},s{''.join(letters)}:INVITE:coalesced"
    for method, source, network in itertools.product(sorted(CODES | {"NONE"}), (
            "empty", "socket", "coalesced", "control", "pending", "wake", "other"), ("t", "f")):
        yield "step", 600, "ok", f"n{network},s-:{method}:{source}"
    for source in ("socket", "pending", "coalesced"):
        yield "step", 600, "ok", f"nf,s-:OPTIONS:{source},t1,nt,s-:OPTIONS:{source}"
        yield "step", 600, "ok", f"s-:read-error:{source}"
        yield "step", 600, "ok", f"s-:read-lost:{source}"
    for mode in ("no-wake", "legacy", "select-stale", "call-lost", "call-error"):
        yield "step", 600, mode, "sd:INVITE:pending" if mode.startswith("call") else "s-:OPTIONS:socket"
    yield "step", 0, "no-fds", "s-:NONE:empty"
    yield "step", 600, "ok", "s-:NONE:select-error"
    yield "step", 600, "ok", "t60,u,s-:OPTIONS:socket"
    yield "step", 600, "ok", "t60,nf,s-:INVITE:pending"
    yield "step", 600, "ok", "nf,s-:NONE:socket,s-:NONE:empty"
    for kind in ("rejected", "unregistered", "deactivated"):
        yield "step", 600, "ok", f"l{kind},s-:INVITE:pending"
        yield "step", 600, "ok", f"l{kind},s-:OPTIONS:socket"
    for mode, reason, network in itertools.product(("ok", "refused", "deregister-error", "marker-error",
            "cp-error", "cp-refused", "no-wake"), ("d", "e"), ("t", "f", "b", "c", "m")):
        yield "lost", 600, mode, f"n{network},{reason}"
    yield "lost", 600, "radio-error", "e"
    yield "lost", 600, "ok", "ldeactivated,e"
    yield "lost", 600, "ok", "t60,u,e"
    yield "lost", 600, "refused", "e,t29,u,t30,u"
    yield "lost", 0, "register-error", "u,t29,u,t30,u,t89,u,t90,u"
    for life in (2, 60, 120, 122, 600, 660, 720, 1200, 3600, 7200):
        due = int(min(life / 2, max(60, life - 600)))
        for when in (0, max(0, due-1), due, life-1, life, life+1):
            for network in ("t", "c", "b", "m", "f"):
                yield "upkeep", life, "ok", f"t{when},n{network},u"
        for end in ("r", "o", "u", "e", "d"):
            yield "upkeep", life, "ok", f"t{due},u,{end}"
    for network in NETWORK:
        for t in (0, 4, 5, 6):
            yield "upkeep", 0, "ok", f"n{network},t{t},u"
    yield "upkeep", 0, "ok", "nf,u,t1,u,t6,u"
    for when in (1, 44, 45, 46, 60):
        for network in NETWORK:
            yield "upkeep", 600, "ok", f"nf,u,t{when},n{network},u"
    for kind in ("rejected", "unregistered", "deactivated"):
        for when, network in itertools.product((0, 1, 31, 32, 33, 1801), NETWORK):
            yield "upkeep", 600, "ok", f"l{kind},t{when},n{network},u"
    yield "upkeep", 600, "ok", "ldeactivated,nf,u,nt,u,g,ldeactivated,nf,u,nt,t29,u,t30,u"
    for mode in ("marker-error", "ok"):
        yield "upkeep", 600, mode, "t60,u,r"
    for op in ("u", "s-:NONE:empty", "s-:NONE:wake"):
        yield "upkeep", 600, "ok", "t30,nf,u,t60," + op
    # Cover guarded exceptional paths without running a platform dependency.
    yield "step", 600, "upkeep-error", "s-:NONE:wake"
    yield "step", 600, "ok", "shd:NONE:pending"
    yield "step", 600, "ok", "nf,s-:NONE:socket,nt,s-:OPTIONS:socket"


PROCESSES = {
    "priority": (600, "sed:OPTIONS:socket,d"),
    "quit": (600, "sq:OPTIONS:pending"),
    "radio": (600, "nf,s-:OPTIONS:socket,nt,s-:OPTIONS:socket,d"),
    "removed": (600, "lrejected,s-:INVITE:pending,d"),
    "offline": (600, "nf,e"),
    "error": (600, "e"),
    "refresh": (10, "t5,u,o,d"),
    "changed": (600, "nm,u"),
}


def subscription_gap(env):
    for age in (0, 10.25):
        case = Case(env, 600, "ok")
        calls = []
        case.s.subscription.tick = calls.append
        case.s.subscription.deadline = age + .5
        case.now = age
        if age:
            assert case.s.checked == 0 and env["CHECK"] == 10
            case.network = "f"
        else:
            case.set_network("f")
        case.s.upkeep()
        case.now += 1.5
        case.s.upkeep()
        assert case.s.registered and not case.s.usable() and not calls
        case.network = "t"
        case.s.upkeep()
        assert case.s.registered and case.s.usable() and calls == [case.now]


def main():
    rows = []
    for slot in (1, 2):
        source = ROOT / ("a22x-volte" + ("2" if slot == 2 else "")) / "a22x_ims.py"
        env, statements = load(source)
        subscription_gap(env)
        print(f"SIM{slot} subscription gap at 0 and 10.25 s: pause, resume PASS")
        traced = {getattr(env["Service"], name).__code__: set() for name in METHODS}

        def trace(frame, event, arg):
            if frame.f_code not in traced:
                return None
            if event == "line":
                traced[frame.f_code].add(frame.f_lineno)
            return trace

        sys.settrace(trace)
        try:
            for kind, life, mode, ops in cases():
                case = Case(env, life, mode)
                if mode == "upkeep-error":
                    case.s.marker.expire_prior = lambda: missing()
                expected = case.run(ops)
                rows.append(f"{slot}|{kind}|{life}|{mode}|{ops}|{expected}")
                COUNTS[slot, kind] += 1
            for name, (life, ops) in PROCESSES.items():
                case = Case(env, life, "reader-handoff" if name == "priority" else "ok")
                case.run(ops)
                events = sorted(v for v in case.trace if v not in {"close", "quit"})
                rows.append(f"{slot}|process|{life}|{name}|{ops}|{','.join(events)}")
                COUNTS[slot, "process"] += 1
        finally:
            sys.settrace(None)
        for code, hits in sorted(traced.items(), key=lambda item: item[0].co_name):
            target = statements[code.co_name]
            missed = target - hits
            print(f"SIM{slot} Service.{code.co_name} statements {len(target)-len(missed)}/{len(target)} missing {sorted(missed)}")
            assert not missed, (slot, code.co_name, sorted(missed))
    Path(sys.argv[1]).write_text("\n".join(rows) + "\n", encoding="ascii")
    print("Synthetic records", len(rows), sorted(COUNTS.items()))


if __name__ == "__main__":
    main()
