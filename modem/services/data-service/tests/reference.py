"""Run a synthetic lane sequence with exact definitions from the Python daemon.

This extracts only policy functions. All clock, file and service callbacks are
in memory. The daemon itself is never imported.
"""
import ast
from contextlib import nullcontext
from itertools import product
from pathlib import Path
from types import SimpleNamespace as NS


SOURCE = (Path(__file__).resolve().parents[2] /
          "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py")
tree = ast.parse(SOURCE.read_bytes(), str(SOURCE))
modemd = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "Modemd")
needed = {"data_choice", "data_owner", "data_sim_poll", "_sim2_data_card", "_primary_state"}
nodes = [n for n in tree.body + modemd.body
         if isinstance(n, ast.FunctionDef) and n.name in needed]
assert {n.name for n in nodes} == needed

clock = NS(t=0)
blocked = set()
writes = []
inputs = NS()


def write(text):
    writes.append(int(text[0])+1)
    return len(text)


def read(_):
    inputs.reads += 1
    return str(inputs.selected if inputs.reads == 1 or inputs.change != 1
               else 3 - inputs.selected)


def lane():
    inputs.lanes += 1
    return dict(lane=inputs.lane-1, want=inputs.want, step=0, phase=5,
                fail=0, switches=1 + int(inputs.lanes > 1 and inputs.change == 2))


def sample():
    inputs.samples += 1
    ready = inputs.ready and not (inputs.samples > 1 and inputs.change == 3)
    return NS(sample=NS(status="READY" if ready else "WAIT", ps=inputs.ps))


env = dict(time=NS(monotonic=lambda: clock.t),
           os=NS(path=NS(exists=lambda p: p in blocked)),
           open=lambda name, mode: nullcontext(NS(write=write)),
           print=lambda *a, **k: None, _read_text=read, DATA_SIM_FILE="choice",
           RADIO_OFF="flight", SWITCH="disabled", DATA_LANE="lane", IFACE="synthetic",
           slot2_sample_now=sample, LocalSlot2=NS(witness=lambda ev: 9),
           DISABLED=3, CONNECTED=11, REGISTERED=8, SEARCHING=7)
exec(compile(ast.Module(body=nodes, type_ignores=[]), str(SOURCE), "exec"), env)
Owner = type("Owner", (), {name: env[name] for name in needed if name.startswith("_")})

for case in product((0, 1, 2), (1, 2), range(3), range(2), range(2),
                    (0, 2, 6), range(2), range(2), (9, 10), range(5)):
    selected, physical, off, present, ready, ps, resolved, want, elapsed, change = case
    inputs = NS(selected=selected, lane=physical, want=want, change=0, ps=ps,
                ready=ready, reads=0, lanes=0, samples=0)
    blocked = {0: set(), 1: {"disabled"}, 2: {"flight"}}[off]
    d = Owner()
    d.sim2 = NS(profile=NS(card=9, work="resolved" if resolved else "pending"))
    d._sim2_apn = lambda: "1 ip example" if change != 4 else None
    d._data_lane = lane
    d.present = present
    d.connected = lambda: False
    d.session = True
    owner = env["data_owner"](lane())
    primary = d._primary_state(bool(ps), False)
    writes.clear()
    if selected == 2:
        clock.t = 0
        env["data_sim_poll"](d, None)
        assert not writes
    clock.t = elapsed
    inputs.reads = inputs.lanes = inputs.samples = 0
    inputs.change = change
    env["data_sim_poll"](d, None)
    assert len(writes) <= 1
    print(*case, 0 if owner is None else owner+1, primary, writes[0] if writes else 0)
