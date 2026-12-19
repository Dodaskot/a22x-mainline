"""Run the original Python methods against the synthetic Rust fixture output.

Use --source to choose an immutable AST reference. The daemon is never
imported, no profile or device is consulted and no connection is opened.
Pass captured Rust --nocapture logs, one pair for each architecture.
"""
import argparse
from collections import Counter
import hashlib
from pathlib import Path
import subprocess
from types import SimpleNamespace as NS

import differential as d

V, DEVICE, PROFILE, ROOT, OTHER, ACTIVE = d.V, d.DEVICE, d.PROFILE, d.ROOT, d.OTHER, d.ACTIVE
OWNER, UUID, PORTS, IDS = d.OWNER, d.UUID, d.PORTS, d.IDS
DEVS = ("", "a22x-modem", "a22x-slot2", "unknown")
PORT = ("", *PORTS, "a22x0")
SIMS = ("", *IDS, "unknown")


def compact(items):
    return ",".join("-" if x is None else str(int(x)) if isinstance(x, bool) else str(x) for x in items)


def link(v):
    return compact((v.owner, v.device, *v.profile, v.active))


def outcome(fn):
    try:
        return fn()
    except d.M["_NMRefused"]:
        return "refused"
    except d.M["_NMIncomplete"]:
        return "incomplete"


def install(source):
    d.M, d.Reference, d.CLOCK, d.FILES, d.BLOCKED = d.reference(source)
    d.P = d.M["PROPS"]
    d.INCOMPLETE = (d.M["_NMIncomplete"], d.M["_NMRefused"])
    assert (d.M["NMDEV_PORTS"], d.M["NMDEV_SIM_IDS"]) == (PORTS, IDS)
    assert d.M["IFACE"] == PORT[3]


def local(slot, sim=""):
    fields = d.local(slot)
    obj, card = (d.MODEM, d.SIM) if slot == 0 else (d.MODEM2, d.SIM2)
    fields[obj]["modem"]["DeviceIdentifier"] = V("s", DEVS[slot + 1])
    fields[card]["sim"]["SimIdentifier"] = V("s", sim)
    return fields


def profile_fields(dev, port, sim, enabled=True, home=False, uuid=UUID):
    return V("a{sa{sv}}", {
        "connection": {"type": V("s", "gsm"), "autoconnect": V("b", enabled),
                       "interface-name": V("s", port), "uuid": V("s", uuid)},
        "gsm": {"sim-id": V("s", sim), "device-id": V("s", dev), "home-only": V("b", home)},
        "ipv4": {"route-metric": V("x", 1040 if home else 1050)},
    })


def profile_or_choice(slot, dev, port, sim, flags, roaming=False):
    def reply(_owner, path, _iface, method, _args):
        if method == "GetNameOwner":
            return V("s", OWNER)
        if method == "ListConnections":
            return V("ao", [PROFILE])
        assert path == PROFILE
        if method == "GetAll":
            return V("a{sv}", {"VersionId": V("t", 2)})
        assert method == "GetSettings"
        return profile_fields(dev, port, sim, bool(flags & 1), bool(flags & 2))

    if slot is None:
        selected, enabled, paths = d.drive(d.M["_nm_choice"](IDS), reply)
        return compact((selected, *enabled, *paths))
    props = local(slot)
    obj, card = (d.MODEM, d.SIM) if slot == 0 else (d.MODEM2, d.SIM2)
    profile = d.drive(d.M["_nm_profile"](OWNER, PROFILE, props[card]["sim"], props[obj]["modem"],
                                        roaming, PORTS[slot], True, network=props[obj]["network"]), reply)
    return compact(profile) if profile is not None else "-"


def restrictions(k, fault):
    per_sim = not fault.startswith("legacy")
    port = PORTS[k] if per_sim else d.M["IFACE"]
    props = local(k)
    obj, card = (d.MODEM, d.SIM) if k == 0 else (d.MODEM2, d.SIM2)

    def reply(_owner, path, _iface, method, _args):
        assert path == PROFILE
        if method == "GetAll":
            return V("a{sv}", {"VersionId": V("t", 0 if fault == "zero" else 2)})
        assert method == "GetSettings"
        con = {"type": V("s", "wifi" if fault == "wifi" else "gsm"),
               "interface-name": V("u", 1) if fault == "bad-port" else V("s", port),
               "uuid": V("s", "bad" if fault == "uuid" else UUID)}
        gsm = {} if fault == "legacy-open" else {"device-id": V("s", DEVS[k + 1])}
        if fault == "auto":
            con["autoconnect"] = V("u", 1)
        if fault in ("operator", "both"):
            gsm["sim-operator-id"] = V("s", "test-home" if fault == "both" else "foreign")
        if fault in ("network", "both"):
            gsm["network-id"] = V("s", "test-network" if fault == "both" else "foreign")
        if fault == "id":
            gsm["sim-id"] = V("u", 1)
        if fault == "wrong-type":
            gsm["home-only"] = V("s", "false")
        return V("a{sa{sv}}", {"connection": con, "gsm": gsm})

    result = d.drive(d.M["_nm_profile"](OWNER, PROFILE, props[card]["sim"], props[obj]["modem"],
                                        True, port, per_sim, network=props[obj]["network"]), reply)
    return compact(result) if result is not None else "-"


class Replies(d.Replies):
    """No connection. GetAll and GetSettings values are independent GLib variants."""
    def __init__(self, slot, field="ok", inactive=False, reason=0, migrated=False):
        super().__init__(slot, field, inactive, reason)
        self.migrated = migrated
        self.calls = Counter()
        self.writes = []

    def reply(self, owner, path, iface, method, args):
        f, k = self.field, self.slot
        schema = args.unpack()[0] if method == "GetAll" else ""
        self.calls[path, method, schema] += 1
        n = self.calls[path, method, schema]
        if method in ("ActivateConnection", "DeactivateConnection"):
            self.writes.append(compact((owner, method, *args.unpack())))
            return V("o", ACTIVE) if method == "ActivateConnection" else None
        if method == "GetSettings":
            if f == "during":
                self.version += 1
            sim = IDS[k] if self.migrated or f == "pseudo" else ""
            if f == "other":
                sim = "foreign"
            return profile_fields("" if f in ("none", "unpinned") else DEVS[k + 1],
                                  "" if f in ("missing-port", "unpinned") else PORTS[k],
                                  sim, f != "auto", f == "home", "bad" if f == "uuid" else UUID)
        if method == "GetNameOwner" and n == 2 and f == "final-owner":
            return V("s", ":1.55")
        if method == "GetAll" and path == PROFILE:
            if f == "second-version" and n == 2 or f == "final-version" and n == 3:
                return V("a{sv}", {"VersionId": V("t", 3)})
        if schema.endswith(".Device.Modem"):
            dev = "other-device" if path == OTHER else ("test-different" if f == "id" else DEVS[k + 1])
            return V("a{sv}", {"DeviceId": V("s", dev)})
        result = super().reply(owner, path, iface, method, args)
        if method != "GetAll":
            return result
        changes = {}
        if path == DEVICE:
            if n == 2 and f == "second-port":
                changes["Interface"] = V("s", "other")
            if n == 3 and f.startswith("final-"):
                changes.update({
                    "final-auto": {"Autoconnect": V("b", False)},
                    "final-port": {"Interface": V("s", PORTS[1])},
                    "final-udi": {"Udi": V("s", "other")},
                    "final-phase": {"StateReason": V("(uu)", (30 if self.inactive else 100, 5))},
                    "final-radio": {"DeviceType": V("u", 1)},
                    "final-ip": {"IpInterface": V("s", "other")},
                }.get(f, {}))
            if f == "still-radio":
                changes["DeviceType"] = V("u", 1)
            if f == "still-available":
                changes["AvailableConnections"] = V("ao", [])
            if f == "still-auto":
                changes["Autoconnect"] = V("b", False)
        if path == ACTIVE and f in ("still-uuid", "still-type"):
            changes["Uuid" if f == "still-uuid" else "Type"] = V("s", "other")
        if path == ROOT:
            if f == "second-radio" and n == 2:
                changes["Devices"] = V("ao", [OTHER, DEVICE])
            if f == "still-missing-device":
                changes["Devices"] = V("ao", [])
        if changes:
            original = {key: result.lookup_value(key, None) for key in result.keys()}
            return V("a{sv}", {**original, **changes})
        return result


def preparing(fault, home, migrated=False):
    sim = IDS[1] if migrated or fault == "pseudo" else ""
    r = Replies(1, fault, migrated=migrated)
    return d.drive(d.M["_nm_preparing2"](OWNER, local(1, sim), 1 if home else 7), r.reply)


def still(fault, home):
    saved = preparing("ok", home, True)
    changed = "still-" + fault if fault in ("radio", "auto", "available", "uuid", "type", "missing-device") else fault
    return str(int(d.M["_nm_still_preparing"](Replies(1, changed), saved)))


def snapshot(mode, fault, reason, resumed):
    d.P.update(local(0))
    previous = None
    if mode != "watch":
        previous = d.drive(d.M["_nm_snapshot"](OWNER, "watch", None, False, True, PORTS[0], True),
                           Replies(0).reply)[0]
    value = d.drive(d.M["_nm_snapshot"](OWNER, mode, previous, resumed, True, PORTS[0], True),
                    Replies(0, fault, mode == "up", reason).reply)
    v, devices, active, available, reason = value
    return ";".join((link(v), compact(devices), compact(active), compact(available), str(reason)))

def stage(obj, mode, revision=10, fault="ok"):
    d.CLOCK.t = 10
    d.P.clear()
    d.P.update(local(0))
    one = d.P[d.MODEM]["modem"]
    obj._data_publication_revision = revision
    obj.owns_bus_name = fault != "owner"
    obj.present = fault != "present"
    obj.sim_prev = "LOCKED" if fault == "ready" else "READY"
    obj._internet_held = lambda: fault == "held"
    obj.session = (mode != "down") != (fault == "session")
    obj.connected = lambda: (mode == "watch") != (fault == "connected")
    obj.sim2 = None
    obj.data2 = NS(connected=lambda: fault == "peer-active")
    obj.mms = NS(context=True if fault == "mms" else None, request=None)
    d.M["os"].path.exists = lambda path: ((path, fault) in (("off", "off"), ("flight", "radio"))
                                         or path.endswith("/ifalias") and fault != "alias")
    d.M["session_addresses"] = lambda: (None, "" if fault == "addresses" else "test-alias")
    if fault.startswith("legacy"):
        obj.data2 = None
        one["PrimaryPort"] = V("s", "a22x0")
    if fault in ("peer", "peer-port", "peer-bearer", "legacy-peer", "legacy-simple"):
        second = local(1)[d.MODEM2]
        second["modem"]["PrimaryPort"] = V("s", "" if fault.startswith("legacy") else "bad" if fault == "peer-port" else PORTS[1])
        second["modem"]["Bearers"] = V("ao", [d.BEARER] if fault == "peer-bearer" else [])
        if fault == "legacy-simple":
            second["modem.Simple"] = {}
        obj.sim2 = NS(objects={d.MODEM2: second})
    if fault == "sim":
        one["Sim"] = V("o", "/")
    if fault == "slots":
        one["SimSlots"] = V("ao", [])
    if fault == "primary":
        one["PrimarySimSlot"] = V("u", 2)
    if fault == "port":
        one["PrimaryPort"] = V("s", PORTS[1])
    if fault == "empty-id":
        one["DeviceIdentifier"] = V("s", "")
    if fault == "foreign-id":
        one["DeviceIdentifier"] = V("s", DEVS[2])
    if fault == "pseudo":
        d.P[d.SIM]["sim"]["SimIdentifier"] = V("s", IDS[0])
    if fault == "unlock":
        one["UnlockRequired"] = V("u", 2)
    if fault == "active":
        d.P[d.SIM]["sim"]["Active"] = V("b", False)
    if fault == "interface":
        d.P[d.BEARER][d.M["I"] + ".Bearer"]["Interface"] = V("s", "other")
    if fault == "bearer":
        one["Bearers"] = V("ao", [])
    card = {"card": "SIM1 LOCKED events=3 latest=READY query=READY\n",
            "event": "SIM1 READY events=0 latest=READY query=READY\n",
            "query": "SIM1 READY events=3 latest=READY\n"}.get(fault, "SIM1 READY events=3 latest=READY query=READY\nSIM2 READY\n")
    status = dict(t_first=0 if fault == "first" else 10, stop=int(fault == "stopped"),
                  finished=0, error=0, blocked=0, registered=int(fault != "reg"),
                  state=6 if fault == "roam" else 2, pdn=5 if (mode != "down") != (fault == "pdn") else 0)
    if fault == "bad-state":
        status["state"] = 0
    if fault == "too-large":
        status["t_first"] = 2 ** 32
    if fault in ("blocked", "error", "finished"):
        status[fault] = 1
    if fault == "counters":
        status.update(t_def=20, t_act=30, t_cfg=40, t_up=50)
    lane = f"lane={int(fault == 'lane')} phase=5 step=0 want={int(fault == 'want')} fail=0 switches=0"
    d.FILES.update(lane=lane, choice="2" if fault == "choice" else "1", cards=card,
                   status=" ".join(f"{k}={v}" for k, v in status.items()))


def stamp(mode, fault):
    obj = d.Reference()
    stage(obj, mode, fault=fault)
    scope, revision, roaming, status = obj._nm_stamp(mode)
    first, event, device, epoch = scope
    assert epoch == 0  # one uninterrupted synthetic MM ownership
    values = dict(status)
    keys = "t_first t_def t_act t_cfg t_up stop finished error blocked pdn registered state".split()
    addresses = values.pop("addresses", (None, ""))
    assert not set(values).difference(keys) and addresses[0] is None
    return compact((first, event, device, obj.data2 is not None, revision, roaming, *(values.get(k) for k in keys), addresses[1]))


def previous(mode, fault):
    obj = d.Reference()
    if mode != "watch" and fault not in ("before-watch", "unbound"):
        stage(obj, "watch")
        d.drive(obj._nm_run("watch"), Replies(0).reply)
    if mode == "up" and fault == "resumed":
        stage(obj, "down", 11)
        d.drive(obj._nm_run("down"), Replies(0).reply)
    return obj


def gsm(mode, fault):
    obj = previous(mode, fault)
    stage(obj, mode, 12 if fault == "revision" else 11)
    first = obj._nm_stamp(mode)
    if fault == "local":
        obj._data_publication_revision += 1
    r = Replies(0, fault, mode == "up")
    return link(d.drive(obj.nm_gsm(mode, first), r.reply))


def transaction(mode, fault):
    obj = previous(mode, fault)
    stage(obj, mode, 10 if mode == "watch" else 11)
    reason = {"resumed": 39, "user": 39, "carrier": 25, "manual": 50}.get(fault, 0)
    r = Replies(0, fault, mode == "up" and fault != "active-up", reason)
    d.drive(obj._nm_run(mode), r.reply)
    assert len(r.writes) <= 1
    v = getattr(obj, "_nm_bound", None)
    if v:
        assert v[0][-1] == 0
    saved = f"{compact(v[0][:3])},{v[1]},{link(v[2])}" if v else "-"
    poll = round((obj.asked_at + 20 - d.CLOCK.t) * 1_000_000_000) if hasattr(obj, "asked_at") else 0
    released = getattr(obj, "_nm_released", None)
    return ";".join((next(iter(r.writes), "-"), saved, str(int(bool(getattr(obj, "_nm_sent", None)))),
                     str(round(released[1] * 1_000_000_000) if released else 0), str(poll)))



class Callback(Replies):
    """Advance exactly one outstanding request at a time without a bus."""
    def __init__(self, scenario, mode="watch"):
        super().__init__(0, "wwan" if scenario == "offline" else "ok", mode == "up")
        self.scenario = scenario
        self.queue = []

    def call(self, owner, path, iface, method, args, reply_type, flags, timeout, cancel, advance):
        assert flags == 1 and timeout == 700 and cancel is None and not self.queue
        self.queue.append(((owner, path, iface, method, args), advance))

    def call_finish(self, op):
        value = self.reply(*op)
        if self.scenario == "owner" or (op[3] == "ActivateConnection" and self.scenario in ("refused", "lost")):
            raise d.GLib.Error("synthetic")
        return V("()", ()) if value is None else d.GLib.Variant.new_tuple(value)

    def drain(self):
        while self.queue:
            op, advance = self.queue.pop()
            advance(self, op)


def start(scenario):
    mode = scenario if scenario in ("up", "down") else "up" if scenario in ("refused", "lost") else "watch"
    obj = previous(mode, "ok")
    stage(obj, mode, 10 if mode == "watch" else 11)
    bus = obj.bus = Callback(scenario, mode)
    obj._nm_start(mode)
    busy = obj._nm_busy
    if scenario == "busy":
        obj._nm_start(mode)
    if scenario == "deadline":
        d.CLOCK.t += 2
    bus.drain()
    result = (busy, obj._nm_busy, bus.calls[PROFILE, "GetSettings", ""], len(bus.writes),
              getattr(obj, "_nm_bound", None) is not None)
    stage(obj, "watch", 12)
    obj._nm_start("watch")
    ready = bool(bus.queue)
    bus.drain()
    return compact((*result, ready))


def walk(scenario):
    def operation():
        owner = (yield d.M["_NM_OWNER"]).get_string()
        props = yield d.M["_nm_values"](owner, ROOT, d.M["_NM"])
        return d.M["_nm_field"](props, "WwanEnabled", "b")

    d.CLOCK.t = 10
    bus, done = Callback(scenario), []
    d.M["_nm_walk"](bus, operation(), done.append)
    if scenario == "timeout":
        d.CLOCK.t += 5
    bus.drain()
    assert len(done) == 1
    return compact((done[0], len(done)))


def python(scope, key):
    parts = key.split(".")
    if scope == "profile":
        k, x, y, z, flags, roam = map(int, parts)
        return profile_or_choice(k, DEVS[x], PORT[y], SIMS[z], flags, bool(roam))
    if scope == "restrictions":
        return restrictions(int(parts[0]), parts[1])
    if scope == "pairs":
        a, b, fault = parts
        return d.choice(int(a), int(b), fault)
    if scope == "choice":
        x, y, z, flags = map(int, parts)
        return profile_or_choice(None, DEVS[x], PORT[y], SIMS[z], flags)
    if scope in ("walk", "start"):
        return {"walk": walk, "start": start}[scope](key)
    mode, fault = parts[:2]
    if scope == "translated":
        return link(preparing(mode, int(fault), True))
    if scope == "preparing":
        return link(preparing(mode, int(fault)))
    if scope == "still":
        return still(mode, int(fault))
    if scope == "snapshot":
        return snapshot(mode, fault, int(parts[2]), int(parts[3]))
    return {"stamp": stamp, "gsm": gsm, "run": transaction}[scope](mode, fault)


def parse(paths):
    rows = {}
    for path in paths:
        for line in path.read_text().splitlines():
            if "NMROW\t" not in line:
                continue
            scope, key, value = line.split("NMROW\t")[1].split("\t")
            assert (scope, key) not in rows
            rows[scope, key] = value
    return rows

# The Python BOOT used a synthetic sim-id. The two contracts differ by
# design on wire inputs, even with no ICCID. Assert each result independently.
def contract(scope, key):
    parts = key.split(".")
    if scope == "choice":
        x, y, z, flags = map(int, parts)

        def selected(k):
            enabled = bool(flags & 1)
            return compact((k if flags & 2 else None,
                            enabled if k == 1 else None, enabled if k == 2 else None,
                            PROFILE if k == 1 and enabled else None, PROFILE if k == 2 and enabled else None))

        old = selected(z if z in (1, 2) else None)
        new = selected(x if x == y and x in (1, 2) and not z else None)
        if old != new:
            return old, new, "boot-id"
    elif scope == "profile":
        k, x, y, z, flags, roaming = map(int, parts)
        if (not z and x in (0, k + 1) and y in (0, k + 1) and not (roaming and flags & 2)
                and not (x and y)):
            return compact((PROFILE, UUID, 2, False, bool(flags & 1))), "-", "boot-id"
    elif scope == "restrictions" and parts[1] == "legacy-open":
        return compact((PROFILE, UUID, 2, False, True)), "-", "boot-id"
    elif scope == "stamp" and parts[1] in ("foreign-id", "pseudo"):
        mode, fault = parts
        old = compact((10, 3, DEVS[2 if fault == "foreign-id" else 1], True, 10, False,
                       10, None, None, None, None, 0, 0, 0, 0, 0 if mode == "down" else 5,
                       1, 2, "test-alias" if mode == "up" else ""))
        return old, "incomplete", "boot-id"
    elif scope == "preparing":
        fault, home = parts
        expected = compact((OWNER, DEVICE, PROFILE, UUID, 3 if fault == "version" else 2, True, True, ACTIVE))
        if fault == "pseudo":
            return expected, "incomplete", "boot-id"
        if fault in ("ok", "version", "ip", "both") or key == "home.1":
            return "incomplete", expected, "boot-id"
    elif scope == "still" and parts[0] in ("port", "radio", "auto", "available", "uuid", "type", "missing-device"):
        return "1", "0", "prepare-final"
    elif scope == "gsm":
        mode, fault = parts
        if fault in ("final-ip", "final-radio"):
            return compact((OWNER, DEVICE, PROFILE, UUID, 2, True, True,
                            "/" if mode == "up" else ACTIVE)), "incomplete", "recovery-final"
    elif scope in ("snapshot", "run"):
        mode, fault = parts[:2]
        unpinned = compact((OWNER, DEVICE, PROFILE, UUID, 2, False, True, ACTIVE))
        if scope == "run":
            if fault == "none":
                return (f"-;10,3,{DEVS[1]},10,{unpinned};0;0;0" if mode == "watch" else "incomplete"), "refused", "boot-id"
        else:
            reason, resumed = map(int, parts[2:])
            admitted = not reason or mode == "up" and (reason == 25 or reason == 39 and resumed)
            if fault == "during" and mode == "watch" and admitted:
                edited = compact((OWNER, DEVICE, PROFILE, UUID, 3, True, True, ACTIVE))
                return f"{edited};{DEVICE};{ACTIVE};{PROFILE};0", "incomplete", "profile-edit"
            if fault in ("none", "missing-port", "unpinned") and admitted:
                old = (f"{unpinned};{DEVICE};{ACTIVE};{PROFILE};0"
                       if mode == "watch" and fault != "unpinned" else "incomplete")
                return old, "refused", "boot-id"
    elif scope == "start" and key == "lost":
        return "1,0,2,1,0,1", "1,0,2,1,0,0", "uncertain"


def add_pairs(rows, command):
    # Reuse the two-profile probe. Each implementation receives its own
    # encoding of the same slots. The single-profile comparison uses raw wire.
    pairs = [(a, b, "ok") for a in range(16) for b in range(16)]
    pairs.extend((a, 13, fault) for a in range(16) for fault in ("owner", "edit", "duplicate", "path"))
    feed = "".join(f"choice\t{a}\t{b}\t{fault}\n" for a, b, fault in pairs)
    got = subprocess.run(command, input=feed, check=True, stdout=subprocess.PIPE, text=True)
    for (a, b, fault), value in zip(pairs, got.stdout.splitlines(), strict=True):
        key = ("pairs", f"{a}.{b}.{fault}")
        assert key not in rows
        rows[key] = value


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=d.SOURCE)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--logs", nargs=2, type=Path, required=True)
    parser.add_argument("--oracle", nargs=argparse.REMAINDER, required=True)
    args = parser.parse_args()
    install(args.source)
    rows = parse(args.logs)
    add_pairs(rows, args.oracle)
    counts = Counter(scope for scope, key in rows)
    assert counts == dict(profile=1024, snapshot=504, choice=256, stamp=141, restrictions=26, gsm=45, preparing=44,
                          run=39, translated=34, still=28, start=8, walk=4, pairs=320), counts
    print("python_reference_sha256", hashlib.sha256(args.source.read_bytes()).hexdigest())
    print("scope_counts", dict(sorted(counts.items())))
    args.out.mkdir(exist_ok=True, parents=True)
    delta, errors = Counter(), []
    with ((args.out / "python.tsv").open("w") as py, (args.out / "rust.tsv").open("w") as rust,
          (args.out / "verdict.tsv").open("w") as verdict):
        for (scope, key), actual in sorted(rows.items()):
            old = outcome(lambda: python(scope, key))
            print(scope, key, old, file=py, sep="\t")
            print(scope, key, actual, file=rust, sep="\t")
            expected = contract(scope, key)
            if expected and (old, actual) == expected[:2] and old != actual:
                delta[expected[2]] += 1
                status = expected[2]
            elif expected is None and old == actual:
                status = "match"
            else:
                status = "difference"
                errors.append((scope, key, old, actual, expected))
            print(scope, key, status, file=verdict, sep="\t")
    print("intentional", dict(delta))
    for problem in errors[:5]:
        print("mismatch", problem)
    if errors:
        raise SystemExit(f"FAILED {len(errors)}/{len(rows)}")
    assert delta == {"boot-id": 221, "profile-edit": 2, "prepare-final": 14, "recovery-final": 6, "uncertain": 1}, delta
    print(f"PASS matched={len(rows) - delta.total()} intentional={delta.total()} total={len(rows)}")


if __name__ == "__main__":
    main()
