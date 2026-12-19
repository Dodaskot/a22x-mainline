"""Synthetic comparison of behavior and the changed BOOT identity contract.

The policy suite gives each implementation the same abstract slot assignments
in its own representation. The wire matrix separately feeds both the same
profile fields. Every intentional difference is independently asserted.

Read the Python definitions with ast, without importing or running the daemon.
Only GLib.Variant is real. The simulated transport has no bus connection.
"""
import ast
from collections import Counter
from contextlib import nullcontext
import hashlib
from itertools import product
from pathlib import Path
import re
import subprocess
import sys
from types import SimpleNamespace as NS
from typing import NamedTuple

from gi.repository import GLib

SOURCE = Path(__file__).absolute().parents[2] / "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py"
V = GLib.Variant
OWNER = ":1.19"
DEVICE = "/org/freedesktop/NetworkManager/Devices/3"
OTHER = "/org/freedesktop/NetworkManager/Devices/5"
ACTIVE = "/org/freedesktop/NetworkManager/ActiveConnection/4"
PROFILE = "/org/freedesktop/NetworkManager/Settings/7"
UUID = "00000000-0000-0000-0000-000000000033"


def reference(source=SOURCE):
    nodes = ast.parse(source.read_bytes(), str(source)).body
    names = {
        "_NMIncomplete", "_NMRefused", "_nm_need", "_nm_values", "_nm_field", "_nm_paths",
        "_NMProfile", "_NMLink", "_nm_profile", "_nm_snapshot", "_nm_choice",
        "_nm_preparing2", "_nm_still_preparing", "_nm_walk", "data_choice", "data_owner",
    }
    methods = {
        "_data_lane", "_primary_state", "_fresh_primary_data", "_nm_stamp", "nm_gsm",
        "_nm_run", "_nm_start", "_nm_forget", "data_sim_poll", "_sim2_apn",
    }
    constants = {
        "IFACE", "ROOT", "I", "MODEM2", "LOCKED", "NMDEV_PORTS", "NMDEV_SIM_IDS",
        "_NM", "_NM_ROOT", "_NM_SETTINGS", "_NM_ACTIVE", "_NM_DBUS", "_NM_OWNER",
        "GCC_METRIC_HIGH", "DATA_HOME", "_INIT_LABELS", "_CARD_ROW", "APN_TYPES",
    }
    selected = []
    for node in nodes:
        if isinstance(node, ast.Assign):
            target = node.targets[0]
            key = target.elts[0].id if isinstance(target, ast.Tuple) else getattr(target, "id", None)
            if key in constants:
                selected.append(node)
        if isinstance(node, (ast.ClassDef, ast.FunctionDef)) and node.name in names:
            selected.append(node)
        if isinstance(node, ast.ClassDef) and node.name == "Modemd":
            selected.extend(m for m in node.body if isinstance(m, ast.FunctionDef) and m.name in methods)
    clock = NS(t=0)
    files = {}
    blocked = set()
    def read(key):
        value = files.get(key)
        if value is None:
            raise FileNotFoundError
        if isinstance(value, Exception):
            raise value
        return value

    env = dict(NamedTuple=NamedTuple, re=re, V=V, GLib=GLib,
               Gio=NS(DBusCallFlags=NS(NO_AUTO_START=1)), print=lambda *a, **k: None,
               os=NS(path=NS(exists=lambda p: p in blocked or p.endswith("/ifalias"))),
               time=NS(monotonic=lambda: clock.t, monotonic_ns=lambda: int(clock.t*1_000_000_000)),
               _nm_clock=lambda: clock.t, _read_text=read,
               DATA_SIM_FILE="choice", DATA_LANE="lane", STATE="status", SIM_STATUS="cards",
               SWITCH="off", RADIO_OFF="flight", MM_MODEM="modem", MM_SIM="sim", MM_3GPP="network",
               session_addresses=lambda: (None, "test-alias"), apn_auto=lambda home: (6, "example", "", ""))
    exec(compile(ast.Module(body=selected, type_ignores=[]), str(source), "exec"), env)
    assert (names | methods | constants) <= env.keys()
    env["PROPS"] = {}
    return env, type("Reference", (), {k: env[k] for k in methods}), clock, files, blocked


M, Reference, CLOCK, FILES, BLOCKED = reference()
P = M["PROPS"]
ROOT = M["_NM_ROOT"]
MODEM, SIM, BEARER = M["MODEM"], M["SIM"], M["BEARER"]
MODEM2, SIM2 = M["MODEM2"], M["SIM2"]
PORTS, IDS = M["NMDEV_PORTS"], M["NMDEV_SIM_IDS"]
INCOMPLETE = (M["_NMIncomplete"], M["_NMRefused"])


def drive(generator, reply):
    answer = None
    while True:
        try:
            op = generator.send(answer)
        except StopIteration as end:
            return end.value
        answer = reply(*op[:5])


def choice(a, b, fault, wire=None):
    paths = [PROFILE, ROOT + "/Settings/12"]
    if fault == "duplicate":
        paths[1] = paths[0]
    elif fault == "path":
        paths[0] = "/unexpected"
    counts = Counter()

    def reply(_owner, path, _iface, method, _args):
        counts[path, method] += 1
        if method == "GetNameOwner":
            return V("s", ":1.31" if fault == "owner" and counts[path, method] == 2 else OWNER)
        if method == "ListConnections":
            return V("ao", paths)
        if method == "GetAll":
            edited = fault == "edit" and path == PROFILE and counts[path, method] == 2
            return V("a{sv}", {"VersionId": V("t", 6 if edited else 5)})
        assert method == "GetSettings"
        flags = (a, b)[paths.index(path)]
        sim = ("", *IDS, "unknown")[flags & 3]
        device, port, sim = wire if wire is not None and path == PROFILE else ("", "", sim)
        return V("a{sa{sv}}", {
            "connection": {"type": V("s", "gsm"), "autoconnect": V("b", bool(flags & 4)),
                           "interface-name": V("s", port)},
            "gsm": {"sim-id": V("s", sim), "device-id": V("s", device)},
            "ipv4": {"route-metric": V("x", 1040 if flags & 8 else 1050)},
        })
    try:
        selected, enabled, bound = drive(M["_nm_choice"](IDS), reply)
    except INCOMPLETE:
        return "error"
    return " ".join((selected or "-", *("-" if x is None else str(int(x)) for x in enabled),
                     *(p.rsplit("/", 1)[1] if p else "-" for p in bound)))


def local(slot):
    modem, sim = ((MODEM, SIM), (MODEM2, SIM2))[slot]
    return {
        modem: {"modem": {
            "DeviceIdentifier": V("s", "test-radio"), "PrimaryPort": V("s", PORTS[slot]),
            "Sim": V("o", sim), "SimSlots": V("ao", [sim]), "PrimarySimSlot": V("u", 1),
            "UnlockRequired": V("u", 1), "Bearers": V("ao", [BEARER]),
        }, "network": {"OperatorCode": V("s", "test-network")}},
        sim: {"sim": {"SimIdentifier": V("s", IDS[slot]), "OperatorIdentifier": V("s", "test-home"),
                      "Active": V("b", True)}},
        BEARER: {M["I"] + ".Bearer": {"Interface": V("s", M["IFACE"])}},
    }


class Replies:
    """GetAll and GetSettings projections only. Directed actions are counted."""
    def __init__(self, slot, field="ok", inactive=False, reason=0):
        self.slot = slot
        self.field = field
        self.inactive = inactive
        self.reason = reason
        self.version = {"version": 3, "zero": 0}.get(field, 2)
        self.action = "watch"

    def call_sync(self, *args):
        value = self.reply(*args[:5])
        return GLib.Variant.new_tuple(value)

    def reply(self, _owner, path, _iface, method, args):
        f, k = self.field, self.slot
        if method == "GetNameOwner":
            return V("s", ":1.99" if f == "owner" else OWNER)
        if method in ("ActivateConnection", "DeactivateConnection"):
            self.action = "up" if method == "ActivateConnection" else "down"
            return None
        if method == "GetSettings":
            if f == "during":
                self.version += 1
            sim = {"other": "other", "none": "", "unpinned": ""}.get(f, IDS[k])
            return V("a{sa{sv}}", {
                "connection": {"type": V("s", "gsm"), "autoconnect": V("b", f != "auto"),
                               "uuid": V("s", "bad" if f == "uuid" else UUID)},
                "gsm": {"sim-id": V("s", sim), "home-only": V("b", f == "home")},
            })
        assert method == "GetAll"
        if path == ROOT:
            return V("a{sv}", {
                "NetworkingEnabled": V("b", True), "WwanEnabled": V("b", f != "wwan"),
                "WwanHardwareEnabled": V("b", True),
                "Devices": V("ao", [OTHER, DEVICE] if f in ("both", "unpinned") else [DEVICE]),
                "ActiveConnections": V("ao", [] if self.inactive else [ACTIVE]),
            })
        if path == PROFILE:
            return V("a{sv}", {"VersionId": V("t", self.version)})
        if path == ACTIVE:
            return V("a{sv}", {
                "State": V("u", 3 if f == "stage" else (1 if k else 2)),
                "Type": V("s", "gsm"), "Uuid": V("s", UUID),
                "Connection": V("o", PROFILE), "Devices": V("ao", [DEVICE]),
            })
        assert path in (OTHER, DEVICE)
        if args.unpack()[0].endswith(".Device.Modem"):
            other = path == OTHER or f == "id"
            return V("a{sv}", {"DeviceId": V("s", "test-different" if other else "test-radio")})
        state = 20 if f == "type" else 30 if self.inactive else 40 if k else 100
        return V("a{sv}", {
            "Interface": V("s", "other" if path == OTHER or f == "port" else PORTS[k]),
            "Udi": V("s", "other" if path == OTHER or f == "udi" else (MODEM, MODEM2)[k]),
            "DeviceType": V("u", 8), "State": V("u", state), "StateReason": V("(uu)", (state, self.reason)),
            "Managed": V("b", f != "managed"), "Autoconnect": V("b", True),
            "ActiveConnection": V("o", "/" if self.inactive else ACTIVE),
            "AvailableConnections": V("ao", [PROFILE]),
            "IpInterface": V("s", "other" if f == "ip" else "" if self.inactive else M["IFACE"]),
        })


def prepare(field, home, last):
    def proof(replies):
        return drive(M["_nm_preparing2"](OWNER, local(1), 1 if home else 7), replies.reply)
    try:
        saved = proof(Replies(1))
        second = proof(Replies(1, "ok" if last else field))
        return int(saved == second and M["_nm_still_preparing"](Replies(1, field), second))
    except INCOMPLETE:
        return 0


def recover(mode, field, reason, resumed):
    d = Reference()
    d.sim_prev = "READY"
    d.owns_bus_name = d.present = True
    d._internet_held = lambda: False
    d.sim2 = None
    d.data2 = NS(connected=lambda: False)
    d.mms = NS(context=None, request=None)
    P.update(local(0))
    FILES.update(choice="1", lane="lane=0 phase=5 step=0 want=0 fail=0 switches=0",
                 cards="SIM1 READY events=3 latest=READY query=READY\nSIM2 READY\n")
    BLOCKED.clear()

    def run(kind, replies):
        d._data_publication_revision = 10 if kind == "watch" else 11
        d.session = kind != "down"
        d.connected = lambda: kind == "watch"
        FILES["status"] = ("t_first=10 stop=0 finished=0 error=0 blocked=0 registered=1 state=2 pdn=" +
                           ("5" if d.session else "0"))
        drive(d._nm_run(kind), replies.reply)
        return replies.action

    try:
        if mode != "watch":
            run("watch", Replies(0))
            if resumed:
                run("down", Replies(0))
        return run(mode, Replies(0, field, mode == "up", reason))
    except INCOMPLETE:
        return "error"


def poll(ticks):
    d = Reference()
    d.sim2 = NS(profile=NS(home="test-home"))
    d.data2 = None
    d.session = d.present = True
    d.connected = lambda: False
    result = []
    opened = []

    def store(path, mode):
        assert (path, mode) == ("lane", "w")
        return nullcontext(NS(write=lambda value: opened.append("1" if value == "0" else "2")))

    def start(*args, **kwargs):
        opened.append("c")
        return NS(poll=lambda: 0)

    M.update(open=store, subprocess=NS(Popen=start, DEVNULL=None))
    for moment, choice, lane, generation, registered, off, want, fail in ticks:
        CLOCK.t = moment / 1000
        FILES["choice"] = str(choice)
        FILES["lane"] = f"lane={lane-1} phase=5 step=0 want={want} fail={fail} switches=0"
        BLOCKED.clear()
        if off:
            BLOCKED.add("off")
        d._sim2_data_card = lambda: generation if registered else None
        opened.clear()
        d.data_sim_poll({})
        assert len(opened) <= 1
        result.append(opened[0] if opened else ".")
    return "".join(result)


def cases():
    for s, slot, phase, want, step in product(
            ["missing", "fault", "", "1", " 2 ", "3", "2 1", "0"], range(3), [4, 5], range(2), range(2)):
        FILES["choice"] = {"missing": None, "fault": PermissionError()}.get(s, s)
        raw = f"lane={slot} phase={phase} want={want} step={step} switches=0 fail=0"
        for extra in ("", " lane=0", " ignored=1"):
            FILES["lane"] = raw + extra
            lane = Reference()._data_lane()
            values = M["data_choice"](), lane["lane"] if lane else None, M["data_owner"](lane)
            yield ("lane", s, FILES["lane"]), " ".join("-" if x is None else str(x+1) for x in values)

    for off, reg, up, per_sim in product(range(2), repeat=4):
        BLOCKED.clear()
        if off:
            BLOCKED.add("off")
        d = Reference()
        d.data2 = object() if per_sim else None
        yield ("primary", off, reg, up, per_sim), d._primary_state(reg, up)

    for removed, now, first, up, reg, state in product(
            [104, 105], [109, 110, 150, 2**32], [100, 0, 2**32], [8, 9], [0, 1], [1, 2, 6]):
        d = Reference()
        d.primary_missing = False
        d._data_removed_ms = removed
        d.sim_prev = "READY"
        CLOCK.t = now/1000
        status = dict(t_first=first, t_def=5, t_act=7, t_cfg=8, t_up=up, registered=reg, state=state,
                      stop=0, finished=0, error=0, blocked=0, pdn=5)
        raw = " ".join(f"{k}={v}" for k, v in status.items())
        yield ("fresh", removed, now, raw), int(d._fresh_primary_data(status))

    CLOCK.t = 0
    for a, b in product(range(16), repeat=2):
        yield ("choice", a, b, "ok"), choice(a, b, "ok")
    for a, fault in product(range(16), ["edit", "owner", "duplicate", "path"]):
        yield ("choice", a, 13, fault), choice(a, 13, fault)

    fields = ("ok", "wwan", "managed", "auto", "owner", "version", "zero", "ip", "type", "stage",
              "uuid", "other", "none", "both", "unpinned", "home", "id", "port", "udi")
    for field, home, last in product((*fields, "during"), range(2), range(2)):
        yield ("prepare", field, home, last), prepare(field, home, last)
    for mode, field, reason in product(["watch", "up", "down"], fields, (0, 25, 39, 50)):
        for resumed in range(1 if mode == "watch" else 2):
            yield ("recover", mode, field, reason, resumed), recover(mode, field, reason, resumed)

    for registration, off, want, generation, failures in product([0, 1], [0, 1], [0, 1], [1, 2], [0, 2]):
        ticks = [
            (100000, 2, 1, 1, 1, 0, 0, 0),
            (109000, 2, 1, generation, registration, off, want, 0),
            (110000, 2, 1, generation, 1, 0, 0, 0),
            (119000, 2, 1, generation, 1, 0, 0, 0),
            (120000, 2, 1, generation, 1, 0, 0, 0),
            (121000, 2, 2, generation, 1, 0, 1, 0),
            (123000, 2, 2, generation, 1, 0, 0, 0),
            (143000, 2, 2, generation, 0, 0, 0, 0),
            (163000, 2, 2, generation, 0, 0, 0, 0),
            (183000, 2, 2, generation, 0, 0, 0, 0),
            (184000, 1, 2, generation, 0, 0, 0, failures),
            (240000, 1, 2, generation, 0, 0, 0, failures),
        ]
        raw = ",".join("/".join(map(str, tick)) for tick in ticks)
        yield ("poll", raw), poll(ticks)


def wire_cases():
    for device, port, sim in product(["", "a22x-modem", "a22x-slot2", "foreign"],
                                     ["", *PORTS, M["IFACE"]], ["", *IDS, "foreign"]):
        yield ("wire", device, port, sim), choice(12, 0, "ok", (device, port, sim))


def identity_expected(args):
    _, device, port, sim = args
    if not sim and (device, port) == ("a22x-modem", "a22x-sim1"):
        return "1 1 - 7 -"
    if not sim and (device, port) == ("a22x-slot2", "a22x-sim2"):
        return "2 - 1 - 7"
    return "- - - - -"


def main():
    rows = [*cases(), *wire_cases()]
    feed = "".join("\t".join(map(str, args)) + "\n" for args, _ in rows)
    # This process is the test oracle only. All other transport is simulated.
    got = subprocess.run(sys.argv[1:], input=feed, text=True, capture_output=True, check=True).stdout.splitlines()
    assert len(got) == len(rows), (len(got), len(rows))
    # A changed final Interface and an unpinned primary watch formerly
    # succeeded. Each now requires a rejection, including the exact old value.
    changed = {
        ("prepare", "port", 0, 1): ("1", "0"),
        ("prepare", "port", 1, 1): ("1", "0"),
        ("recover", "watch", "none", 0, 0): ("watch", "error"),
    }
    delta = Counter()
    mismatch = []
    for (args, reference), actual in zip(rows, got):
        old = str(reference)
        if args[0] == "wire":
            wanted = identity_expected(args)
            if wanted != old:
                delta["wire"] += 1
        elif args in changed:
            original, wanted = changed[args]
            assert old == original
            delta["policy"] += 1
        else:
            wanted = old
        if actual != wanted:
            mismatch.append((args, wanted, actual))
    assert delta == {"wire": 34, "policy": 3}, delta
    print("intentional_differences", dict(delta))
    print("python_reference_sha256", hashlib.sha256(SOURCE.read_bytes()).hexdigest())
    print("synthetic_evidence_sha256", hashlib.sha256((feed + "\n".join(got)).encode()).hexdigest())
    print("counts", dict(Counter(args[0] for args, _ in rows)))
    if mismatch:
        for problem in mismatch[:12]:
            print("mismatch", problem)
        raise SystemExit(f"FAILED {len(mismatch)}/{len(rows)}")
    print(f"PASS {len(rows)}/{len(rows)}")


if __name__ == "__main__":
    main()
