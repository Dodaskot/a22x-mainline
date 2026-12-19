"""Extract only pure protocol decisions. All state and clocks are synthetic."""
from itertools import product
from pathlib import Path
from types import SimpleNamespace
import ast
import sys


def load(path):
    definitions = ast.parse(path.read_text(encoding="utf-8")).body
    selected = []
    for node in definitions:
        if isinstance(node, ast.ClassDef) and node.name == "Service":
            selected.extend(item for item in node.body if isinstance(item, ast.FunctionDef)
                            and item.name in ("same_session", "usable", "register"))
        if isinstance(node, ast.ClassDef) and node.name == "UssiDialogs":
            selected.extend(item for item in node.body if isinstance(item, ast.FunctionDef)
                            and item.name == "registered")
    env = dict(ims_session=lambda: network.session, on_lte=lambda: network.lte,
               elapsed=lambda: network.now, co=co, secrets=SimpleNamespace(token_hex=lambda n: "01" * n),
               say=lambda *args: events.append(args), EXPIRES=7200,
               I_=SimpleNamespace(Ims=lambda: ims), random=SimpleNamespace(getrandbits=lambda n: 1),
               log=lambda *_: None, idle_observation=lambda *_: None)
    exec(compile(ast.Module(selected, type_ignores=[]), path.name, "exec"), env)
    return SimpleNamespace(**env)


network = SimpleNamespace()
events = []
co = SimpleNamespace(M={})
ims = SimpleNamespace(pcscf="p", home_plmn="test", register=lambda _: "test")
api = load(Path(sys.argv[1]) / sys.argv[2] / "a22x_ims.py")
cases = [None, (("p", "q"), "local"), (("p", "r"), "local"),
         (("x", "p"), "local"), (("q", "r"), "local"), (("p", "q"), "other")]
service = SimpleNamespace(ims=ims, session=cases[1], valid_until=12)
service.same_session = lambda: api.same_session(service)
for now, registered, lte, idx, grace in product((0, 4, 5, 11, 12, 13), (0, 1), (0, 1), range(6), (0, 5)):
    network.now, network.lte, network.session = now, bool(lte), cases[idx]
    service.registered, service.cs_return_until = bool(registered), grace or None
    print("network", now, registered, lte, idx, grace, int(api.usable(service)))

for home, row in product(("test", "other", None), ("online", "exempt", "disabled", "Online")):
    ims.home_plmn = home
    co.M = {"ussi_by_plmn": {"test": row}}
    events.clear()
    owner = SimpleNamespace(service=service, reset=lambda: None)
    api.registered(owner)
    print("policy", home or "-", row, events[0][-1] if events else "-")

for accepted in (False, True):
    network.session = cases[1]
    events.clear()
    phases = []
    def cp_state(value):
        if value:
            phases.append("confirm")
        return accepted
    co.ims_state = cp_state
    ims.home_plmn = "test"
    co.M = {"ussi_by_plmn": {"test": "online"}}
    service.first = False
    service.marker = SimpleNamespace(begin=lambda: None)
    service.set_lifetime = lambda _: 12
    service.start_reg_events = lambda _: phases.append("subscribe")
    service.ussi = SimpleNamespace(registered=lambda: api.registered(owner))
    try:
        api.register(service)
    except RuntimeError:
        if accepted:
            raise
    print("order", int(accepted), *phases, *[v[0] for v in events])
