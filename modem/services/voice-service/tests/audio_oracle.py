"""D18 audio and call_audio with private control files, helper and clock doubles."""
import io
from pathlib import Path
from runpy import run_path
from types import SimpleNamespace
import sys

owner_module = run_path(str(Path(__file__).with_name("owner_oracle.py")))
env = owner_module["env"]
fields = "Speaker Mute BluetoothRequested BluetoothActive BluetoothBlocked".split()


class Stream(io.StringIO):
    def __init__(self, path, owner):
        super().__init__()
        self.path, self.owner = path, owner

    def close(self):
        if not self.closed:
            if self.path == "tone":
                assert self.getvalue() == "ringback\n"
                self.owner.log.append("+r")
            self.owner.files[self.path] = self.getvalue()
        super().close()


class Audio(owner_module["Owner"]):
    def __init__(self, lane, multi):
        self.log = []
        self.files = {}
        self.now_ns = 1_000_000_000
        self.reject = False
        self.status = ""
        self.token = None
        super().__init__(lane, multi)
        env.update(ROOT="root", CA="ca", VOICE_CTL="ctl", VOICE_TONE="tone", VOICE="voice",
                   BT_STATUS="bt", open=self.stream, Path=self.status_path,
                   os=SimpleNamespace(path=SimpleNamespace(exists=self.files.__contains__),
                                      unlink=self.unlink, replace=self.replace),
                   time=SimpleNamespace(monotonic_ns=lambda: self.now_ns,
                                        monotonic=lambda: self.now_ns / 1e9),
                   subprocess=SimpleNamespace(Popen=self.spawn, STDOUT=None))
        env["PROPS"]["root"] = {"ca": {k: env["V"]("b", False) for k in fields}}
        self.voice = self.awake = self.bt_request = self.bt_releasing = self.bt_confirming = None
        self.bt_attempted = False
        self.bt_since = 0

    def stream(self, path, mode):
        assert mode == "w" and path in ("ctl.new", "tone", "/run/a22x-voice.txt")
        return Stream(path, self)

    def status_path(self, path):
        assert path == "bt"
        return SimpleNamespace(read_text=lambda: self.status)

    def replace(self, path, target):
        assert (path, target) == ("ctl.new", "ctl")
        value = self.files[path]
        self.log.append(("!" if self.reject else "+") + value.replace("\n", "/"))
        if self.reject:
            raise OSError()
        self.files[target] = self.files.pop(path)

    def unlink(self, path):
        assert path in ("ctl", "tone")
        self.log.append("-r" if path == "tone" else "!c" if self.reject else "-c")
        if self.reject:
            raise OSError()
        del self.files[path]

    def spawn(self, args, **_kw):
        if args[0] == "voice":
            assert args == ["voice", "run", "earpiece"]
            name = "v"
        else:
            assert args == ["systemd-inhibit", "--what=sleep:idle", "--who=A22x",
                            "--why=call", "--mode=block", "sleep", "infinity"]
            name = "w"
        self.log.append("+" + name)
        return SimpleNamespace(poll=lambda: None, terminate=lambda: None,
                               wait=lambda timeout: self.log.append(f"-{name}{int(timeout * 1000)}"))

    def step(self, event):
        self.log.clear()
        self.now_ns += 1_000_000
        self.reject = event.startswith("!")
        event = event.removeprefix("!")
        reply = "-"
        if event[:2] in ("m0", "m1", "s0", "s1", "b0", "b1"):
            method = {"m": "SetMute", "s": "SetSpeaker", "b": "SetBluetooth"}[event[0]]
            reply = str(int(self.call_audio(method, event[1] == "1")))
            if self.bt_request:
                self.token = self.bt_request
        elif event in ("ack", "clear", "stale", "blocked", "probe", "expire", "edge"):
            self.now_ns += {"expire": 11_001_000_000, "edge": 10_999_000_000}.get(event, 0)
            self.status = {"ack": f"{self.token} active", "clear": f"{self.token} reverted",
                           "stale": "1 active", "blocked": f"{self.token} blocked"}.get(event, "")
            self.bluetooth_poll()
        else:
            if event == "switch":
                self.voice_call(self.ims_proc_lane, "test.Modem.Voice", "HoldAndAccept", [])
            elif event != "sync":
                self.simulate(event)
            # Apply one complete batch at an explicit media synchronization point.
            env["Modemd"].audio(self)
        props = env["PROPS"]["root"]["ca"]
        flags = "".join(str(int(props[k].unpack())) for k in fields)
        helpers = f"{int(bool(self.voice))}{int(bool(self.awake))}{int('tone' in self.files)}"
        control = self.files.get("ctl", "-").replace("\n", "/")
        return ",".join((reply, flags, helpers, control, ";".join(self.log)))


signals = {
    "draft": "create +5555", "start": "Start 1", "ring": "out 1 ringing",
    "live": "out 1 active", "end": "out 1 ended remote", "busy": "out 1 ended busy",
    "group": "multi 1-50 active", "wait": "multi 2-51 waiting +555",
    "held": "multi 1-50 held", "other": "multi 2-51 active", "fail": "multi 2-51 failed",
    "one": "multi 1-50 ended local", "two": "multi 2-51 ended local", "done": "multi done",
    "mt": "incoming +555", "answer": "Accept 1", "talk": "active", "bye": "Hangup 1",
    "all": "HangupAll", "ready": "multi ready", "up": "registered"
}
paths = [
    "sync b1 draft b1 start b1 ring sync live m1 s1 s0 m0 end",
    "draft start ring busy", "mt b1 answer talk m1 s1 bye",
    "draft start live b1 b1 stale ack s1 probe clear b1 ack b0 probe clear m1 end",
    "draft start live b1 ack m1 b0 probe clear s1 s0 end",
    "draft start live !m1 !s1 !b1 b1 ack !s1 !m1 b0 probe clear end",
    "draft start live b1 edge expire clear end",
    "draft start live b1 ack end", "draft start live b1 end",
    "draft start live group b1 ack wait probe clear b1 switch held other b1 one b1 ack all b1 two done",
    "draft start live group wait switch fail all two one done",
    "draft start live group wait one switch b1 other b1 ack two done",
    "draft start live group wait switch held two one done",
    "draft start live group wait held one switch fail two done",
    "mt answer talk b1 stale ack b0 probe stale clear bye",
    "mt answer talk s1 m1 !s0 !m0 s0 m0 bye",
    "mt answer talk b1 blocked b1 bye",
    "mt answer talk b1 b0 probe expire b1 bye",
]
for first in ("m1", "s1", "b1"):
    for second in ("m1", "m0", "s1", "s0", "b1", "b0"):
        paths.append(f"draft start live {first} {second} end")


if __name__ == "__main__":
    if len(sys.argv) > 1:
        model = Audio(int(sys.argv[1]), bool(int(sys.argv[2])))
        for row in sys.stdin:
            print(model.step(row.strip()))
    else:
        for lane in (0, 1):
            for case, path in enumerate(paths):
                model = Audio(lane, True)
                for i, label in enumerate(("ready up " + path).split()):
                    result = model.step(signals.get(label, label))
                    print("Y", lane, case, i, label, result, sep="|")
