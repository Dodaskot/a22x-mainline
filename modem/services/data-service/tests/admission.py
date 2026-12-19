"""Synthetic comparison of the original SIM2 PREPARE and direct admission.

The selected functions see an in-memory clock, owner and packet lane.
No modem daemon, external processes, bus library, files or timers run here.
"""
import ast
from itertools import product
from pathlib import Path
from types import SimpleNamespace as NS


SOURCE = (Path(__file__).resolve().parents[2] /
          "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py")
tree = ast.parse(SOURCE.read_bytes(), str(SOURCE))
cls = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "Sim2Data")
names = {"data_choice", "data_owner", "prepare", "require", "connect"}
nodes = [n for n in tree.body + cls.body if isinstance(n, ast.FunctionDef) and n.name in names]
assert {n.name for n in nodes} == names


class Refused(Exception):
    pass


def refuse(*args):
    raise Refused()


def accepted_setup(*args, **kwargs):
    return NS(returncode=0)


blocked = set()
bus = NS(call_sync=lambda *args: NS(unpack=lambda: (":1.5",)))
env = dict(SWITCH="off", RADIO_OFF="flight", DATA_SIM_FILE="choice",
           os=NS(path=NS(exists=lambda p: p in blocked)),
           time=NS(monotonic=lambda: 10), _nm_clock=lambda: 10,
           _read_text=lambda p: str(selected), _NM_OWNER=(),
           GLib=NS(Error=Refused, VariantType=NS(new=lambda t: t),
                   timeout_add_seconds=lambda *a: 1),
           Gio=NS(DBusCallFlags=NS(NO_AUTO_START=1)), _Activation=lambda *a: NS(),
           DataSimRefused=Refused, DATA_ANY=7, data_grant=lambda d, k, v, prev: v,
           BEARER2="bearer", FIREWALL="synthetic", IFACE="synthetic",
           select_family=lambda *a: (("v6", "v4"), 4),
           subprocess=NS(run=accepted_setup), session_addresses=lambda: ("v6", "v4"),
           bearer_config=lambda *a: {}, V=lambda *a: None, print=lambda *a, **k: None)
exec(compile(ast.Module(body=nodes, type_ignores=[]), str(SOURCE), "exec"), env)
Plane = type("Plane", (), {name: env[name] for name in ("prepare", "require", "connect")})

for case in product((1, 2), (1, 2), range(3), range(2), range(2), range(2), range(2)):
    selected, lane, disabled, visible, session, caller, peer_busy = case
    # A one-device fixture can represent a busy peer for direct admission.
    if peer_busy and (lane != 2 or not session):
        continue
    blocked = {0: set(), 1: {"off"}, 2: {"flight"}}[disabled]
    sample = dict(lane=lane-1, phase=5, step=0, want=0)
    d = NS(bus=bus, persim=NS(token=lambda k: 7), owns_bus_name=True, blocked=False,
           connected=lambda: False, session=session, _data_lane=lambda: sample,
           _nm_watch_owner=lambda: True, data_grants=[None, None])
    p = Plane()
    p.owner, p.first_activation, p.settle, p.withdrawn_at = d, True, 2, [-100, -100]
    p.visible, p.connected = lambda: visible, lambda: False
    p.peer_busy, p.refuse = lambda k: peer_busy, refuse
    p.check_prepare, p.refresh, p._set = lambda x: None, lambda: None, lambda **k: None
    if p.prepare(bus, ":1.5" if caller else ":1.7", (7, 0), None):
        result = 1
    else:
        try:
            p.connect()
            result = 2
        except Refused:
            result = 0
    print(*case, result)
