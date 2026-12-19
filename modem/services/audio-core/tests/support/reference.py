"""Generate deterministic, synthetic rows without loading daemon startup code."""
import ast
import hashlib
import io
from itertools import product
from pathlib import Path
from types import SimpleNamespace


ROOT = Path(__file__).resolve().parents[3]
SOURCE = ROOT / "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py"
QUALIFIED_SHA256 = {
    "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9",
    "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9",
}
FIELDS = "Speaker Mute BluetoothRequested BluetoothActive BluetoothBlocked".split()
METHODS = set("""
    multi_state multi_key multi_target is_ims_call call_current call_value
    audio tone voice_ctl bluetooth_clear bluetooth_poll call_audio bt_auto
    send_dtmf dtmf_next dtmf_stop _stop_proc
""".split())


def reference_code():
    data = SOURCE.read_bytes()
    if hashlib.sha256(data).hexdigest() not in QUALIFIED_SHA256:
        raise ValueError("unqualified Python reference")
    tree = ast.parse(data)
    cls = next(node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "Modemd")
    constants = {}
    for node in tree.body + cls.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1:
            target = node.targets[0]
            names = [name.id for name in ast.walk(target) if isinstance(name, ast.Name)]
            if names and names[0] in ("DTMF_TONES", "VOLTE_DTMF", "RINGING_OUT"):
                values = ast.literal_eval(node.value)
                constants.update(zip(names, (values,) if len(names) == 1 else values, strict=True))
    cls.body = [node for node in cls.body if isinstance(node, ast.FunctionDef) and node.name in METHODS]
    assert {node.name for node in cls.body} == METHODS
    return compile(ast.Module([cls], []), str(SOURCE), "exec"), constants


CODE, CONSTANTS = reference_code()


def variant(_kind, value):
    return SimpleNamespace(unpack=lambda: value)


class Stream(io.StringIO):
    def __init__(self, path, world):
        super().__init__()
        self.path, self.world = path, world

    def close(self):
        self.world.files[self.path] = self.getvalue()
        super().close()


class World:
    def __init__(self):
        self.now = 1_000_000_000
        self.props = {"root": {"ca": {k: variant("b", False) for k in FIELDS}}}
        self.files = {}
        self.timeout = self.status = None
        self.ops = []
        self.command = "-"
        self.reject = False
        # The selected methods receive only in-memory substitutes.
        env = dict(CONSTANTS, PROPS=self.props, ROOT="root", CA="ca", V=variant, I="mm",
                   VOICE="voice", VOICE_CTL="ctl", VOICE_TONE="tone", BT_STATUS="bt",
                   print=lambda *a, **k: None,
                   open=lambda path, mode: Stream(path, self),
                   Path=lambda _: SimpleNamespace(read_text=lambda: self.status),
                   time=SimpleNamespace(monotonic_ns=lambda: self.now,
                                        monotonic=lambda: self.now / 1e9),
                   os=SimpleNamespace(path=SimpleNamespace(exists=self.files.__contains__),
                                      environ={}, unlink=self.unlink, replace=self.replace),
                   GLib=SimpleNamespace(timeout_add=self.timer),
                   subprocess=SimpleNamespace(Popen=self.spawn, STDOUT=None))
        exec(CODE, env)
        modemd = env["Modemd"]
        for name, value in CONSTANTS.items():
            setattr(modemd, name, value)
        self.d = d = modemd()
        d.update = lambda root, key, **values: self.props[root][key].update(values)
        d.voice = d.awake = d.bt_request = d.bt_releasing = d.bt_confirming = None
        d.volte_path = d.multi_pending = d.cs_action = None
        d.bt_attempted = d.multi_draining = False
        d.bt_since = 0.0
        d.bus = True
        d.multi_closing, d.cs_closing = set(), set()
        d.calls, d.multi_paths = {}, {}
        d.command = self.record
        d.dtmf, d.dtmf_on, d.dtmf_path = [], False, None

    def timer(self, ms, callback):
        assert self.timeout is None
        self.timeout = (self.now + ms * 1_000_000, callback)

    def record(self, command):
        assert self.command == "-" and command.startswith("raw ")
        self.command = command[4:]

    def replace(self, tmp, target):
        if self.reject:
            raise OSError()
        self.files[target] = self.files.pop(tmp)

    def unlink(self, target):
        if self.reject:
            raise OSError()
        self.files.pop(target)

    def spawn(self, args, **kwargs):
        name = "v" if args[0] == "voice" else "w"
        self.ops.append("+" + name)
        return SimpleNamespace(poll=lambda: None, terminate=lambda: None,
                               wait=lambda timeout: self.ops.append(f"-{name}{int(timeout * 1000)}"))

    def calls(self, spec):
        d = self.d
        paths, _, flags = spec.partition("/")
        d.calls, d.multi_paths, d.volte_path = {}, {}, None
        d.cs_action = "s" in flags
        d.cs_closing = {"x"} if "c" in flags else set()
        d.multi_closing = {"p0"} if "x" in flags else set()
        d.multi_pending = "p0" if "p" in flags else None
        d.multi_draining = "d" in flags
        for i, pair in enumerate(paths.split(",") if paths else []):
            path = f"p{i}"
            self.props[path] = {"mm.Call": {"State": variant("i", int(pair[1]))}}
            d.calls[path] = None
            if pair[0] == "m":
                d.multi_paths[path] = path
            if pair[0] != "c" and not d.volte_path:
                d.volte_path = path
        d.audio()

    def step(self, op, arg, delta=1_000_000):
        self.now += delta
        self.ops.clear()
        self.command = "-"
        d = self.d
        reply = "-"
        if op == "calls":
            self.calls(arg)
        elif op.startswith("Set"):
            self.reject = arg.endswith("!")
            reply = str(int(d.call_audio(op, arg.startswith("1"))))
            self.reject = False
        elif op == "poll":
            token = d.bt_request or d.bt_releasing
            self.status = "" if arg == "-" else f"{token} {arg}" if arg != "stale" else "1 reverted"
            d.bluetooth_poll()
        elif op == "auto":
            d.hfp_headset_connected = lambda: arg == "1"
            d.bt_auto()
        elif op == "keys":
            d.send_dtmf("p0", arg)
            reply = "1"
        elif op == "tick":
            deadline, callback = self.timeout
            assert deadline == self.now
            self.timeout = None
            callback()
        else:
            raise RuntimeError("unknown fixture operation")
        props = "".join(str(int(self.props["root"]["ca"][k].unpack())) for k in FIELDS)
        control = self.files.get("ctl", "-").replace("\n", "/")
        local = int(not (d.bt_request or d.bt_releasing or props[-1] == "1"))
        print(self.now, op, arg, reply, props, control, int("tone" in self.files),
              int(bool(d.dtmf_on)), self.command, "".join(self.ops) or "-", local, sep="\t")


def fresh():
    print("reset")
    return World().step


for kind in "cim":
    for before, after in product(range(8), repeat=2):
        step = fresh()
        step("calls", f"{kind}{before}")
        step("calls", f"{kind}{after}")
        step("calls", "/")

for a, b in product(range(8), repeat=2):
    if a == b == 4:
        continue
    for flags in ("", "p", "px"):
        fresh()("calls", f"m{a},m{b}/{flags}")

for flags in ("", "c", "s", "p", "x", "d"):
    step = fresh()
    step("calls", f"m4/{flags}")
    step("SetBluetooth", "1")

for mute, speaker, enable, fail in product("01", "01", "01", ("", "!")):
    step = fresh()
    step("calls", "c4")
    step("SetMute", mute)
    step("SetSpeaker", speaker)
    step("SetBluetooth", enable + fail)
    step("SetMute", "1!")
    step("SetSpeaker", "1!")
    step("calls", "/")

for release in ("SetBluetooth", "SetSpeaker"):
    for status in ("-", "stale", "active", "reverted", "blocked"):
        step = fresh()
        step("calls", "i4")
        step("SetBluetooth", "1")
        step("SetBluetooth", "1")
        step("poll", "stale")
        step("poll", "active")
        step("SetMute", "1")
        step(release, "0" if release == "SetBluetooth" else "1")
        step("poll", status)
        if status not in ("blocked", "reverted"):
            step("poll", "-")
            step("poll", "reverted")
        if status != "blocked":
            step("calls", "/")

step = fresh()
step("calls", "c4")
step("auto", "0")
step("auto", "1", 2_999_000_000)
step("auto", "1", 1_000_000)
step("poll", "active")
step("SetBluetooth", "0")
step("poll", "reverted")
step("auto", "1", 3_000_000_000)

for kind in "cim":
    step = fresh()
    step("calls", f"{kind}4")
    keys = "0123456789*#abcd"
    step("keys", keys)
    for i in range(len(keys)):
        step("tick", "-", 150_000_000)
        if i < len(keys) - 1:
            step("tick", "-", 100_000_000)
