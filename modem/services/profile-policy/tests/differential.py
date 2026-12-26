"""Synthetic-only comparison with selected sim2_profile.py definitions.

No daemon imports, bus, timer, profile files or device access. The fake transport
records the original reader's requests for the native operation to replay.
"""
import ast
from collections import Counter
from copy import deepcopy
from functools import lru_cache
import hashlib
from itertools import product
import json
from pathlib import Path
import random
import re
import subprocess
import sys
from types import SimpleNamespace
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/lib/sim2_profile.py"
P = "/org/freedesktop/NetworkManager/Settings/"
OWNER = ":1.19"
DEVICE = "fixture"
HOME = "00101"
CARD = "0000000000"
ROLE = "org.a22x.role"


def reference():
    nodes = ast.parse(SOURCE.read_bytes(), str(SOURCE)).body
    names = {"accepted", "policy_read", "ReadSettings", "networks", "marked", "auto", "prefer"}
    body = [
        n for n in nodes
        if isinstance(n, (ast.ClassDef, ast.FunctionDef)) and n.name in names
        or isinstance(n, ast.Assign) and getattr(n.targets[0], "id", None) in {"VALUE", "MARKER"}
    ]
    assert len(body) == len(names) + 2
    env = dict(
        re=re, ET=ET, lru_cache=lru_cache,
        Path=lambda data: SimpleNamespace(read_bytes=lambda: data),
        GLib=SimpleNamespace(Variant=lambda t, v: v, VariantType=SimpleNamespace(new=str), Error=ValueError),
        Gio=SimpleNamespace(DBusCallFlags=SimpleNamespace(NO_AUTO_START=1)),
    )
    exec(compile(ast.Module(body, []), str(SOURCE), "exec"), env)
    return SimpleNamespace(**env)


ref = reference()
BASE = {
    "connection": {"type": "gsm"},
    "gsm": {"auto-config": True, "sim-operator-id": HOME},
    "ipv4": {"method": "auto"},
    "ipv6": {"method": "auto"},
    "user": {"data": {}},
}
AUTO = deepcopy(BASE)
AUTO["gsm"] = {"auto-config": True, "device-id": DEVICE}
AUTO["connection"]["autoconnect"] = False
AUTO["user"]["data"][ref.MARKER] = ref.VALUE
CTX = (DEVICE, "", HOME, "", "", False, None)


def encode(items):
    def fmt(x):
        if x is None:
            return "-"
        return str(int(x)) if type(x) is bool else str(x)
    return ",".join(map(fmt, items))


def project(v):
    c = v.get("connection", {})
    g = v.get("gsm", {})
    a, b = [v.get(ip, {}) for ip in ("ipv4", "ipv6")]
    user = v.get("user", {}).get("data", {})
    return encode([
        c.get("type"), c.get("interface-name", ""), c.get("autoconnect"),
        c.get("autoconnect-priority", 0), any(c.get(k) for k in ("controller", "master", "secondaries")),
        *(g.get(k, "") for k in ("device-id", "sim-id", "sim-operator-id", "network-id")),
        *(g.get(k, False) for k in ("home-only", "auto-config", "initial-eps-bearer-configure")),
        g.get("apn"),
        *(bool(g.get(k)) for k in ("initial-eps-bearer-apn", "device-uid", "username", "password", "number")),
        a.get("method", ""), a.get("never-default", False),
        b.get("method", ""), b.get("never-default", False),
        user.get(ref.MARKER), user.get(ROLE),
    ])


def preferred(ctx, profiles):
    rows = {str(i): v for i, v in enumerate(profiles)}
    device, _, home, _, _, roaming, _ = ctx
    kind, path = ref.prefer(rows, *ctx)
    chosen = ref.accepted(rows, device, home, roaming)
    result = encode((kind, path, rows[path]["gsm"].get("home-only", False))) if path is not None else kind
    flags = "".join(f"{int(ref.marked(v))}{int(ref.auto(v, device))}" for v in profiles)
    return ["P", encode(ctx), *map(project, profiles)], "|".join((flags, result, encode(chosen) if chosen else "-"))


def changed(v, section, field, value):
    out = deepcopy(v)
    target = out["user"]["data"] if section == "data" else out[section]
    if value is None:
        target.pop(field, None)
    else:
        target[field] = value
    return out


def profile_cases():
    fields = {
        "gsm": {
            "device-id": [DEVICE, "other", "", None],
            "sim-operator-id": [HOME, "001002", "", None],
            "sim-id": [CARD, "0000000001", "", None],
            "network-id": [HOME, "00102", "", None],
            "apn": ["", "ims", "MMS.demo", "sOs", "xcap", "Emergency.1", "fixture", "imsx", None],
            **{k: [True, False, None] for k in ("auto-config", "home-only", "initial-eps-bearer-configure")},
            **{k: ["", "x", None] for k in ("initial-eps-bearer-apn", "username", "password", "device-uid", "number")},
        },
        "connection": {
            "type": ["gsm", "wifi", None],
            "autoconnect": [False, True, None],
            "autoconnect-priority": [-2**31, -1, 0, 1, 2**31-1],
            "interface-name": ["", "port", "other"],
            "controller": ["", "linked"], "master": ["", "linked"], "secondaries": [[], ["x"]],
        },
        "data": {ref.MARKER: [ref.VALUE, "other", None], ROLE: ["internet", "", "voice", None]},
        **{k: {"method": ["auto", "manual", "disabled", "ignore", None],
               "never-default": [True, False, None]} for k in ("ipv4", "ipv6")},
    }
    mutations = [(s, k, v) for s, props in fields.items() for k, values in props.items() for v in values]
    for base, change in product([BASE, AUTO], mutations):
        v = changed(base, *change)
        for group in [[v], [BASE, v], [v, AUTO], [AUTO, v, BASE]]:
            yield preferred(CTX, group)
    for device, sim, home, network, roaming, active in product(
        [DEVICE, ""], ["", CARD, "1"*24, "1"*25, "1"*9], [HOME, "001002", "", "1234", "００１０１"],
        ["", HOME, "1234"], [False, True, None], [None, "0", "1", "7"]
    ):
        yield preferred((device, sim, home, "port", network, roaming, active), [BASE, AUTO])
    rng = random.Random(127)
    for _ in range(2500):
        group = []
        for __ in range(rng.randrange(7)):
            v = rng.choice([BASE, AUTO, BASE])
            for ___ in range(rng.randrange(1, 7)):
                v = changed(v, *rng.choice(mutations))
            group.append(v)
        yield preferred((DEVICE, rng.choice([CARD, ""]), HOME, rng.choice(["port", ""]),
                         rng.choice([HOME, ""]), rng.choice([None, True, False]),
                         rng.choice([None, None, "0", "1"])), group)


class FakeBus:
    def __init__(self):
        self.pending = None

    def call(self, owner, path, interface, method, args, signature, flags, timeout, cancel, callback):
        assert self.pending is None
        assert flags == 1 and timeout == 500 and cancel is None
        assert method in ("GetNameOwner", "ListConnections", "GetSettings")
        self.pending = owner, method, path, callback

    @staticmethod
    def call_finish(reply):
        return SimpleNamespace(unpack=lambda: (reply,))


def read_case(first, second, owners=(OWNER, OWNER, OWNER), fault=None):
    bus, clock, done = FakeBus(), [0], []
    reader = ref.ReadSettings(bus, None, lambda: clock[0], lambda _, result: done.append(result))
    reader.start(DEVICE, HOME, False)
    steps, stamps, lookups, pass_id = ["R"], {}, 0, -1
    while bus.pending is not None:
        target, method, path, callback = bus.pending
        bus.pending = None
        if fault is not None and len(steps) == fault[0]:
            key = fault[1]
            steps.append(f"{key}|")
            if key == "T":
                clock[0] = 3_000_000_000
            callback(FakeBus() if key == "X" else bus, object())
            break
        if method == "GetNameOwner":
            value = owners[lookups]
            lookups += 1
            steps.append("O|" + value)
        elif method == "ListConnections":
            pass_id += 1
            snapshot = [first, second][pass_id]
            value = [p for p, _ in snapshot]
            steps.append(f"P|{','.join(value)}|{target}")
        else:
            assert method == "GetSettings"
            value = dict(snapshot)[path]
            if any(type(value.get("gsm", {}).get(k, False)) is not bool
                   for k in ("home-only", "auto-config", "initial-eps-bearer-configure")):
                steps.append("F|")
            else:
                stamp = stamps.setdefault(json.dumps(value, sort_keys=True), len(stamps))
                steps.append(f"G|{path}|{target}|{stamp}|{project(value)}")
        callback(bus, value)
    assert reader.closed and len(done) == 1
    return steps, f"{done[0][0]}|{encode(done[0][1])}" if done[0] else "-"


def reads():
    a, b, c = [P + n for n in ("2", "10", "3")]
    wifi = {"connection": {"type": "wifi"}}
    base = [(a, BASE), (b, AUTO)]
    for snapshot in [
        [], [(a, BASE)], [(b, AUTO)], [(a, BASE)]*2, [(a, BASE), (c, BASE)],
        [(b, AUTO), (c, AUTO)], [(a, {})], [(a, {"connection": {}})], [(b, wifi)],
        [(P + "2x", BASE)], [(a, BASE), (P + "2x", AUTO)], [(P, BASE)], [("/wrong/1", BASE)], [(P + "２", BASE)],
        [(P + str(i), BASE) for i in range(129)],
        *[[(a, changed(BASE, "gsm", k, 1))] for k in ("auto-config", "home-only", "initial-eps-bearer-configure")],
    ]:
        yield read_case(snapshot, snapshot)
    for second in [
        base, base[::-1], base + [(c, wifi)], [(a, BASE)], [(b, AUTO)],
        [(a, BASE), (b, wifi)], [(a, BASE), (c, AUTO)],
        [(a, BASE), (b, changed(AUTO, "data", "unrelated", "new"))],
        [(a, changed(BASE, "connection", "autoconnect-priority", 4)), (b, AUTO)],
        [(a, changed(BASE, "gsm", "home-only", True)), (b, AUTO)],
    ]:
        yield read_case(base, second)
    for owners in [("invalid", OWNER, OWNER), (OWNER, ":1.7", OWNER), (OWNER, OWNER, ":1.5")]:
        yield read_case(base, base, owners)
    for i, key in product(range(1, 10), ["X", "T"]):
        yield read_case(base, base, fault=(i, key))


def checked_keys(mbpi, android, index, legacy):
    """Keep the original parser result and verify the exact intentional delta."""
    expected = set(index)
    malformed = set()
    for raw, tag in ((mbpi, "network-id"), (android, "apn")):
        for node in ET.fromstring(raw).iter(tag):
            country, network = node.get("mcc", ""), node.get("mnc", "")
            if re.fullmatch("[0-9]{3}", country) and re.fullmatch("[0-9]{2,3}", network):
                expected.add(country + network)
            elif re.fullmatch("[0-9]{5,6}", country + network):
                malformed.add(country + network)
    assert legacy == expected | malformed
    return expected


def catalogues():
    xml = ['<empty/>', '', '<bad>', '<a><!-- <!EntitY fake> --></a>', '<a/><a/>']
    for name in ['network-id', 'apn']:
        for mcc, mnc in [('001', '001'), ('001', '02'), ('01', '01'), ('001', '0123'),
                         ('', '00103'), ('001', '0&#52;'), ('001', '０５'),
                         ('00', '101'), ('0010', '01'), ('00106', ''), ('01', '0001')]:
            xml.append(f'<a><{name} mcc="{mcc}" mnc="{mnc}"/></a>')
        xml.append(f'<{name} xmlns="urn:fixture" mcc="001" mnc="01"/>')
    for mbpi, android, keys in product(xml, xml, [None, [], ["00101", "00106"]]):
        index = None if keys is None else dict.fromkeys(keys)
        try:
            entries = ref.networks(mbpi.encode(), android.encode(), "", lambda _: index)
            result = ",".join(sorted(checked_keys(mbpi, android, index, entries)))
        except (ValueError, ET.ParseError):
            result = "-"
        yield ["N", mbpi, android, "-" if keys is None else ",".join(keys)], result


def main():
    cases = [*profile_cases(), *reads(), *catalogues()]
    payload = "".join("\t".join(items) + "\n" for items, _ in cases)
    run = subprocess.run(sys.argv[1:], input=payload, text=True, capture_output=True, check=True)
    results = run.stdout.splitlines()
    assert len(results) == len(cases)
    for i, ((items, expected), got) in enumerate(zip(cases, results)):
        if expected != got:
            raise AssertionError(f"case {i} group {items[0]} expected {expected!r}, got {got!r}")
    print("python_source_sha256", hashlib.sha256(SOURCE.read_bytes()).hexdigest())
    print("corpus_sha256", hashlib.sha256(payload.encode()).hexdigest())
    print("results_sha256", hashlib.sha256(run.stdout.encode()).hexdigest())
    print("OFFLINE_PASS", len(cases), dict(Counter(items[0] for items, _ in cases)))


if __name__ == "__main__":
    main()
