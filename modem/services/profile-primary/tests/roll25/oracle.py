"""Execute pinned methods with inert ports. Never import or start the modem daemon."""
import ast
import errno
import hashlib
from itertools import product
import json
from pathlib import Path
import sys
from types import SimpleNamespace as NS

assert __debug__ and sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
raw = Path(sys.argv[1]).read_bytes()
assert hashlib.sha256(raw).hexdigest() == "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"
tree = ast.parse(raw).body
SEC = 10**9
RUN = 10**6
NOW = 4 * SEC
HOME = "00101"


def extract(cls, names, env, extra=()):
    parent, = (c for c in tree if isinstance(c, ast.ClassDef) and c.name == cls)
    funcs = [n for n in parent.body if isinstance(n, ast.FunctionDef) and n.name in names]
    assert len(funcs) == len(names)
    exec(compile(ast.Module([*extra, *funcs], type_ignores=[]), "<reference>", "exec"), env)
    return type(cls, (), {n: env[n] for n in names})


def emit(group, key, state, detail):
    print(group, key, state, json.dumps(detail, sort_keys=True, separators=(",", ":")), sep="\t")


def flags(*args):
    return "".join(str(int(v)) for v in args)


labels, = (x for x in tree if isinstance(x, ast.Assign) and getattr(x.targets[0], "id", None) == "_CARD_LABELS")


class Value:
    def __init__(self, _sig, value):
        self.value = value

    def unpack(self):
        return self.value

    def equal(self, other):
        return self.value == other.value


def case():
    c = NS(log=[], now=NOW, status="READY", export_fail=False, mode=30, radio_off=False,
           lock=1, floor=10, rows=[], command_fail=False, malformed=False)

    def update(_path, _iface, kind, value):
        if kind == "PropertiesChanged":
            iface, fields, _ = value.unpack()
            c.log.append("props:" + iface + ":" + ",".join(fields))
        else:
            c.log.append(kind)

    def status(_):
        c.log.append("read")
        if c.malformed:
            raise OSError()
        return "SIM1 " + c.status

    def rows(*_a, **_kw):
        c.log.append("drain")
        if c.rows is None:
            raise OSError()
        return c.rows

    def command(_):
        c.log.append("restart" if c.status != "READY" or c.insertion else "begin")
        if c.command_fail:
            raise OSError()

    def export(path, interface, _xml):
        c.log.append("export:" + path + ":" + interface)
        if c.export_fail is True or c.export_fail == path:
            raise RuntimeError()
        return path + ":" + interface

    def head():
        c.log.append("inspect")
        if c.floor is None:
            raise OSError()
        return c.floor

    def read_mode():
        c.log.append("mode_read")
        if c.mode is None:
            raise OSError()
        return str(c.mode)

    def set_modes(mode, save):
        assert save is False
        c.log.append("mode:" + str(mode))
        if c.mode_fail:
            raise RuntimeError()

    c.insertion = c.mode_fail = False
    env = dict(SIM_STATUS="status", SIM="s", MODEM="m", MODEM2="m2", ROOT="root",
               MM_MODEM="m", MM_SIM="i.Sim", BEARER="b", I="i", SEC=object(),
               _read_text=status, CB_PROFILE_MODE="local-v1", RADIO_OFF=None,
               os=NS(path=NS(exists=lambda _: c.radio_off)),
               time=NS(monotonic=lambda: c.now / SEC, monotonic_ns=lambda: c.now,
                       clock_gettime_ns=lambda _: c.now, CLOCK_BOOTTIME=None),
               print=lambda *_a, **_kw: None, _new_events=rows, V=Value,
               imsi_answer=lambda token: token, home_plmn=lambda _: HOME, operator=lambda _: "",
               PROPS={"m": {"m": {"Sim": Value("o", "s"), "SimSlots": Value("ao", ["s"])}},
                      "s": {"i.Sim": {"Active": Value("b", True), "Imsi": Value("s", ""),
                                        "OperatorIdentifier": Value("s", ""), "OperatorName": Value("s", "")}}},
               XML={"i.Sim": "", "i.Bearer": "", "m": ""}, MODE_FILE=NS(read_text=read_mode),
               GLib=NS(Error=RuntimeError, timeout_add=lambda ms, _: c.log.append("timer:" + str(ms))))
    methods = ["sim_identity", "sync_primary_sim", "update", "set_present", "sim_call"]
    driver = extract("Modemd", methods, env, [labels])()
    c.d, c.env = driver, env
    d = driver
    d.sim_id, d.present, d.modes_done = "s:i.Sim", True, False
    d.ids = ["b:i.Bearer", "m:m"]
    d.primary_missing = d.cb_done = d.imsi_received = d.unlocking = False
    d.imsi_seq = d.home = d._data_removed_ms = d.ussd_inv = None
    d.imsi_high = d.sim1_gen = 0
    d.imsi_at = -1e9
    d.centre = d.persim = object()
    d.initial_pending = d.cb_pending = d.cb_seq = d.apn_written = object()
    d.apn_at, d.volte_can_fallback = 0, True
    d.cb_pages, d.cb_seen = [None], [None]
    d.sim_lock = lambda: c.lock
    d.export, d.emit, d.command, d._sec_head = export, update, command, head
    d.ussi_reset = lambda: c.log.append("reset")
    d.radio_back_on = lambda: None
    d._nm_forget = lambda: c.log.append("forget")
    d._withdraw_internet = lambda: c.log.append("withdraw")
    d.bus = NS(unregister_object=lambda name: c.log.append("unexport:" + name))
    d.set_modes = set_modes
    d.mms = NS(reset=lambda: c.log.append("mms"))
    d.data2 = NS(withdraw=lambda: c.log.append("secondary"))
    d._first_alias_until = 5
    d.outbox, d.cs_closing, d.calls = [], set(), []
    d.multi_paths = d.multi_draining = False
    d.audio = lambda: c.log.append("audio")
    d.authority = NS(withdraw=lambda slot: c.log.append("authority:" + str(slot)))
    d.sms_abort_queue = lambda why: c.log.append("outbox:" + why)
    d.ims_send = lambda _: c.log.append("drop")
    d.multi_finish = lambda: c.log.append("multi-finish")
    d.volte_hangup = lambda: c.log.append("hangup")
    d.call_state = lambda path, state, why: c.log.append(f"terminate:{path}:{state}:{why}")
    d.TERMINATED = 7
    return c


def watch(c):
    # Observe the actual assignments without replacing the reference method.
    d = c.d
    class Watch(type(d)):
        def __setattr__(self, field, value):
            if field == "present":
                c.log.append("up" if value else "down")
            elif field == "_first_alias_until" and value is None:
                c.log.append("alias")
            elif field == "volte_path" and value is None:
                c.log.append("clear-volte")
            super().__setattr__(field, value)
    class Closing(set):
        def clear(self):
            assert d.cs_query is None and d.cs_action is None and not d.cs_recheck
            c.log.append("clear-cs")
            super().clear()
    d.__class__ = Watch
    d.cs_closing = Closing([1])


def published(c):
    # Mode-file reading is the inert input port for State::set_present.
    return ",".join(x for x in c.log if x != "mode_read")


def presence():
    for mode, sequence in product([2, 6, 14, 30, None, "invalid", "refused"], range(32)):
        c = case()
        d = c.d
        c.mode, c.mode_fail = (14, True) if mode == "refused" else (mode, False)
        d.present, d.sim_id, d.ids = False, None, []
        watch(c)
        trace, details = [], []
        for i in range(5):
            c.log.clear()
            requested = bool(sequence & (1 << i))
            d.outbox = [None] if d.present else []
            d.multi_paths = d.present
            d.calls = ["live", "done"] if d.present else []
            d.volte_path, d.voice_attempts = "live", {}
            for name, state in [("live", 4), ("done", 7)]:
                c.env["PROPS"][name] = {"i.Call": {"State": Value("u", state)}}
            result = d.set_present(requested)
            assert result is None and d.present == requested
            mode_req = next((x[5:] for x in c.log if x.startswith("mode:")), "-")
            if "mms" in c.log:
                assert c.log[:4] == ["mms", "forget", "withdraw", "secondary"]
                assert d._first_alias_until is None
            if "InterfacesRemoved" in c.log:
                assert c.log[4:] == ["alias", "outbox:Aborted", "clear-cs", "drop", "multi-finish", "clear-volte", "hangup",
                                     "terminate:live:7:6", "audio", "down", "authority:0", "authority:1",
                                     "InterfacesRemoved", "unexport:s:i.Sim", "unexport:b:i.Bearer", "unexport:m:m"]
            if "InterfacesAdded" in c.log:
                assert c.log[-5:] == ["export:s:i.Sim", "export:b:i.Bearer", "export:m:m", "up", "InterfacesAdded"]
            trace.append(flags(d.present, "InterfacesAdded" in c.log or "InterfacesRemoved" in c.log,
                               "mms" in c.log, "audio" in c.log) + ":" + mode_req + ":" + published(c))
            details.append(dict(actions=c.log.copy(), returned=result, present=d.present,
                                sim=d.sim_id is not None, ids=len(d.ids), modes_done=d.modes_done))
        emit("presence", f"{mode}.{sequence}", "|".join(trace), details)


def tray():
    states = sorted(case().env["_CARD_LABELS"] | {"ABSENT", "LOCKED", "PB_INIT_COMPLETE", "INIT_COMPLETE", "UNKNOWN"})
    for a, b in product(states, repeat=2):
        c = case()
        d = c.d
        summary, details = [], []
        for index, name in enumerate([a, b]):
            c.log.clear()
            c.now = NOW + index * SEC
            result = d.sync_primary_sim(name)
            m = c.env["PROPS"]["m"]["m"]
            linked = m["Sim"].unpack() == "s"
            active = c.env["PROPS"]["s"]["i.Sim"]["Active"].unpack()
            assert active == linked == (d.sim_id is not None)
            assert m["SimSlots"].unpack() == [m["Sim"].unpack()]
            summary.append(flags(result, linked, "forget" in c.log, "withdraw" in c.log,
                                 "export:s:i.Sim" in c.log, "unexport:s:i.Sim" in c.log,
                                 "props:i.Sim:Active" in c.log, "props:m:Sim,SimSlots" in c.log)
                           + ":" + str(d._data_removed_ms or 0))
            details.append(dict(actions=c.log.copy(), returned=result, active=active,
                                missing=d.primary_missing, path=m["Sim"].unpack(), removed=d._data_removed_ms))
        emit("tray", f"{a}.{b}", "|".join(summary), details)
        # Re-run the same public observations through the actual caller.
        c = case()
        d = c.d
        d.sim_prev, d.imsi_received, c.radio_off, c.lock = "READY", True, True, 0
        d.command = lambda _: (_ for _ in ()).throw(AssertionError("unexpected"))
        original = d.sync_primary_sim
        def sync(name):
            c.inserted = original(name)
            return c.inserted
        d.sync_primary_sim = sync
        trace, details = [], []
        for i, name in enumerate([a,b]):
            c.now, c.status = NOW + i * SEC, name
            c.log.clear()
            result = d.sim_identity()
            linked = c.env["PROPS"]["m"]["m"]["Sim"].unpack() == "s"
            active_changed = any(x.startswith("props:i.Sim:Active") for x in c.log)
            trace.append(flags(c.inserted, linked, "forget" in c.log, "withdraw" in c.log,
                               "export:s:i.Sim" in c.log, "unexport:s:i.Sim" in c.log,
                               active_changed, "props:m:Sim,SimSlots" in c.log)
                         + ":" + str(d._data_removed_ms or 0))
            details.append(dict(actions=c.log.copy(), returned=result, inserted=c.inserted,
                                linked=linked, removed=d._data_removed_ms))
        emit("tray_owner", f"{a}.{b}", "|".join(trace), details)
    for label in ["CARD_NOT_PRESENT", "CARD_ERROR", "PIN_REQUIRED", "PUK_REQUIRED", "SIM_LOCK_REQUIRED",
                  "NO_REPORT", "INSIDE_PF_ERROR"]:
        c = case()
        d = c.d
        trace, details = [], []
        for state in ["READY", label, "READY"]:
            c.log.clear()
            result = d.sync_primary_sim(state)
            m = c.env["PROPS"]["m"]["m"]
            linked = m["Sim"].unpack() == "s" and m["SimSlots"].unpack() == ["s"]
            active = c.env["PROPS"]["s"]["i.Sim"]["Active"].unpack()
            trace.append(flags(d.present, d.sim_id is not None, active, linked))
            details.append(dict(label=state, actions=c.log.copy(), returned=result, modem=d.present,
                                active=active, linked=linked, sim=d.sim_id is not None))
        emit("visibility", label, "|".join(trace), details)
    c = case()
    d = c.d
    details, trace = [], []
    for name, fail in [("ABSENT", False), ("READY", True), ("READY", False)]:
        c.log.clear()
        c.export_fail = fail
        result = d.sync_primary_sim(name)
        trace.append(flags(result, d.sim_id is not None, "export:s:i.Sim" in c.log))
        details.append(dict(actions=c.log.copy(), returned=result))
    emit("reexport", "same_witness", "|".join(trace), details)


def invoke():
    for method, lock, busy in product(["EnablePin", "ChangePin", "SendPin", "SendPuk"], [1, 2, 4], [False, True]):
        c = case()
        c.d.unlocking, c.lock = busy, lock
        c.d.command = lambda _: (_ for _ in ()).throw(AssertionError("unexpected"))
        results = []
        inv = NS(return_dbus_error=lambda name, _text: results.append(name.rsplit(".", 1)[-1]))
        args = ("",) if method == "SendPin" else (("", False) if method == "EnablePin" else ("", ""))
        result = c.d.sim_call(method, args, inv)
        assert result is None and len(results) == 1 and not c.log
        emit("invoke", f"{method}.{lock}.{int(busy)}", results[0],
             dict(returned=result, errors=results, actions=c.log, busy=c.d.unlocking))


def identity():
    modes = ["normal", "wait", "drain_busy", "busy", "unregistered", "off", "owner_lost",
             "service_busy", "hidden", "stale", "gap", "other", "empty", "wrong_card",
             "unavailable", "rejected", "timeout", "retry_boundary", "withdraw", "read_error"]
    for mode in modes:
        c = case()
        d = c.d
        c.radio_off = mode == "off"
        c.command_fail = mode == "rejected"
        c.floor = None if mode == "unavailable" else 10
        d.ussd_inv = object() if mode == "busy" else None
        trace, details = [], []
        times = [NOW]
        if mode not in ("busy", "unregistered", "off", "owner_lost", "service_busy", "hidden", "unavailable", "rejected"):
            times += [NOW + (30 * SEC if mode == "retry_boundary" else 4_500_000_000 if mode == "timeout" else SEC)]
        if mode in ("normal", "wait", "drain_busy", "withdraw", "read_error"):
            times.append(NOW + 2 * SEC)
        for i, t in enumerate(times):
            c.log.clear()
            c.now = t
            if i == 1 and mode == "drain_busy":
                d.ussd_inv = object()
            if i and not (i == 1 and mode in ("wait", "timeout", "retry_boundary")):
                c.rows = [(12 if mode == "gap" else 11,
                           ("", "", "ipc1" if mode == "other" else "ipc0", "0a02/2"),
                           None if mode == "empty" else object())]
            if i == 1 and mode in ("wait", "timeout", "retry_boundary"):
                c.rows = [(10, ("", "", "ipc1", "other"), None)]
            if i == 1 and mode == "empty":
                c.rows = None
            if i == 2 and mode == "withdraw":
                c.status = "CARD_NOT_PRESENT"
            if i == 2 and mode == "read_error":
                c.malformed = True
            result = d.sim_identity()
            assert result is None
            actions = [item for item in c.log if item in ("inspect", "begin", "drain")]
            trace.append(",".join(actions) + ":" + flags(d.imsi_seq is not None and not d.imsi_received,
                                                         d.imsi_received, False) + ":" + (d.home or "-"))
            details.append(dict(at=t, actions=c.log.copy(), returned=result, home=d.home,
                                received=d.imsi_received, high=d.imsi_high, active=d.imsi_seq is not None,
                                initial=d.initial_pending is not None, previous=d.sim_prev,
                                generation=d.sim1_gen, fallback=d.volte_can_fallback))
        emit("identity", mode, "|".join(trace), details)


presence()
tray()
invoke()
identity()


def lifecycle():
    for label, off, failure in product(["CARD_NOT_PRESENT", "CARD_ERROR", "ABSENT"], [False, True], [False, True]):
        c = case()
        d = c.d
        d.sim_prev, d.imsi_received, d.cb_done = "READY", True, True
        d.home = HOME
        trace, details = [], []
        for step, state in enumerate([label, label, "PIN_REQUIRED"]):
            c.log.clear()
            c.status, c.now, c.lock = state, NOW + (step + 1) * SEC, 2
            c.insertion, c.command_fail, c.radio_off = step == 2, failure, off
            result = d.sim_identity()
            assert result is None
            trace.append(flags("forget" in c.log, "withdraw" in c.log, "reset" in c.log,
                               "restart" in c.log, "timer:3000" in c.log, d.imsi_received, d.home is not None))
            details.append(dict(state=state, actions=c.log.copy(), returned=result, generation=d.sim1_gen,
                                centre=d.centre is not None, fallback=d.volte_can_fallback, initial=d.initial_pending is not None,
                                cb_after=d._cb_after, cb_done=d.cb_done, pages=len(d.cb_pages), seen=len(d.cb_seen),
                                apn=d.apn_written is not None, home=d.home))
            assert d.imsi_received is False and d.home is None and d.initial_pending is None
            assert d.centre is None and not d.volte_can_fallback and d._cb_after == NOW + SEC
            assert not d.cb_done and not d.cb_pages and not d.cb_seen and d.apn_written is None
        emit("lifecycle", f"{label}.{int(off)}.{int(failure)}", "|".join(trace), details)


follows, = (n for n in tree if isinstance(n, ast.FunctionDef) and n.name == "slot2_follows")


def record(epoch=1, card=1, state="READY"):
    return NS(run_ns=SEC, boundary=epoch, card_event=card, cs_event=0, ps_event=0,
              sample=NS(status=state, epoch=epoch, events=card, cs=None, ps=None, cs_act=None, ps_act=None))


def automatic(group, key, t, drift, mask, mode):
    bus = object()
    c = NS(log=[], current=record(state="PIN_REQUIRED" if mode.startswith("unlock") else "READY"),
           t=SEC, drift=0, fault=None, count=0)

    def deferred(seconds):
        assert seconds == 0.024
        c.t += 24_000_000
        c.log.append("defer")

    def snapshot(_):
        c.count += 1
        if c.fault in ("defer", "defer_twice"):
            if c.fault == "defer":
                c.fault = None
            raise BlockingIOError(errno.EAGAIN, "deferred")
        return None if c.fault == "missing" else c.current

    def witness(ev):
        return ev.run_ns, ev.sample.epoch, ev.card_event

    class LocalSlot2:
        def poll(self, *_):
            c.log.append("passive")
            self.last = c.current

    class Card:
        def __init__(self, selection):
            self.selection = tuple(map(int, selection.split(",")))
            self.bus = bus
            self.contact = self.dormant = self.last = None
            self.spent = self.closed = False
            self.objects = not mask & 4
            c.log.append("create")

        def poll(self, *_):
            c.log.append("settings")
            self.last = None if c.fault == "lost" else c.current
            if c.fault == "objects":
                self.objects = False
            if c.fault == "stale_after":
                self.last = record(2, 2)
            if c.fault == "dormant":
                self.dormant = (c.current, c.t)
            if c.fault == "dormant_old":
                self.dormant = (c.current, c.t - 8 * SEC)

        def receivers(self, _):
            c.log.append("receivers")

        def withdraw(self):
            assert self.interrupted and self.closed
            c.log.append("withdraw")

    def enable(line, *_):
        if c.t + c.drift - line.dormant[1] < 8 * SEC and not line.closed:
            c.log.append("assess")
        line.dormant = None

    driver = extract("AutomaticSecond", ["advance", "detach"],
                     dict(LocalSlot2=LocalSlot2, AutomaticCard=Card if mode == "receivers" else object,
                          time=NS(sleep=deferred)), [follows])()
    probe = NS(generation_of=lambda _: None if c.fault == "gen" else 1, witness=witness, crosscheck=snapshot)
    profile = NS(reset=lambda: c.log.append("detach"), track=lambda *_: c.log.append("track"),
                 interrupt_registration=lambda: c.log.append("interrupt"))
    vars(driver).update(probe=probe, owner=NS(bus=bus, owns_bus_name=True), elapsed=lambda: c.t + c.drift,
                        clock=lambda: c.t, flight=None, line=None, last=None, candidate=None, quiet=None,
                        wake=None, fence=None, line_type=Card, profile=None, quiet_ns=2*SEC, max_age=8*SEC,
                        awake=lambda: not mask & 16, idle=lambda: not mask & 1 and c.fault != "contact",
                        port=lambda _: not mask & 2, enable=enable)
    # The first valid observation seeds the candidate, even in a later failure scenario.
    actual_awake = driver.awake
    driver.awake = lambda: True
    assert driver.advance(bus, {}) is None
    driver.profile = profile
    if group == "sequence":
        c.t = 3 * SEC
        assert driver.advance(bus, {}) is None and driver.line is not None
        if mode.startswith("unlock"):
            driver.line.spent = True
            c.current = record(2, 2)
        if mode == "replacement":
            c.current = record(2, 2)
        if mode == "line_bus":
            driver.line.bus = object()
        if mode == "contact":
            driver.line.contact = object()
        if mode == "regress":
            c.current.run_ns -= 1
        if mode == "receivers":
            driver.owner.data2 = object()
            driver.owner.persim = object()
    c.log.clear()
    c.fault, c.t, c.drift, c.count = mode, t, drift, 0
    driver.owner.owns_bus_name = mode != "owner"
    driver.awake = actual_awake
    driver.flight = object() if mask & 8 else None
    if mode == "closed":
        driver.fence = witness(c.current)[:2]
    selected = None if mode == "no_bus" else object() if mode == "wrong_bus" else bus
    returned = "ok"
    try:
        assert driver.advance(selected, {}) is None
    except BlockingIOError as exc:
        assert exc.errno == errno.EAGAIN
        returned = "EAGAIN"
    line = driver.line
    state = ",".join(c.log) + ":" + flags(line is not None, bool(line and line.closed),
                                               bool(line and line.dormant)) + ":" + returned
    emit(group, key, state, dict(actions=c.log, returned=returned, reads=c.count, time=c.t,
                                 candidate=driver.candidate, quiet=driver.quiet, wake=driver.wake,
                                 selection=line.selection if line else None,
                                 fence=driver.fence, spent=bool(line and line.spent)))


lifecycle()
for t, drift, mask in product([3*SEC-1, 3*SEC, 17*SEC-1, 17*SEC], [0, 99_999_999, 100_000_000], range(32)):
    automatic("advance", f"{t}.{drift}.{mask}", t, drift, mask, "matrix")
for mode in ["ready", "owner", "no_bus", "wrong_bus", "missing", "gen", "objects", "lost", "stale_after", "contact",
             "line_bus", "unlock", "unlock_stale", "replacement", "regress", "receivers", "defer", "defer_twice", "dormant", "dormant_old"]:
    automatic("sequence", mode, 17*SEC, 0, 0, mode)


def presence_edges():
    for mask in range(256):
        c = case()
        d = c.d
        if not mask & 1:
            d.data2 = None
        if not mask & 2:
            d.authority = None
        if not mask & 4:
            d.sim_id = None
        if mask & 8:
            d.outbox = [None]
        d.multi_paths = bool(mask & 16)
        d.multi_draining = bool(mask & 32)
        d.calls = ["live", "done", "other"]
        d.volte_path = "live" if mask & 64 else None
        d.voice_attempts = {"live": ("Hangup",)} if mask & 128 else {}
        for name, state in [("live", 4), ("done", 7), ("other", 2)]:
            c.env["PROPS"][name] = {"i.Call": {"State": Value("u", state)}}
        watch(c)
        result = d.set_present(False)
        assert not d.present and d.ids == [] and d.sim_id is None and result is None
        emit("presence_down", str(mask), published(c) + ":ok",
             dict(actions=c.log.copy(), returned=result, pending=bool(d.voice_attempts), registered=d.sim_id is not None))
    for linked, failure in product([False, True], [None, "s", "b", "m"]):
        c = case()
        d = c.d
        d.present, d.sim_id, d.ids = False, None, []
        c.export_fail = failure
        if not linked:
            c.env["PROPS"]["m"]["m"]["Sim"] = Value("o", "/")
        watch(c)
        try:
            assert d.set_present(True) is None
            result = "ok"
        except RuntimeError:
            result = "failed"
        assert d.present == (result == "ok")
        emit("presence_up", f"{int(linked)}.{failure}", published(c) + ":" + result,
             dict(actions=c.log.copy(), result=result, registered=d.sim_id is not None, present=d.present, ids=d.ids))


presence_edges()
