"""Extract the current MM messaging, CB and MMS methods without daemon startup."""
import runpy
import sys
from dataclasses import dataclass
from pathlib import Path
from types import SimpleNamespace

ref = runpy.run_path(str(Path(__file__).resolve().parents[3] / "cb-core/tests/reference.py"))
extract, env, source = ref["extract"], ref["ns"], ref["SOURCE"]
mms = ref["BASE"] / "a22x-modem/a22x_mms.py"
quiet = object()
trace = []


def popen(args, *, stdin, stderr, stdout):
    assert stdin is stderr is stdout is quiet
    assert args == ["a22x-notify", "cell-broadcast", "Екстрене сповіщення (тест)",
                    "CB synthetic private"]
    trace.append("CB")


env.update(MODEM=1, MODEM2=2, I="MM", SMS_PROPS={}, V=lambda _sig, value: value,
           dataclass=dataclass, subprocess=SimpleNamespace(DEVNULL=quiet, Popen=popen),
           NOTIFY_COMMAND=["a22x-notify"], sms_file_lane=lambda f: f.lane,
           os=SimpleNamespace(replace=lambda *_: None))
extract(source, {"sms_received", "message_call", "sms_list", "notify_user", "sms_repeat", "_sms_key"},
        env, "Modemd")
extract(source, {"messages_on", "modems_of", "publish_messages", "message_signal", "own", "lane_of",
                 "check_delete"}, env, "PerSim")
extract(mms, {"MMS_CONTENT_TYPE", "MAX_GROUP_SPAN_NS", "WAP_PUSH", "PushPart", "push_part",
              "_uintvar", "_mms_media", "is_mms_push", "messages"}, env)
extract(mms, {"_withdraw", "deliver"}, env, "Bridge")


class Lines:
    MSG = "MM.Modem.Messaging"
    legacy_sms = False

    def __init__(self, owner):
        self.owner = owner
        self.owner_of = {}
        self.created_on0 = set()

    def exported(self):
        return True


class Collector:
    mm, modem, export_id = "MM", 1, None
    V = staticmethod(env["V"])

    def __init__(self, owner):
        self.owner = owner

    def check(self):
        return True

    def forget(self, _files):
        pass


class MM(ref["Sink"]):
    def __init__(self):
        super().__init__()
        self.sms, self.objects, self._sms_keys = {}, {}, {}
        self.authority, self.outbox = None, []
        self.persim, self.mms = Lines(self), Collector(self)
        self.visible = {}

    def add(self, family, props):
        assert family == "Sms"
        key = len(self.objects) + 1
        self.objects[key] = "Mms" if "Data" in props else "Sms"
        return key

    def remove(self, key):
        del self.objects[key]

    def update(self, slot, iface, *, Messages):
        assert iface == Lines.MSG
        self.visible[slot] = Messages

    def emit(self, slot, iface, event, args):
        key = args[0]
        assert iface == Lines.MSG
        assert (key in self.visible[slot]) == (event == "Added")
        assert args == ((key, True) if event == "Added" else (key,))
        trace.append(f"{slot} {key} {self.objects[key]} {event}")


for cls, names in [
        (MM, "sms_received message_call sms_list notify_user sms_repeat _sms_key"),
        (Lines, "messages_on modems_of publish_messages message_signal own lane_of check_delete"),
        (Collector, "_withdraw deliver")]:
    for name in names.split():
        setattr(cls, name, env[name])


class MessageFile:
    def __init__(self, lane, name):
        self.lane, self.name = lane, name


class Read:
    def mkdir(self, **kw):
        pass

    def __truediv__(self, name):
        return name


env["READ"] = Read()
mm = MM()
metadata = dict(sender="00", time="2026-12-15 12:34:56", tz=0, text="A")
for lane, name in [(0, "a"), (1, "b"), (0, "copy")]:
    if not mm.sms_repeat(MessageFile(lane, name), metadata):
        mm.sms_received([], metadata, "A", lane=lane)
chunk = env["push_part"](bytes.fromhex(sys.argv[1]))
assert chunk is not None
mm.mms.deliver([("held", metadata, chunk, 1)])
mm.mms._withdraw()
for slot in (1, 2):
    mm.message_call(slot, Lines.MSG, "Delete", [slot])
for _ in range(2):
    mm.cb_page(ref["frame"](99, 4380, 0, "CB synthetic private"))
print(*trace, sep="\n")
