"""Original Modemd.call and voice_call. Only typed method, clock and in-memory ports."""
import ast
from pathlib import Path
from runpy import run_path
import sys
from types import SimpleNamespace as NS

base = run_path(str(Path(__file__).with_name("cs_oracle.py")))
env, props = base["env"], base["props"]
tree = ast.parse(base["data"])
selected = """call ims_event multi_bind multi_observe multi_finish multi_control multi_sync
    multi_set_held multi_state multi_can_hold multi_publish multi_tones_off
    volte_start volte_hangup voice_sim2""".split()
nodes = [n for n in tree.body if getattr(n, "name", "") == "voice_create_types"]
for cls, names in (("Modemd", selected), ("ReadOnlySlot2", ["reject"])):
    c = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == cls)
    c.body = [n for n in c.body if getattr(n, "name", "") in names]
    assert len(c.body) == len(names)
    nodes.append(c)
for c in tree.body:
    if isinstance(c, ast.Assign) and isinstance(c.targets[0], ast.Name) and c.targets[0].id in (
            "MODES", "VOLTE_DTMF", "EMERGENCY"):
        nodes.append(c)
assert len(nodes) == 6
exec(compile(ast.Module(nodes, type_ignores=[]), str(base["source"]), "exec"), env)
voice, call = "test.Modem.Voice", "test.Call"
sms, message, ussd = "test.Sms", "test.Modem.Messaging", "test.Modem.Modem3gpp.Ussd"
env.update(ROOT="root", BEARER="default", BEARER2="other", SIM2="sim2",
           CA="audio", PERSIM_IFACES=(voice, message, ussd),
           DataSimRefused=type("DataSimRefused", (Exception,), {}),
           ModemAuthority=NS(NAME="authority"), STATE="memory",
           Path=lambda key: NS(read_text=lambda: "act=33"),
           connection_options=lambda args: ("options",), simple_status=lambda _p: env["V"]("s", "status"))


class Args:
    def __init__(self, value=(), unpack=None):
        self.value = value
        self.payload = unpack

    def unpack(self):
        return self.value if self.payload is None else self.payload

    def n_children(self):
        return len(self.value)

    def get_child_value(self, i):
        return Args(self.value[i])

    def get_string(self):
        return self.value

    def get_variant(self):
        return self

    def get_type_string(self):
        return "s" if type(self.value) is str else "i"


class Invocation:
    def __init__(self):
        self.status = None

    def return_value(self, value):
        assert self.status is None
        self.status = "ok"
        if value is not None:
            v = value.unpack()
            if isinstance(v, tuple) and len(v) == 1:
                if isinstance(v[0], list):
                    self.status = "list:" + ",".join(map(str, v[0]))
                elif type(v[0]) is int:
                    self.status = "created:" + str(v[0])

    def return_dbus_error(self, name, _message):
        assert self.status is None and name.startswith("test.Error.Core.")
        self.status = name.split(".")[-1]


class Port(env["Modemd"]):
    def __init__(self, flags):
        self.flags, self.trace = flags, []
        self._claiming = bool(flags & 1)
        self.data2 = NS(call=lambda *_: self.trace.append("data2")) if flags & 2 else None
        self.authority = NS(request=lambda *_: self.trace.append("authority")) if flags & 4 else None
        self.persim = object() if flags & 8 else None
        self.mms = NS(path="mms", context=object() if flags & 16 else None,
                      reserved=lambda *_: bool(flags & 32), check=lambda: self.trace.append("check"),
                      paths=lambda: self.trace.append("paths"))
        self._data_reconnect = "keep"
        env["sms_create_types"] = lambda _: self.trace.append("types")
        env["print"] = self.record
        props["m0"] = {}

    def record(self, *args, **_kwargs):
        if args[0] == "D-Bus request failed:":
            assert args[1] == "RuntimeError", args

    def connected(self):
        return bool(self.flags & 64)

    def _nm_note_close(self, *_):
        self.trace.append("note")

    def disconnect(self):
        self.trace.append("close" if self._data_reconnect else "clear-close")

    def connect(self, *args):
        self.trace.append("simple" if args == ("options",) else "bearer")

    def call_audio(self, method, value):
        if method not in ("SetSpeaker", "SetMute", "SetBluetooth"):
            raise RuntimeError()
        self.trace.append(method + str(int(value)))
        return True

    def sim_call(self, *_):
        self.trace.append("sim")

    def ussd_call(self, *_):
        self.trace.append("ussd")

    def message_call(self, _path, _iface, method, *_):
        self.trace.append("send" if method == "Send" else "message")

    def managed(self):
        self.trace.append("managed")

    def enable(self, value):
        if self.flags & 128:
            raise env["DataSimRefused"]()
        if self.flags & 256:
            raise env["PerSimRefused"]("Aborted", "controlled")
        if self.flags & 512:
            raise RuntimeError()
        self.trace.append("enable" + str(int(value)))

    def set_modes(self, mask):
        self.trace.append("modes" + str(mask))


def routes():
    requests = [
        ("other", "test.Bearer", "Connect", "-"), ("root", "authority", "Invoke", "-"),
        ("m0", "root", "GetManagedObjects", "-"), ("m0", "modem", "ListBearers", "-"),
        ("m0", "modem", "GetStatus", "-"), ("m0", "modem", "CreateBearer", "-"),
        ("m0", "simple", "Connect", "-"), ("default", "test.Bearer", "Connect", "-"),
        ("default", "test.Bearer", "Disconnect", "-"), ("m0", "modem", "Unsupported", "-"),
        ("sim1", "test.Sim", "SendPin", "-"), ("sim2", "test.Sim", "SendPin", "-"),
        ("m1", "simple", "Connect", "-"), ("m1", "modem", "GetStatus", "-"),
        ("root", "audio", "Other", "0"),
    ]
    for p in ("m0", "m1"):
        requests += [(p, ussd, "Initiate", "-"), (p, message, "Create", "-"),
                     (p, message, "List", "-"), (p, sms, "Send", "-")]
    for op in ("Disconnect", "DeleteBearer"):
        requests += [("m0", "simple", op, obj) for obj in ("/", "default", "mms", "foreign")]
    for value in ("0", "1"):
        requests += [("root", "audio", op, value) for op in ("SetSpeaker", "SetMute", "SetBluetooth")]
        requests.append(("m0", "modem", "Enable", value))
    for mode in (0, 2, 6, 14, 30, 31):
        for preferred in (0, 2):
            requests.append(("m0", "modem", "SetCurrentModes", f"{mode},{preferred}"))
    for flags in [0, 1, 2, 4, 8, 16, 32, 64, 66, 94, 126, 127, 128, 256, 512]:
        for path, iface, method, value in requests:
            d = Port(flags)
            inv = Invocation()
            item = value
            if "," in value:
                item = tuple(map(int, value.split(",")))
            elif value in ("0", "1"):
                item = bool(int(value))
            d.call(None, None, path, iface, method, Args((item,)), inv)
            if method == "GetStatus" and inv.status == "ok" and not d.trace:
                d.trace.append("status")
            print("R", flags, path, iface, method, value, inv.status or "deferred",
                  ",".join(d.trace), sep="|")


class Model(env["Modemd"], base["Model"]):
    ims_stopping = ims_pending_end = ims_dial_active = False
    ims_multi_enabled = True

    def trace(self, *args, **kwargs):
        if args[0] == "D-Bus request failed:":
            assert args[1] == "RuntimeError", args
        super().trace(*args, **kwargs)

    def __init__(self, lane, setup, shared=False):
        super().__init__(lane)
        if shared:
            self.persim = None
            self.sim2 = object()
            env.update(VOICE_SIM_FILE="line", _read_text=lambda _path: str(lane + 1),
                       slot2_sample_now=lambda: NS(sample=NS(status="READY", cs=2)))
        self.ims_registered = setup.startswith("i-")
        self.ims_proc_lane = lane
        self.ims_proc = object()
        self.clear()
        self.multi_bind(self.ims_proc)
        self.multi_observe("ready")
        self.setup(lane, setup.split("-", 1)[1])
        self.clear()

    def update(self, path, iface, **values):
        if self.persim is None and path in ("m0", "m1"):
            assert path == "m0" and values["Calls"].unpack() == list(self.calls)
            return
        super().update(path, iface, **values)

    def action(self, lane, op):
        return super().action(lane if self.persim is not None else 0, op)

    def clear(self):
        self.commands, self.changes, self.notifications, self.stages = [], [], [], []
        self.in_table = False

    def ims_enabled(self):
        return self.ims_registered

    def sim2_sample(self):
        return NS(sample=NS(ps_act=33))

    def ims_send(self, text):
        self.commands.append("ims " + text)
        return True

    def setup(self, lane, stage):
        if stage == "empty":
            return
        if stage in ("incoming", "answer"):
            if self.ims_registered:
                self.ims_event("incoming +555")
            else:
                self.action(lane, "ring")
            if stage == "answer":
                self.action(lane, "a1")
            return
        self.action(lane, "create")
        if stage == "draft":
            return
        self.action(lane, "s1")
        if stage == "dial":
            return
        if self.ims_registered:
            self.ims_event("out 1 " + {"alert": "ringing", "ended": "ended busy"}.get(stage, "active"))
            if stage in ("alert", "ended", "active"):
                return
            self.ims_event("multi 1-50 active")
            if stage == "group":
                return
            if stage == "held":
                self.ims_event("multi 1-50 held manual")
                return
            self.ims_event("multi 2-51 waiting +555")
            if stage == "swapped":
                self.ims_event("multi 1-50 held")
                self.ims_event("multi 2-51 active")
            elif stage == "switch":
                self.action(lane, "switch")
            elif stage == "draining":
                self.action(lane, "all")
        else:
            if stage in ("alert", "ended"):
                self.action(lane, "alert" if stage == "alert" else "end1")
            else:
                self.action(lane, "live")
                if stage in ("pair", "swapped"):
                    self.action(lane, "ring")
                    self.action(lane, "pair")
                if stage in ("held", "swapped"):
                    self.action(lane, stage)

    def output(self, target, member, value):
        inv = Invocation()
        if target.startswith("m"):
            path, iface = target, voice
        else:
            path, iface = int(target), call
        args = Args()
        if member == "CreateCall":
            entries = {"valid": [("number", "+55 55")], "typed": [("number", 55)],
                       "extra": [("extra", "text")], "bad": [("number", "5x")], "empty": [],
                       "dup": [("number", "555"), ("number", "777")],
                       "dupx": [("extra", "a"), ("extra", "b")]}[value]
            args = Args((entries,), (dict(entries),))
        elif member == "DeleteCall":
            args = Args((int(value),))
        elif member == "SendDtmf":
            args = Args((value,))
        elif member == "A22xSetHeld":
            args = Args((value == "1",))
        self.call(None, None, path, iface, member, args, inv)
        if self.persim is None:
            ids = ",".join(map(str, self.calls)) + "/"
        else:
            ids = "/".join(",".join(map(str, self.persim.calls_on(i))) for i in (0, 1))
        states = ";".join(
            f"{p}:{self.call_value(p)}:{self.call_value(p,'StateReason')}:"
            f"{self.call_value(p,'Number')}" for p in self.calls)
        return (inv.status, ";".join(self.commands), states, ids, ";".join(self.notifications))


def voice_rows(shared=False):
    for lane in (0, 1):
        for route in ("c", "i"):
            stages = ["empty", "draft", "dial", "alert", "incoming", "answer", "active", "held",
                      "pair", "swapped", "ended"]
            if route == "i":
                stages += ["group", "switch", "draining"]
            for stage in stages:
                setup = route + "-" + stage
                for target in ("m0", "m1", "1", "2", "9"):
                    if target.startswith("m"):
                        ops = [(m, "-") for m in ("ListCalls", "HoldAndAccept", "HangupAndAccept",
                               "HangupAll", "CallWaitingQuery", "Unknown")]
                        ops += [("DeleteCall", i) for i in ("1", "2", "9")]
                        ops += [("CreateCall", k) for k in ("valid", "typed", "extra", "empty",
                                                            "bad", "dup", "dupx")]
                    else:
                        ops = [(m, "-") for m in ("Start", "Accept", "Hangup", "Unknown")]
                        ops += [("A22xSetHeld", i) for i in ("1", "0")]
                        ops += [("SendDtmf", k) for k in ("a5", "*#", "Z", "")]
                    for member, value in ops:
                        d = Model(lane, setup, shared)
                        result = d.output(target, member, value)
                        assert result[0]
                        print("L" if shared else "V", lane, setup, target, member, value, *result, sep="|")


if __name__ == "__main__":
    routes()
    voice_rows()
    voice_rows(shared=True)
