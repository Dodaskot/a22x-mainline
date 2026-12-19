"""Generate synthetic decisions from the source without importing the daemon."""
import ast
from hashlib import sha256
import os
import itertools
import sys
from pathlib import Path
import re
from types import SimpleNamespace


class Variant:
    def __init__(self, _kind, value):
        self.value = value

    def unpack(self):
        return self.value


props = {}
events = [[], []]
source = (Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
          / "a22x-d17-auto-v1/a22x-modemd.py")
if baseline := os.environ.get("A22X_VOICE_BASELINE"):
    source = Path(baseline)
    data = source.read_bytes()
    assert sha256(data).hexdigest() == "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"
else:
    data = source.read_bytes()
tree = ast.parse(data, str(source))
helpers = [n for n in tree.body if getattr(n, "name", "") in ("PerSimRefused", "call_destination", "voice_create_types")]
daemon = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "Modemd")
wanted = {
    "voice_call", "voice_lane", "claim_voice", "call_value", "call_current", "call_live",
    "ims_owns_voice", "ims_event", "is_ims_call", "volte_hangup", "hangup_call",
    "multi_bind", "multi_observe", "multi_finish", "multi_control", "multi_sync",
    "multi_target", "multi_set_held", "multi_key", "multi_state", "multi_can_hold",
    "multi_publish", "multi_tones_off", "cs_admit", "call_by_id", "modem_message",
    "call_poll", "call1_poll", "send_dtmf", "dtmf_next", "dtmf_stop", "call_state",
    "call", "ims_send", "cs_list", "cs_list_rows", "cs_apply_list", "cs_verdict", "ask_list",
    "audio", "call_audio", "bluetooth_clear", "bluetooth_poll", "voice_ctl", "tone", "volte_fallback", "_stop_proc",
}
daemon.body = [n for n in daemon.body if getattr(n, "name", "") in wanted]
persim = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "PerSim")
selected = {"start_call", "voice_modem", "calls_on", "lane_for", "lane_of", "same", "require"}
persim.body = [n for n in persim.body if getattr(n, "name", "") in selected]
assert len(helpers) == 3 and len(daemon.body) == len(wanted) and len(persim.body) == len(selected)
env = dict(re=re, MODEM2=1, EMERGENCY=(), PROPS=props, I="test", V=Variant, print=lambda *_a, **_kw: None,
           time=SimpleNamespace(monotonic_ns=lambda: 0), CALLS=0, CALLS1=1,
           _new_events=lambda lane, seq, calls: events[lane],
           GLib=SimpleNamespace(timeout_add=lambda *_a: None))
tone_constants = [n for n in tree.body if isinstance(n, ast.Assign) and
                  any(isinstance(v, ast.Name) and v.id in {"DTMF_TONES", "VOLTE_DTMF"}
                      for v in ast.walk(n.targets[0]))]
assert len(tone_constants) == 2
exec(compile(ast.Module(helpers + tone_constants + [daemon, persim], type_ignores=[]), str(source), "exec"), env)


class Lines(env["PerSim"]):
    BASE = object()
    guard = None

    def __init__(self, owner):
        self.owner = owner
        self.owner_of = {}
        self.tokens = [object(), object()]

    def card_now(self, lane):
        return self.tokens[lane], SimpleNamespace(sample=SimpleNamespace(cs=2))


class Model(env["Modemd"]):
    RINGING_OUT, RINGING_IN, ACTIVE, HELD, WAITING, TERMINATED = range(2, 8)
    present = owns_bus_name = ims_registered = ims_multi_enabled = local = True
    ims_dial_active = ims_stopping = ims_pending_end = blocked = cs_enabled = False
    persim = volte_path = dtmf_path = cs_action = None
    call_lane = call_seq = call1_seq = now = 0

    def __init__(self, lane=0, process=None):
        self.ims_proc_lane = lane
        self.persim = Lines(self)
        props.clear()
        self.calls = {}
        self.added = None
        self.voice_attempts = {}
        self.ims_proc = process if process is not None else object()
        self.multi_bind(self.ims_proc)
        self.multi_observe("ready")
        self.sent = "-"
        self.tones = []
        self.audio_requests = 0
        self.dtmf_on = False
        self.dtmf = []

    def update(self, path, iface, **kw):
        props[path][iface].update(kw)

    def call_add(self, direction, number="", **_kw):
        p = len(self.calls) + 1
        self.calls[p] = None
        # Match Modemd.call_add for CS rings without an explicit lane.
        lane = _kw.get("lane", self.call_lane)
        self.persim.owner_of[p] = (lane, self.persim.tokens[lane])
        props[p] = {"test.Call": dict(State=Variant("i", 0), Direction=Variant("i", direction),
                                      Number=Variant("s", number))}
        return p

    def call_state(self, p, state, reason, **_kw):
        self.update(p, "test.Call", State=Variant("i", state), StateReason=Variant("i", reason))

    def ims_send(self, message):
        self.sent = message.replace(" ", ":")
        return True

    def require_local_audio(self):
        if not self.local:
            raise RuntimeError()

    def volte_start(self, path):
        self.ims_dial_key = "1"
        self.volte_path = path
        self.volte_can_fallback = True
        self.sent = "dial"
        return True

    def voice_sim2(self):
        return False

    def voice_clock(self):
        return self.now

    def sms_reply(self, *_a):
        return False

    def audio(self):
        self.audio_requests += 1

    def command(self, value):
        assert value.startswith("raw 160401")
        self.tones.append(value[4:])

    def announce(self, path):
        self.added = path

    def ask_list(self):
        pass

    def cs_changed(self):
        pass

    def ussd_poll(self):
        pass

    def request(self, op):
        self.sent = "-"
        try:
            if op in ("switch", "replace", "all", "create"):
                method = {"switch": "HoldAndAccept", "replace": "HangupAndAccept",
                          "all": "HangupAll", "create": "CreateCall"}[op]
                self.voice_call(self.ims_proc_lane, "test.Modem.Voice", method, [{"number": "+55 55"}])
            else:
                cmd = dict(s="Start", h="A22xSetHeld", r="A22xSetHeld", a="Accept", d="Hangup")
                self.voice_call(int(op[1]), "test.Call", cmd[op[0]], [op.startswith("h")])
        except RuntimeError:
            self.sent = "error"
        return self.sent

    def snapshot(self, active):
        legs = ";".join(
            f"{self.multi_state(i)}:{self.call_value(i, 'StateReason')}:{self.call_value(i, 'Number')}:"
            f"{int(self.multi_can_hold(i))}:{int(self.multi_key(i) in self.multi_closing)}"
            for i in self.calls
        )
        return ",".join(map(str, (legs, self.multi_paths.get(self.multi_pending, 0),
                                  int(bool(self.multi_closing)), int(self.multi_draining),
                                  self.call_current() or 0, self.multi_target(self.ACTIVE) or 0,
                                  int(self.ims_owns_voice()), self.added or 0,
                                  int(bool(active and not self.dtmf_path and not self.dtmf)))))


def grouped(lane):
    model = Model(lane)
    assert model.request("create") == "-"
    assert model.request("s1") == "dial"
    model.ims_event("out 1 active")
    model.ims_event("multi 1-50 active")
    return model


changes = dict(w="2-51 waiting +555", m="1-50 held manual", h="1-50 held",
               a="1-50 active", b="2-51 active", j="2-51 held", v="2-51 held manual",
               e="1-50 ended", f="2-51 ended", k="1-50 failed", l="2-51 failed",
               t="2-49 waiting +555", x="1-52 waiting +555", q="done",
               n="2-51 waiting invalid", z="2-51 waiting " + "5" * 33,
               y="2-51 ended failed-remote", i="2-51 waiting",
               g="1-52 active", p="2-52 waiting +555")


def run_group(prefix, action, mask, lane):
    m = grouped(lane)
    for change in prefix.split(","):
        if change in changes:
            m.ims_event("multi " + changes[change])
        elif change:
            assert m.request(change) != "error", prefix
    m.ims_registered = not mask & 1
    m.local = not mask & 2
    m.added = None
    active = m.multi_target(m.ACTIVE)
    m.dtmf_on, m.dtmf_path, m.dtmf = False, active, ["5"]
    if action in changes:
        m.ims_event("multi " + changes[action])
        command = "-"
    else:
        command = m.request(action)
    return command, m.snapshot(active)


class WorkerModel(Model):
    call_state = env["Modemd"].call_state

    def emit(self, *_a):
        pass

    def cs_hold_capabilities(self):
        pass


def worker_case(lane, start, stream, tone=False):
    m = WorkerModel(lane)
    if start in ("incoming", "answer", "live"):
        m.ims_event("incoming +555")
        if start != "incoming":
            assert m.request("a1") == "answer"
        if start == "live":
            m.ims_event("active")
    else:
        assert m.request("create") == "-"
        assert m.request("s1") == "dial"
        if start == "ring":
            m.ims_event("out 1 ringing")
        elif start != "dial":
            m.ims_event("out 1 active")
    for msg in stream[:-1]:
        m.ims_event(msg)
    active = m.multi_target(m.ACTIVE)
    if tone:
        m.send_dtmf(active, "56")
        assert m.dtmf_on == "volte" and m.dtmf == ["6"]
    m.audio_requests = 0
    m.added = None
    m.ims_event(stream[-1])
    states = ";".join(
        f"{m.call_value(i)}:{m.call_value(i,'StateReason')}:{m.call_value(i,'Number')}:"
        f"{int(m.multi_can_hold(i))}" for i in m.calls)
    snap = [states, m.multi_paths.get(m.multi_pending, 0), int(bool(m.multi_closing)),
            int(m.multi_draining), m.volte_path or 0, m.call_current() or 0,
            int(m.ims_owns_voice()), m.added or 0]
    if tone:
        assert not m.dtmf and m.dtmf_path is None and m.audio_requests == 1
        snap.extend((m.audio_requests, int(bool(m.dtmf_on))))
        m.dtmf_stop()
        assert not m.dtmf_path and not m.dtmf
        snap.extend((int(bool(m.dtmf_on)), ";".join(m.tones)))
    print("W", lane, start, "/".join(stream), int(tone), ",".join(map(str, snap)), sep="|")


if sys.argv[1:] == ["worker"]:
    group = ["multi 1-50 active"]
    waiting = group + ["multi 2-51 waiting +555"]
    held = waiting + ["multi 1-50 held"]
    swapped = held + ["multi 2-51 active"]
    for lane in (0, 1):
        for cause in ("busy", "declined", "remote", "failed", "failed-remote", "unanswered", "busy-extra"):
            for start in ("dial", "ring", "active", "incoming", "answer", "live"):
                end = "ended " + cause
                worker_case(lane, start, [end if start in ("incoming", "answer", "live") else "out 1 " + end])
            for setup in (group, group + ["multi 1-50 held manual"], waiting, held, swapped):
                for key in ("1-50", "2-51"):
                    worker_case(lane, "active", setup + [f"multi {key} ended {cause}"])
        for setup in (group, waiting, swapped):
            worker_case(lane, "active", setup + ["multi done"], True)
        for setup in ([], group, waiting, held, swapped,
                      swapped + ["multi 2-51 ended remote"],
                      group + ["multi 1-50 ended remote"]):
            for event in ("ready", "done", "1-50 active", "1-50 held manual", "1-50 failed",
                          "1-50 held", "1-52 active", "2-51 active", "2-51 held",
                          "2-51 waiting", "2-49 waiting +555", "2-51 waiting +555",
                          "2-52 waiting +555", "2-51 failed", "2-51 ended busy",
                          "2-51 ended failed-remote", "1-50 ended busy", "1-50 ended declined",
                          "1-50 ended", "0-1 active", "1-0 active", "1-50 active extra words"):
                worker_case(lane, "active", setup + ["multi " + event])
        for bad in ("invalid", "5" * 33):
            worker_case(lane, "active", group + ["multi 2-51 waiting " + bad])
    raise SystemExit(0)


if __name__ == "__main__":
    prefixes = ["", "w", "m", "m,w", "w,h", "w,h,b", "w,h,b,j", "w,h,b,j,a",
                "h1", "h1,m", "h1,k", "w,a2", "w,a2,h", "w,a2,h,b", "w,a2,h,b,d2",
                "w,a2,h,b,f", "w,a2,h,f", "w,a2,l", "w,d2", "w,d2,f", "w,d1",
                "w,d1,e", "w,e", "w,h,b,e", "w,h,b,v,e", "w,h,b,d1,e", "all", "w,all"]
    commands = ["a1", "a2", "h1", "h2", "r1", "r2", "d1", "d2", "all", "switch", "replace"]
    for p, action, mask, lane in itertools.product(prefixes, list(changes) + commands, range(4), range(2)):
        command, snapshot = run_group(p, action, mask, lane)
        print("G", p, action, mask, command, snapshot, lane, sep="|")

    for initial, action, now, mask, lane in itertools.product(
            ("draft", "dial", "ring", "active", "incoming", "answer", "live", "ended"),
            ("s1", "a1", "d1"), (0, 29, 30, 31), range(8), range(2)):
        m = Model(lane)
        if initial in ("incoming", "answer", "live"):
            m.ims_event("incoming +555")
            if initial != "incoming":
                assert m.request("a1") == "answer"
            if initial == "live":
                m.ims_event("active")
        else:
            assert m.request("create") == "-"
            if initial != "draft":
                assert m.request("s1") == "dial"
            if initial in ("ring", "active", "ended"):
                m.ims_event("out 1 " + dict(ring="ringing", active="active", ended="ended busy")[initial])
        m.now = now
        m.owns_bus_name = not mask & 1
        m.present = not mask & 2
        m.blocked = bool(mask & 4)
        claim = initial == "answer" and action == "d1" and mask == 0
        before = m.voice_attempts[1] if claim else None
        command = m.request(action)
        if claim:
            assert before == ("Accept", 30.0)
            assert m.voice_attempts[1] == ("Hangup", now + 30.0)
        change = f"{before[0]}>{m.voice_attempts[1][0]}" if claim else "-"
        print("S", initial, action, now, mask, command, m.call_value(1), change, lane, sep="|")

    frames = dict(r=bytes([2, 2, 3]), a=bytes([2, 5, 3, 0, 0, 1, 3]),
                  e=bytes([2, 5, 3, 0, 0, 1, 4]), u=bytes([4, 10, 2]))
    for lane, some in itertools.product((0, 1), itertools.product(frames, repeat=5)):
        m = Model()
        events[1 - lane] = []
        events[lane] = [(n, 0, frames[code]) for n, code in enumerate(some, 1)]
        m.call_poll()
        m.call_poll()
        cursor = m.call_seq if lane == 0 else m.call1_seq
        visible = m.persim.calls_on(lane)
        assert not m.persim.calls_on(1 - lane)
        print("P", lane, "".join(some), f"{cursor}," + "".join(str(m.call_value(i)) for i in visible), sep="|")
