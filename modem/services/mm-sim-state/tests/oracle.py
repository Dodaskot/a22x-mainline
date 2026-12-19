# SPDX-License-Identifier: MIT
"""Compile six unchanged pinned methods only. No imports from the daemon."""
import ast
from hashlib import sha256
from itertools import product
from pathlib import Path
from types import SimpleNamespace as NS

path = Path.cwd().parent / "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py"
raw = path.read_bytes()
assert sha256(raw).hexdigest() == "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9"
tree = ast.parse(raw)
methods = {"update", "set_present", "sync_primary_sim", "sim_identity",
           "sim2_service_ready", "sim2_home_fallback"}
daemon = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "Modemd")
body = [n for n in daemon.body if isinstance(n, ast.FunctionDef) and n.name in methods]
assert len(body) == len(methods)
labels = next(n for n in tree.body if isinstance(n, ast.Assign)
              and getattr(n.targets[0], "id", None) == "_CARD_LABELS")


class V:
    def __init__(self, _sig, value):
        self.value = value

    def unpack(self):
        return self.value

    def equal(self, other):
        return self.value == other.value


def idle(*_args, **_kwargs):
    pass


def output(kind, *numbers):
    print(kind, *(int(x) for x in numbers))


def new():
    d = Driver()
    env["PROPS"] = {
        "m": {"m": {"Sim": V("", "s"), "SimSlots": V("", ["s"]), "Access": V("", 0),
                     "Signal": V("", 0)}},
        "s": {"i.Sim": {"Active": V("", True), "Imsi": V("", ""),
                       "OperatorIdentifier": V("", ""), "OperatorName": V("", "")}},
    }
    d.present = True
    d.modes_done = False
    d.primary_missing = False
    d._data_removed_ms = None
    d.export = lambda *_: 1
    d.events = []
    d.emit = lambda *_: d.events.append(True)
    d.actions = []
    d.command = lambda *_: d.actions.append(True)
    d.modes = []
    d.set_modes = lambda m, **_: d.modes.append(m)
    d.withdrawals = []
    d._withdraw_internet = lambda: d.withdrawals.append(True)
    d._nm_forget = idle
    d.bus = NS(unregister_object=idle)
    d.cb_done = False
    d.ussd_inv = None
    d.sim_id = 1
    d.ids = []
    d.imsi_received = False
    d.imsi_seq = None
    d.imsi_high = 0
    d.imsi_at = -1e9
    d.sim_lock = lambda: 1
    d._sec_head = lambda: 10
    d.mms = NS(reset=idle)
    d.outbox = d.calls = d.cs_closing = []
    d.multi_paths = d.multi_draining = False
    d.audio = idle
    d.authority = None
    d.sim2 = NS()
    return d


env = dict(V=V, MODEM="m", MODEM2="m2", I="i", MM_MODEM="m", MM_SIM="i.Sim", SIM="s",
           ROOT="r", BEARER="b", XML={"i.Sim": "", "i.Bearer": "", "m": ""},
           MODE_FILE=NS(read_text=lambda: str(mode)),
           time=NS(monotonic_ns=lambda: now * 10**9, monotonic=lambda: now), print=idle,
           GLib=NS(Error=RuntimeError), SIM_STATUS=object(), SEC=object(),
           _read_text=lambda _: "SIM1 READY", _new_events=lambda *_a, **_k: rows,
           slot2_sample_now=lambda: ev, imsi_answer=lambda _: object(),
           home_plmn=lambda _: "00101", operator=lambda _: "", apn_auto=lambda _: permitted)
exec(compile(ast.Module([labels, *body], type_ignores=[]), "<pinned methods>", "exec"), env)
Driver = type("Driver", (), {k: env[k] for k in methods})
now = 4
for mode in (2, 6, 14, 30):
    for seq in range(32):
        d = new()
        d.present = False
        for bit in range(5):
            d.set_present(bool(seq & (1 << bit)))
        output("presence", mode, seq, d.present, len(d.withdrawals), len(d.modes), len(d.events))

states = sorted(env["_CARD_LABELS"] | {"ABSENT", "LOCKED", "PB_INIT_COMPLETE", "INIT_COMPLETE"})
for a, b in product(states, repeat=2):
    d = new()
    one = d.sync_primary_sim(a)
    two = d.sync_primary_sim(b)
    print("tray", a, b, int(one), int(two), int(d.sim_id is not None), len(d.withdrawals))

for first, second, pct in product(range(8), range(8), (0, 25, 100)):
    d = new()
    d.update("m", "m", Access=V("", first))
    d.events.clear()
    changed = d.update("m", "m", Access=V("", second), Signal=V("", pct))
    output("update", first, second, pct, len(changed), len(d.events))

for delay, reg, seq in product((29, 30, 31), (2, 6), range(128)):
    d = new()
    for bit, offset in enumerate((0, 1, delay, 32, 59, 60, 90)):
        now = 4 + offset
        ev = NS(run_ns=10**6, card_event=3, sample=NS(
            epoch=1, status="READY", cs=-1, ps=reg if seq & (1 << bit) else 0))
        d.sim2_service_ready()
    output("service", delay, reg, seq, len(d.actions))

for slot, busy, permitted, other in product((1, 2), repeat=4):
    busy, permitted, other = busy == 1, permitted == 1, other == 1
    d = new()
    d.ussd_inv = object() if busy else None
    p = NS(work="held", card=object(), line=object(), home=None, allowed=None)
    p.publish = lambda _: setattr(p, "home", True)
    d.sim2.profile = p
    f = d.sim_identity if slot == 1 else d.sim2_home_fallback
    rows = []
    now = 4
    f()
    now += 1
    label = "ipc" + str((slot-1) ^ other)
    rows = [(11, ["", "", label, "0a02/2"], object())]
    f()
    output("lookup", slot, busy, permitted, other, len(d.actions),
           d.imsi_received if slot == 1 else bool(p.home))
