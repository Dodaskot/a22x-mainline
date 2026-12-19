"""Synthetic connect oracle. Compile just the original pure functions and
the two original connect methods. No daemon import, process or device I/O.
"""
import ast
from pathlib import Path
from types import SimpleNamespace


ROOT = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
SOURCE = ROOT / "a22x-d17-auto-v1/a22x-modemd.py"
TREE = ast.parse(SOURCE.read_bytes(), str(SOURCE))
ALIASES = ("fixture ::", "fixture :: v4=192.0.2.1 dns4=192.0.2.53",
           "fixture 2001:db8::1", "fixture 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53")


def extract(nodes, scope):
    exec(compile(ast.Module(body=nodes, type_ignores=[]), str(SOURCE), "exec"), scope)


def baseline():
    names = {"session_addresses", "select_family", "bearer_config", "data_owner", "data_grant"}
    scope = dict(IP4=1, IP6=2, IP_DUAL=4, IP_ANY=0xffffffff, DATA_ANY=7, IFACE="a22x0",
                 BEARER="first", BEARER2="second", FIREWALL="fixture-firewall", I="test",
                 DataSimRefused=type("DataSimRefused", (RuntimeError,), {}),
                 PROPS={key: {"test.Bearer": {"Connected": SimpleNamespace(unpack=lambda: False)}}
                        for key in ("first", "second")},
                 V=lambda _, value: value, print=lambda *a, **k: None)
    extract([n for n in TREE.body if isinstance(n, ast.FunctionDef) and n.name in names], scope)
    parse = scope["session_addresses"]
    connect = []
    for cls in ("Modemd", "Sim2Data"):
        owner = next(n for n in TREE.body if isinstance(n, ast.ClassDef) and n.name == cls)
        extract([next(n for n in owner.body if isinstance(n, ast.FunctionDef) and n.name == "connect")], scope)
        connect.append(scope["connect"])
    return scope, parse, connect


def vectors():
    scope, parse, connect = baseline()
    for slot in (0, 1):
        for index, alias in enumerate(ALIASES):
            for requested in (0, 1, 2, 4, 0xffffffff):
                for scenario in ("ok", "firewall", "already-set", "lost", "switched"):
                    log, publication = [], {}

                    def run(argv, *, check):
                        assert not check
                        if argv == ["sh", scope["FIREWALL"]]:
                            log.append("F")
                            return SimpleNamespace(returncode=int(scenario == "firewall"))
                        assert argv == ["ip", "link", "set", "dev", "a22x0", "addrgenmode", "none"]
                        log.append("I")
                        return SimpleNamespace(returncode=int(scenario == "already-set"))

                    def session():
                        return parse("fixture ::") if "I" in log and scenario == "lost" else parse(alias)

                    def require(k):
                        assert k == slot

                    def refuse(k, reason):
                        require(k)
                        raise scope["DataSimRefused"](reason)

                    def publish(v6, v4, dns, family):
                        publication.update(scope["bearer_config"](v6, v4, dns, family))

                    def lane():
                        k = 1 - slot if scenario == "switched" and "I" in log else slot
                        return dict(lane=k, phase=5, step=0, want=0)

                    scope.update(session_addresses=session, subprocess=SimpleNamespace(run=run),
                                 data_choice=lambda: slot, dns64_resolvers=lambda: ("2001:db8::53",))
                    first = SimpleNamespace(session=True, data_grants=[None, None],
                                            _internet_held=lambda: False, _nm_forget=lambda: None,
                                            _data_lane=lane, _publish_internet=publish, poll=lambda: None)
                    second = first.data2 = SimpleNamespace(owner=first, visible=lambda: True, require=require,
                                                            refuse=refuse, _set=publication.update, refresh=lambda: None)
                    try:
                        connect[slot]((first, second)[slot], ip_type=requested)
                    except scope["DataSimRefused"]:
                        assert not publication
                    except RuntimeError as err:
                        assert err.args == ("the firewall could not be set up",)
                        assert not publication
                    family = publication.get("Properties", {}).get("ip-type", 0)
                    dns = int("dns1" in publication.get("Ip6Config", {}))
                    yield slot + 1, index, requested, scenario, "".join(log) or "-", family, dns


if __name__ == "__main__":
    for vector in vectors():
        print(*vector)
