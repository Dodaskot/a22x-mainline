"""Private in-memory D18 calls. Compile only the named methods, with no daemon import."""
import ast
from hashlib import sha256
import heapq
import itertools
import os
from pathlib import Path
import re
import sys
from types import SimpleNamespace


class Variant:
    def __init__(self, _sig, value):
        self.value = value

    def unpack(self):
        return self.value


class Timers:
    def __init__(self):
        self.now = 0
        self.serial = itertools.count()
        self.pending = []

    def timeout_add(self, delay, callback, *args):
        heapq.heappush(self.pending, (self.now + delay, next(self.serial), callback, args))

    def advance(self, ms):
        end = self.now + ms
        while self.pending and self.pending[0][0] <= end:
            self.now, _, callback, args = heapq.heappop(self.pending)
            assert not callback(*args)
        self.now = end


source = (Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
          / "a22x-d17-auto-v1/a22x-modemd.py")
if baseline := os.environ.get("A22X_VOICE_BASELINE"):
    source = Path(baseline)
    data = source.read_bytes()
    assert sha256(data).hexdigest() == "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"
else:
    data = source.read_bytes()
tree = ast.parse(data, str(source))
selected = {
    "Modemd": """voice_call voice_lane claim_voice hangup_call call_value call_live call_by_id
        call_state call_current call_add announce ims_owns_voice is_ims_call multi_target multi_key
        cs_list_rows cs_apply_list cs_list cs_admit cs_hold_capabilities cs_changed ask_list
        cs_retry_list cs_query_expired manage cs_action_expired cs_verdict modem_message
        send_dtmf dtmf_next dtmf_stop call_poll call1_poll""",
    "PerSim": """voice_modem lane_for lane_of own token same require start_call calls_on
        publish_calls call_signal""",
}
nodes = [n for n in tree.body if getattr(n, "name", "") in ("PerSimRefused", "call_destination")]
nodes += [n for n in tree.body if isinstance(n, ast.Assign)
          and any(getattr(t, "id", None) in ("CALL_PROPS", "DTMF_TONES")
                  for target in n.targets for t in ast.walk(target))]
assert len(nodes) == 4
for name, members in selected.items():
    c = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == name)
    c.body = [n for n in c.body if getattr(n, "name", "") in members.split()]
    assert len(c.body) == len(members.split())
    nodes.append(c)
props = {}
env = dict(re=re, I="test", MODEM="m0", MODEM2="m1", EMERGENCY=(), PROPS=props, V=Variant,
           print=lambda *_a, **_kw: None, time=SimpleNamespace(monotonic_ns=lambda: 0))
exec(compile(ast.Module(nodes, type_ignores=[]), str(source), "exec"), env)


class Lines(env["PerSim"]):
    VOICE = "test.Modem.Voice"
    BASE = object()
    guard = None

    def __init__(self, owner):
        self.owner = owner
        self.owner_of = {}
        self.tokens = [object(), object()]
        self.registered = True

    def card_now(self, lane):
        return self.tokens[lane], SimpleNamespace(sample=SimpleNamespace(cs=2 if self.registered else 0))

    def exported(self):
        return True


class Model(env["Modemd"]):
    RINGING_OUT, RINGING_IN, ACTIVE, HELD, WAITING, TERMINATED = range(2, 8)
    present = owns_bus_name = cs_enabled = local = True
    blocked = ims_registered = dtmf_on = multi_draining = fail_read = False
    authority = volte_path = dtmf_path = cs_action = cs_query = None

    def __init__(self, lane):
        props.clear()
        self.timers = env["GLib"] = Timers()
        self.calls, self.multi_paths, self.voice_attempts, self.cs_closing = {}, {}, {}, {}
        self.announced = set()
        self.dtmf = []
        self.persim = Lines(self)
        self.call_lane = lane
        self.ident = 0
        env["print"] = self.trace

    def trace(self, *args, **_kw):
        if args and str(args[0]).startswith("key tone refused by the modem"):
            self.stages.append("tone-refused")

    def add(self, kind, fields):
        assert kind == "Call"
        self.ident += 1
        props[self.ident] = {"test.Call": fields}
        return self.ident

    def remove(self, path):
        del props[path]

    def update(self, path, iface, **values):
        if path in ("m0", "m1"):
            assert values["Calls"].unpack() == self.persim.calls_on(int(path[1]))
        else:
            props[path][iface].update(values)

    def emit(self, path, _iface, signal, args):
        if signal == "StateChanged":
            self.changes.append(":".join(map(str, (path, *args.unpack()))))
        else:
            assert signal in ("CallAdded", "CallDeleted")
            self.notifications.append(f"{signal}:{path[1]}:{args.unpack()[0]}")

    def command(self, text):
        self.commands.append(text)
        if self.fail_read and text == "raw 020602":
            self.fail_read = False
            raise RuntimeError()

    def volte_start(self, _path):
        return False

    def voice_clock(self):
        return self.timers.now / 1000

    def require_local_audio(self):
        if not self.local:
            raise RuntimeError()

    def _radio_deadline(self):
        pass

    def _sec_head(self):
        return 1

    def audio(self):
        if self.in_table:
            phases = "".join(str(self.call_value(p)) for p in self.call_live())
            self.stages.append(f"audio:{phases}:{int(bool(self.cs_action))}:{int(bool(self.cs_closing))}")

    def cs_changed(self, *, from_list=False):
        if from_list:
            # A second HangupAll leg can itself trigger non-batch audio.
            self.in_table = False
        super().cs_changed(from_list=from_list)
        if from_list:
            self.stages.append(f"changed:{int(bool(self.cs_action))}:{int(bool(self.cs_closing))}")

    def action(self, lane, op):
        if op in frames:
            packet = frames[op]
            self.in_table = packet[:3] == bytes([2, 6, 2])
            self.modem_message(int.from_bytes(packet[:2], "big"), packet[2], packet[3:])
        elif op == "single":
            self.cs_enabled = False
        elif op.startswith("wait"):
            self.timers.advance(int(op[4:]))
        elif op == "offline":
            self.persim.registered = False
        elif op == "blocked":
            self.blocked = True
        elif op == "noaudio":
            self.local = False
        elif op.startswith("key"):
            self.voice_call(1, "test.Call", "SendDtmf", [op[3:]])
        elif op == "fail":
            self.fail_read = True
        elif op in methods:
            method, args = methods[op]
            value = self.voice_call("m" + str(lane), Lines.VOICE, method, args)
            if value is not None:
                result, = value.unpack()
                if method == "ListCalls":
                    return "list:" + ",".join(map(str, result))
                return f"created:{result}"
        else:
            method = {"s": "Start", "a": "Accept", "d": "Hangup",
                      "h": "A22xSetHeld", "r": "A22xSetHeld"}[op[0]]
            self.voice_call(int(op[1]), "test.Call", method, [op[0] == "h"])
        return "ok"

    def step(self, lane, op):
        self.commands, self.changes, self.notifications = [], [], []
        self.stages, self.in_table = [], False
        try:
            result = self.action(lane, op)
        except RuntimeError as err:
            result = "error"
            assert not self.commands, (op, type(err))
        calls = []
        for p in self.calls:
            state = self.call_value(p)
            attempt = self.voice_attempts.get(p)
            pending = state != self.TERMINATED and bool(attempt)
            acting = state != self.TERMINATED and bool(
                self.cs_action or self.cs_closing or state in (1, 2)
                or state == self.RINGING_IN and attempt and attempt[0] == "Accept"
            )
            calls.append(":".join(map(str, (p, self.persim.lane_of(p), self.call_value(p, "Direction"),
                        state, self.call_value(p, "StateReason"), self.call_value(p, "Number"),
                        int(self.call_value(p, "A22xCanHold")), int(pending), int(acting)))))
        return "/".join([result, ";".join(self.commands), ";".join(self.changes),
                         ";".join(self.notifications), ";".join(calls)])


def table(*rows):
    data = bytes([2, 6, 2, len(rows)])
    for ident, outgoing, state, number in rows:
        data += bytes([0, 0, ident, outgoing, state, 0, len(number), 0]) + number
    return data


primary = (1, 1, 1, b"")
secondary = (2, 0, 6, b"555")
frames = {
    "ring": bytes([2, 2, 3]),
    "active": bytes([2, 5, 3, 0, 0, 1, 3]),
    "alert": bytes([2, 5, 3, 0, 0, 1, 1]),
    "end1": bytes([2, 5, 3, 0, 0, 1, 4]),
    "end2": bytes([2, 5, 3, 0, 0, 2, 4]),
    "live": table(primary),
    "caller": table((1, 0, 5, b"+555")),
    "pair": table(primary, secondary),
    "swapped": table((1, 1, 2, b""), (2, 0, 1, b"555")),
    "held": table((1, 1, 2, b"")),
    "only2": table((1, 1, 7, b""), (2, 0, 1, b"555")),
    "refused": bytes([128, 1, 2, 12, 7, 3, 1, 0]),
    "accepted": bytes([128, 1, 2, 12, 7, 3, 0, 128]),
    "bad": table(primary, (2, 0, 6, b"556")),
    "truncated": table(primary, secondary)[:-1],
    "unknown": bytes([2, 5, 3, 0, 0, 99, 3]),
    "foreign_end": bytes([2, 5, 3, 0, 0, 99, 4]),
    "unusual_status": bytes([2, 5, 1, 0, 0, 1, 99]),
    "refresh": bytes([2, 17, 3, 1]),
    "short_refresh": bytes([2, 5, 3]),
    "notrefresh": bytes([2, 22, 3]),
    "notlist": bytes([2, 6, 3]),
    "bad_dial": bytes([128, 1, 2, 2, 1, 1, 1, 128]),
    "good_dial": bytes([128, 1, 2, 2, 1, 1, 0, 128]),
    "bad_tone": bytes([128, 1, 2, 2, 8, 3, 1, 0]),
    "good_tone": bytes([128, 1, 2, 2, 8, 3, 0, 128]),
    "unknown_verdict": bytes([128, 1, 2, 12, 7, 2, 1, 0]),
    "foreign_class": bytes([9, 7, 1]),
}
methods = {
    "create": ("CreateCall", [{"number": "+55 55"}]),
    "list": ("ListCalls", []), "del1": ("DeleteCall", [1]), "del2": ("DeleteCall", [2]),
    "all": ("HangupAll", []), "switch": ("HoldAndAccept", []),
    "replace": ("HangupAndAccept", []), "query": ("CallWaitingQuery", []),
}


class Shared(Model):
    call_seq = call1_seq = 0
    in_table = False

    def __init__(self, flags):
        super().__init__(0)
        self.fail_ussd, self.consume = flags & 1, flags & 2
        self.stages, self.commands, self.changes, self.notifications = [], [], [], []
        env.update(CALLS=0, CALLS1=1, _new_events=self.read)

    def read(self, lane, _floor, *, calls):
        assert calls
        stream = self.streams[lane]
        if stream == "!":
            raise FileNotFoundError()
        if stream == "?":
            raise OSError()
        return [(n, 0, bytes.fromhex(packet)) for n, packet in enumerate(stream.split("."), 1) if packet]

    def ussd_poll(self):
        self.stages.append("u")
        if self.fail_ussd:
            raise RuntimeError()

    def _radio_fault(self):
        self.stages.append("f")

    def sms_reply(self, lane, seq, cmd, kind, data):
        self.stages.append(f"s{lane}:{seq}:{cmd:04x}{kind:02x}{data.hex()}")
        return bool(self.consume)

    def poll(self, first, second):
        self.streams = [first, second]
        assert self.call_poll()
        visible = ["".join(str(self.call_value(p)) for p in self.persim.calls_on(lane)) for lane in (0, 1)]
        return ",".join(map(str, (self.call_seq, self.call1_seq, *visible, ";".join(self.stages),
                                  len(self.commands), len(self.notifications))))


if sys.argv[1:] == ["pair"]:
    samples = ["", "!", "?", "020203", "020203.02050300000103",
               "020203.02050300000103.02050300000104", "0202.020203", "04010201.040a0202",
               "8001020401030080.800102040a030100", "80010204010300.8001020402030080",
               "040102.020203.040a02.02050300000104", "090701.020203.021103.020603"]
    for first, second, flags in itertools.product(samples, samples, range(4)):
        m = Shared(flags)
        replay = [m.poll(first, second)]
        if first in ("!", "?") or second in ("!", "?"):
            replay.extend([m.poll("020203", "020203"), m.poll("020203.040102", "020203.040102")])
        else:
            replay.append(m.poll(first, second))
        print("D", flags, first, second, "/".join(replay), sep="|")
    raise SystemExit(0)
outgoing = "create s1 live "
pair = outgoing + "ring pair "
scenarios = [
    "list all query create create list otherlist otherdel1 otherall otherswitch del1 list",
    "create s1 s1 alert s1 active s1 a1 d1 d1 del1 list",
    "create blocked s1 list", "create del1 create s2 list",
    "ring wait699 wait1 caller a1 a1 active a1 d1 del1",
    "ring caller a1 d1 del1", "ring caller del1 list", "ring end1 list",
    "ring wait700 wait500 wait1200", "fail ring wait399 wait1 wait300 wait900",
    "ring ring caller caller", outgoing + "h1 wait800 held h1 r1 wait800 live d1",
    outgoing + "key5 h1", outgoing + "noaudio h1 wait800 held r1",
    outgoing + "h1 refused live", outgoing + "h1 accepted wait800 held",
    pair + "a2 a2 wait800 swapped h1 r1",
    pair + "switch replace wait800 swapped", pair + "replace wait800 only2",
    pair + "switch wait800 bad swapped", pair + "h1 noaudio a2 switch replace",
    pair + "key5 switch replace", pair + "all all end2 live",
    pair + "d2 end2 live", pair + "d1 end1", pair + "del2 end2 live del2",
    pair + "otherlist otherall otherswitch otherreplace otherdel2",
    pair + "switch wait800 truncated swapped",
    pair + "switch wait800 wait1200 wait1000 wait200 switch swapped",
    outgoing + "key5a h1 wait149 wait1 wait99 wait1 wait150 h1 wait800 held key5",
    outgoing + "keyX key key5a d1 wait150 wait100",
    outgoing + "key#a wait150 h1 wait100 wait700 held",
    pair + "a2 wait800 swapped key5",
    pair + "all wait800 end2 pair live",
    pair + "switch wait800 end2 pair live",
    "ring caller ring caller a1 active d1",
    "ring wait700 caller a1 wait1000 d1",
    "create s1 alert all del1 list",
    "fail ring wait399 end1 ring wait1 wait699",
    "fail ring wait399 end1 create s2 live wait1",
    "fail ring end1 wait400",
    pair + "all wait800 end2 wait1200 wait1200",
    "single create s1 live h1 switch ring pair list",
    "single ring caller ring caller a1 active h1",
    pair + "othercreate otherlist otherall otherswitch otherreplace otherdel1 otherdel2",
    "create s1 good_dial bad_dial list",
    "create s1 alert bad_dial active bad_dial d1",
    "create s1 unusual_status unusual_status live",
    "create s1 unknown foreign_end list",
    "ring caller unknown caller foreign_end caller unusual_status caller",
    outgoing + "unknown live foreign_end live unusual_status live",
    outgoing + "notrefresh notlist foreign_class refresh live short_refresh live",
    outgoing + "bad_tone good_tone unknown_verdict",
    outgoing + "h1 unknown_verdict wait800 held unusual_status held",
    pair + "foreign_end pair unknown pair alert pair active pair",
    pair + "switch active pair wait800 swapped",
    "single create s1 live notrefresh notlist refresh short_refresh",
]
expiry = [
    "ring wait700 wait499 end1 ring wait1 wait699 wait500 wait1200",
    "ring wait700 wait500 wait1199 end1 ring wait1 wait699 wait500 wait1200",
    "ring caller ring wait700 wait500 end1 wait1200",
    pair + "refresh wait1199 end2 wait1 wait1199 wait1 live",
    pair + "refresh wait1200 end2 wait1199 wait1 live",
    pair + "all wait800 wait1199 end2 wait1 wait1200 live",
    pair + "all wait800 end2 wait1200 wait1199 wait1 live",
    "ring wait700 fail wait500 wait1200",
    "ring wait700 wait500 wait1199 end1 create s2 live wait1",
]
if __name__ == "__main__":
    for lane in (0, 1):
        for case, scenario in enumerate(scenarios + (["create offline s1 list"] if lane else []) + expiry):
            model = Model(lane)
            for step, op in enumerate(scenario.split()):
                target = 1 - lane if op.startswith("other") else lane
                result = model.step(target, op.removeprefix("other"))
                print("C", lane, case, step, op, frames.get(op, b"").hex(), result, ";".join(model.stages), sep="|")
