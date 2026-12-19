"""D18 typed error, group dispatch and mixed-CS scenarios. In-memory sinks only."""
from pathlib import Path
from runpy import run_path

module = run_path(str(Path(__file__).with_name("python_oracle.py")))
env = module["env"]
voice, call = "test.Modem.Voice", "test.Call"
env.update(ROOT="root", MODEM="m0", MODEM2="m1", SIM2="s1", PERSIM_IFACES={voice},
           CA="test.Audio", DataSimRefused=type("DataSimRefused", (Exception,), {}))


class Args:
    def __init__(self, value):
        self.value = value

    def unpack(self):
        return self.value

    def n_children(self):
        return len(self.value)

    def get_child_value(self, i):
        raw = list(self.value.items()) if isinstance(self.value, dict) else self.value
        return Args(raw[i])

    def get_string(self):
        return self.value

    def get_variant(self):
        return self

    def get_type_string(self):
        return "s" if type(self.value) is str else "i"


class Invocation:
    status = None

    def return_value(self, _value):
        assert self.status is None
        self.status = "ok"

    def return_dbus_error(self, name, _message):
        assert self.status is None and name.startswith("test.Error.Core.")
        self.status = name.split(".")[-1]


class Pipe:
    def __init__(self, result):
        self.result = result
        self.stdin = self
        self.writes = []

    def poll(self):
        return 1 if self.result == "absent" else None

    def write(self, text):
        assert text.startswith("multi ") and text.endswith("\n") and not self.writes
        self.writes.append(text.strip().replace(" ", ":"))
        if self.result == "write":
            raise OSError()
        return len(text)

    def flush(self):
        if self.result == "flush":
            raise OSError()


class Device(module["WorkerModel"]):
    ims_send = env["Modemd"].ims_send
    ask_list = env["Modemd"].ask_list
    cs_enabled = True
    cs_query = None

    def __init__(self, lane, setup, delivery):
        super().__init__(lane, Pipe("written"))
        assert self.ims_proc.writes == ["multi:enable"]
        self.ims_proc.writes.clear()
        self.ims_proc.result = delivery
        self.refusal = 0
        self.errors = []
        env["print"] = self.capture
        if setup == "empty":
            return
        self.voice_call("m" + str(lane), voice, "CreateCall", [{"number": "+55 55"}])
        if setup == "draft":
            return
        self.voice_call(1, call, "Start", [])
        if setup == "dial":
            return
        self.ims_event("out 1 active")
        if setup == "single":
            return
        self.ims_event("multi 1-50 active")
        if setup in ("waiting", "swapped"):
            self.ims_event("multi 2-51 waiting +555")
        if setup == "swapped":
            self.ims_event("multi 1-50 held")
            self.ims_event("multi 2-51 active")

    def capture(self, *args, **_kw):
        if args[0] == "D-Bus request failed:":
            self.errors.append(args[1])
        if str(args[0]).startswith("key tone refused by the modem"):
            self.refusal += 1

    def invoke(self, lane, op):
        inv = Invocation()
        if op in ("d1", "d2", "a2", "h1", "h2", "r1"):
            action = {"d": "Hangup", "a": "Accept", "r": "A22xSetHeld", "h": "A22xSetHeld"}[op[0]]
            self.call(None, None, int(op[1]), call, action, Args((op[0] == "h",)), inv)
        else:
            action, args = {
                "switch": ("HoldAndAccept", ()), "replace": ("HangupAndAccept", ()),
                "all": ("HangupAll", ()), "list": ("ListCalls", ()),
                "create": ("CreateCall", ({"number": "+555"},)),
                "invalid": ("CreateCall", ({"number": "5x5"},)),
                "type": ("CreateCall", ({"number": 555},)),
                "unsupported": ("CreateCall", ({"number": "+555", "extra": "x"},)),
                "delete": ("DeleteCall", (1,)),
            }[op]
            self.call(None, None, "m" + str(lane), voice, action, Args(args), inv)
        assert inv.status and self.errors == (["RuntimeError"] if inv.status == "Failed" else [])
        return inv.status

    def state(self):
        states = ";".join(f"{self.call_value(p)}:{int(self.multi_can_hold(p))}:"
                          f"{int(self.multi_key(p) in self.multi_closing)}" for p in self.calls)
        return ",".join(map(str, (states, self.multi_paths.get(self.multi_pending, 0),
                                  int(self.multi_draining), self.call_current() or 0)))

    def finish_tone(self):
        on = str(int(bool(self.dtmf_on)))
        self.dtmf_stop()
        on += str(int(bool(self.dtmf_on)))
        if self.dtmf:
            self.dtmf_next()
        on += str(int(bool(self.dtmf_on)))
        if self.dtmf_on:
            self.dtmf_stop()
        assert not self.dtmf and self.dtmf_path is None
        return on + str(int(bool(self.dtmf_on))) + "," + ";".join(self.tones)


for owner in (0, 1):
    for setup in ("dial", "single", "primary", "waiting", "swapped"):
        for source in (0, 1):
            for packet in ("8001020208030100", "8001020208030080", "80010202080301",
                           "8001020201030100", "02050300000104"):
                d = Device(owner, setup, "written")
                d.call_lane = owner
                initial = d.state()
                module["events"][source] = [(1, 0, bytes.fromhex(packet))]
                module["events"][1 - source] = []
                assert d.call_poll() and d.call_poll()
                assert initial == d.state() and not d.ims_proc.writes and not d.tones
                print("X", owner, setup, source, packet, d.state(), d.refusal,
                      d.call_seq, d.call1_seq, sep="|")
    for setup, operations in (("primary", "d1 h1 all"), ("waiting", "a2 d1 d2 switch replace all"),
                              ("swapped", "r1 h2 d1 d2 switch replace all")):
        for operation in operations.split():
            for delivery in ("written", "absent", "write", "flush"):
                d = Device(owner, setup, delivery)
                d.send_dtmf(d.multi_target(d.ACTIVE), "56")
                result = d.invoke(owner, operation)
                assert result == ("ok" if delivery == "written" else "Failed")
                print("F", owner, setup, operation, delivery, result, ";".join(d.ims_proc.writes),
                      d.state(), d.finish_tone(), sep="|")
    for setup in ("empty", "draft", "single", "waiting"):
        for target in (0, 1):
            ops = ["list", "invalid", "type", "unsupported", "create"]
            if setup != "empty" and owner != target:
                ops += ["delete", "all", "switch", "replace"]
            if setup == "empty":
                ops += ["all"]
            for op in ops:
                d = Device(owner, setup, "written")
                result = d.invoke(target, op)
                assert not d.ims_proc.writes
                print("V", owner, setup, target, op, result, d.state(), sep="|")
    for setup in ("empty", "dial", "single", "primary", "waiting", "swapped"):
        for present in (0, 1):
            if setup == "empty" and present:
                continue
            for packet in ("020203", "02050300000103", "02050300000104", "02050200000102", "02060200",
                           "021103", "021603", "020603", "8001020201010000", "8001020208030100",
                           "8001020208030080", "8001020c07030100"):
                d = Device(owner, setup, "written")
                d.present = bool(present)
                frame = bytes.fromhex(packet)
                d.modem_message(int.from_bytes(frame[:2], "big"), frame[2], frame[3:])
                assert not d.ims_proc.writes and not d.tones
                print("M", owner, setup, present, packet, d.state(), int(d.refusal), sep="|")
