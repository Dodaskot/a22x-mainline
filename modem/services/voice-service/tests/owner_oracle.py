"""Replay ordered owner methods and actual private-worker callbacks through D18."""
from pathlib import Path
from runpy import run_path
import sys

module = run_path(str(Path(__file__).with_name("python_oracle.py")))
env = module["env"]
voice, call = "test.Modem.Voice", "test.Call"


class Owner(module["WorkerModel"]):
    ims_registered = False
    cs_closing = None

    def __init__(self, owner, multi):
        self.ims_multi_enabled = multi
        self.resets = 0
        self.commands = []
        super().__init__(owner)
        self.multi_ready = False  # a real worker will publish it separately

    def call_add(self, *args, **kw):
        path = super().call_add(*args, **kw)
        self.update(path, call, StateReason=env["V"]("u", 0))
        return path

    def ussi_reset(self):
        self.resets += 1

    def ims_enabled(self):
        return False  # the external decision denies all fallback attempts

    def ims_send(self, message):
        self.commands.append(message)
        return super().ims_send(message)

    def simulate(self, event):
        lane = self.ims_proc_lane
        op, _, arg = event.partition(" ")
        if op == "ready":
            assert not self.ims_registered
        elif op == "create":
            self.voice_call(lane, voice, "CreateCall", [{"number": arg}])
        elif op in ("Start", "Accept", "Hangup"):
            self.voice_call(int(arg), call, op, [])
        elif op == "HangupAll":
            self.voice_call(lane, voice, op, [])
        else:
            assert op in ("registered", "unregistered", "out", "incoming", "active", "ended", "multi")
            self.ims_event(event)
        states = ";".join(
            f"{self.call_value(p)}:{self.call_value(p,'StateReason')}:{self.call_value(p,'Number')}:"
            f"{int(self.multi_can_hold(p))}" for p in self.calls
        )
        flags = (self.multi_paths.get(self.multi_pending, 0), bool(self.multi_closing),
                 self.multi_draining, self.volte_path or 0, self.call_current() or 0,
                 self.ims_owns_voice(), len(self.persim.calls_on(0)), len(self.persim.calls_on(1)),
                 self.ims_registered)
        return states + "," + ",".join(str(int(v)) for v in flags)


if __name__ == "__main__":
    lane, multi = map(int, sys.argv[1:])
    owner = Owner(lane, bool(multi))
    for line in sys.stdin:
        print(owner.simulate(line.strip()))
