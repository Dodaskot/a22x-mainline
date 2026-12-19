"""Compare the active PerSim receiving path with a real, local Rust inbox."""
import argparse
import ast
from collections import Counter
import contextlib
from dataclasses import replace
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace as Obj

ROOT = Path(__file__).resolve().parents[4]
PACKAGES = ROOT / "packaging/a22x"
sys.path.insert(0, str(PACKAGES / "native/tests"))
from reference import DAEMON, RELATIVE, SOURCES, Source

ORIGINAL = "17a5639100a1e45840d5b123717a8368f648749d"
CURRENT = "47f7e100e3ad2e12baea7f190ed6e9f5ceff85a9"
HASHES = {
    ORIGINAL: "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9",
    CURRENT: "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9",
}
TEMP = Path(os.environ["TMPDIR"]).resolve(strict=True)
NOW = 2_000_000_000


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load(tree):
    assert __debug__
    source = tree / RELATIVE / DAEMON
    revision, = [rev for rev, value in HASHES.items() if digest(source) == value]
    SOURCES["inbox"] = replace(SOURCES["release-ack"], commit=revision, daemon=HASHES[revision])
    module, _ = Source("inbox", tree).modules()
    return source, revision, module


def reachability(source, m):
    # Inspect the actual package entrypoints and the original daemon body.
    profiles = {}
    for rel in ["portable/profiles/mm-v2/a22x-modemd.service", "portable/units/a22x-modemd.service",
                "native/mm-daemon/profile/a22x-modemd.service.in"]:
        path = PACKAGES / rel
        text = path.read_text().splitlines()
        for setting in ["A22X_SIM2_AUTOMATIC=1", "A22X_PERSIM=1"]:
            assert "Environment=" + setting in text, rel
        profiles[rel] = digest(path)
    tree = ast.parse(source.read_bytes())
    owner, = [node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "Modemd"]
    methods = {fn.name: fn for fn in owner.body if isinstance(fn, ast.FunctionDef)}
    references = {}
    for fn in methods.values():
        for op in ast.walk(fn):
            if (isinstance(op, ast.Call) and ast.unparse(op.func) == "_Sms2Inbox.attach"
                    or isinstance(op, ast.Attribute) and op.attr in (
                        "attach_secondary_store", "_sms_pair_generation", "_sms_primary_witness")
                    or isinstance(op, ast.Attribute) and op.attr == "_secondary_plan"
                    and isinstance(op.ctx, ast.Store)):
                references.setdefault(fn.name, []).append([op.lineno, ast.unparse(op)])
    assert set(references) == {"attach_secondary_store", "sms_poll"}, references
    assert len(references["attach_secondary_store"]) == 1
    assert references["sms_poll"][0][1] == "self._secondary_plan"
    assert any(isinstance(n, ast.Assign) and ast.unparse(n) == "self._secondary_plan = None"
               for n in ast.walk(methods["sms_poll"]))
    assert any(isinstance(n, ast.Call) and ast.unparse(n) == "GLib.timeout_add(1000, self.sms_poll)"
               for n in ast.walk(owner))
    assert any(isinstance(n, ast.Assign) and ast.unparse(n) == "self.persim = PerSim(self)"
               for n in ast.walk(methods["__init__"]))
    # Even a supplied store and a recognized secondary line cannot enter
    # begin() while the D18 owner has PerSim enabled.
    d = object.__new__(m.Modemd)
    d.sim2 = object.__new__(m.SettingsSlot2)
    d.sim2.active_query = False
    d.bus, d.owns_bus_name = Bus(m), True
    d.persim = m.PerSim(d)
    events = []
    store = Obj(begin=lambda _: events.append("begin"), shutdown=lambda: events.append("shutdown"))
    assert d.attach_secondary_store(store) is False and not events
    assert not hasattr(d, "_sms2") and not hasattr(d, "_sms_pair_generation")
    return dict(profiles=profiles, references=references, store_events=events,
                attached=False, source_sha256=digest(source))


class Bus:
    """No connection. Retain only the emitted synthetic SMS transitions."""
    def __init__(self, m):
        self.m = m
        self.registered = {}
        self.events = []
        self.local_draft = False

    def register_object(self, path, *_):
        assert path not in self.registered
        self.registered[path] = path
        return path

    def unregister_object(self, handle):
        self.registered.pop(handle)

    def is_closed(self):
        return False

    def emit_signal(self, destination, path, iface, signal, values):
        assert destination is None
        if signal == "PropertiesChanged":
            return
        assert iface == self.m.PerSim.MSG and signal in ("Added", "Deleted")
        args = values.unpack()
        assert args[0] in self.registered
        if signal == "Added":
            assert values.get_type_string() == "(ob)" and args[1] is not self.local_draft
        else:
            assert values.get_type_string() == "(o)"
        slot = (self.m.MODEM, self.m.MODEM2).index(path) + 1
        marker = "d" if self.local_draft else "+"
        self.events.append((marker if signal == "Added" else "-") + str(slot))


def packet(i, text, *, group=None, zone=0, flags=0, pid=0, binary=False):
    data = text if binary else text.encode("utf-16-be")
    if group:
        ref, total, index = group
        ies = bytes([0, 3, ref, total, index]) if ref < 256 else bytes([8, 4, ref >> 8, ref & 255, total, index])
        data = bytes([len(ies)]) + ies + data
        flags |= 64
    pdu = bytes([0, flags, 2, 0x81, 0, pid, 4 if binary else 8,
                 0x62, 0x21, 0x51, 0x21, 0x43, 0x65, zone, len(data)]) + data
    return bytes([2, 1, 0, 0, i, len(pdu)]) + pdu


def batch(*entries):
    return "batch " + "".join(f"{seq} {slot - 1} {raw.hex()};" for seq, slot, raw in entries)


def scripts():
    yield "ready", "new"
    yield "same-message-both-lines", batch((2**32-1, 2, packet(1, "A")), (0, 1, packet(2, "A")))
    yield "unchanged", "poll"
    yield "both-duplicates", batch((1, 1, packet(3, "A", flags=4)), (2, 2, packet(4, "A", flags=4)))
    yield "delete-first", "delete 1"
    yield "delete-second", "delete 2"
    yield "empty-after-delete", "poll"
    for width in [7, 0x107]:
        for first in [1, 2]:
            group = f"parts-{width}-{first}"
            other = 3 - first
            yield group + "-ready", "new"
            yield group + "-open", batch((1, first, packet(1, "Y", group=(width, 2, 2))),
                                         (2, other, packet(2, "А", group=(width, 2, 1))))
            yield group + "-held", "poll"
            yield group + "-one-complete", batch((3, first, packet(3, "X", group=(width, 2, 1), zone=0x22)))
            yield group + "-both-complete", batch((4, other, packet(4, "Б", group=(width, 2, 2))))
            yield group + "-delete-first", "delete 1"
            yield group + "-delete-second", "delete 2"
            yield group + "-steady", "poll"
    for slot in [1, 2]:
        group = f"gaps-{slot}"
        yield group + "-ready", "new"
        yield group + "-pending", batch((1, slot, packet(1, "B", group=(8, 5, 2))),
                                        (2, slot, packet(2, "D", group=(8, 5, 4))))
        yield group + "-exact-boundary", "before"
        yield group + "-expired", "expired"
        yield group + "-delete", f"delete {slot}"
    yield "collector-ready", "new hold"
    yield "binary-routing", batch((5, 1, packet(5, b"XYZ", binary=True)),
                                   (6, 2, packet(6, b"XYZ", binary=True)))
    yield "binary-steady", "poll"
    yield "binary-secondary-delete", "delete 2"
    yield "binary-primary-held", "poll"
    yield "metadata-ready", "new"
    yield "metadata-negative-zone", batch((1, 1, packet(1, "синтез", zone=0x1a)),
                                          (2, 2, packet(2, "𐀀", zone=0x18)))
    yield "metadata-report", batch((3, 1, bytes.fromhex("020100000303000200")),
                                   (4, 2, bytes.fromhex("020100000403000200")))
    yield "metadata-steady", "poll"
    for slot in [1, 2]:
        yield f"pid-{slot}-ready", "new"
        yield f"pid-{slot}-open", batch((1, slot, packet(1, "A", group=(7, 2, 1), pid=4)),
                                        (2, slot, packet(2, "Z", group=(7, 2, 2), pid=7)))
        yield f"pid-{slot}-complete", batch((3, slot, packet(3, "B", group=(7, 2, 2), pid=4)),
                                            (4, slot, packet(4, "Y", group=(7, 2, 1), pid=7)))
    yield "capacity-ready", "new"
    yield "capacity-both-lines", batch(*[(i, 1 + i % 2, packet(i, str(i))) for i in range(1, 17)])
    yield "capacity-steady", "poll"


def boundaries():
    # Keep these independent from the 67 matching observations. Stronger
    # binding requirements and strict binary equality must stay observable.
    for slot in ["legacy", "1", "2"]:
        yield f"history-{slot}", "new history " + slot + " " + packet(1, "H").hex()
    for slot in [1, 2]:
        yield f"binary-identity-ready-{slot}", "new"
        yield f"binary-identity-first-{slot}", batch((1, slot, packet(1, b"XYZ", binary=True)))
        yield f"binary-identity-later-{slot}", batch((2, slot, packet(2, b"ABC", binary=True)))


def routing():
    for mode in ["ordered", "send", "mirror"]:
        yield f"{mode}-ready", f"new {mode}"
        yield f"{mode}-receive-secondary", batch((1, 2, packet(1, "z")))
        yield f"{mode}-receive-primary", batch((2, 1, packet(2, "a")))
        yield f"{mode}-mixed-catalogue", "catalogue"
        yield f"{mode}-primary-from-secondary", "foreign 1"
        yield f"{mode}-secondary-from-primary", "foreign 2"
        if mode != "mirror":
            yield f"{mode}-remove-secondary", "delete 2"
        yield f"{mode}-remove-primary", "delete 1"
        yield f"{mode}-empty", "poll"


def filename(slot, body):
    digest = hashlib.sha256((body[:4] + body[10:]).encode()).hexdigest()[:32]
    return digest + (".hex" if slot == "legacy" else f".sim{slot}.hex")


def difference(name, python, rust):
    message, events, routed, inbox, read = python.split("|")
    if name.startswith("history-"):
        slot = name.split("-")[-1]
        lane = "1" if slot == "legacy" else slot
        path = filename(slot, packet(1, "H").hex())
        assert message == f"{lane}/3/1/3030/48/2026-12-15T12:34:56+00:00/1", (name, message)
        assert (events, routed, inbox, read) == ("+" + lane, path if lane == "1" else "", path, "")
        assert rust == f"|||{path}|"
        return "Only Python publishes pre-existing spool entries. Native MM lacks an independently confirmed current owner."
    assert name.startswith("binary-identity-later-")
    lane = name.split("-")[-1]
    first = filename(lane, packet(1, b"XYZ", binary=True).hex())
    second = filename(lane, packet(2, b"ABC", binary=True).hex())
    names = ",".join(sorted([first, second]))
    text = b"[3 bytes of binary data]".hex()
    assert message == f"{lane}/3/1/3030/{text}/2026-12-15T12:34:56+00:00/1", (name, message)
    assert (events, routed, inbox, read) == ("", names if lane == "1" else "", first, second)
    assert rust == f"{message},{message}|+{lane}|{routed}|{names}|"
    return "Native repeat comparison retains distinct octets. Python compares equal binary text placeholders."


class Trial:
    def __init__(self, m, folder, mode):
        self.m = m
        self.hold = mode == "hold"
        self.mirror = mode == "mirror"
        self.ordered = mode in ("ordered", "send", "mirror")
        os.environ["A22X_PERSIM_LEGACY_SMS"] = {"mirror": "1", "send": "send"}.get(mode, "")
        self.legacy = None
        self.routed = set()
        self.now = NOW
        m.INBOX, m.READ = folder / "inbox", folder / "read"
        m.INBOX.mkdir(mode=0o700, parents=True)
        m.time = Obj(time=lambda: self.now)
        d = self.d = object.__new__(m.Modemd)
        d.bus = Bus(m)
        d.n = 0
        d.sms, d.objects, d.outbox = {}, {}, []
        d.owns_bus_name, d.present, d.authority = True, True, None
        d.persim = m.PerSim(d)
        line = Obj(services=d.persim, bus=d.bus, objects={m.MODEM2: m.PROPS[m.MODEM2]})
        d.sim2 = Obj(line=line)
        assert d.persim.exported() and d.persim.legacy_sms == self.mirror
        assert d.persim.legacy_send == (mode in ("mirror", "send"))
        d.mms = Obj(check=lambda: None, collect=self.collect, deliver=lambda _: None, forget=lambda _: None)
        d.sms_list()

    def collect(self, pushes, path, message, raw):
        assert path.name.endswith(".sim1.hex") or path.name == self.legacy
        assert message["kind"] == "SMS"
        self.routed.add(path.name)
        return self.hold

    def catalogue(self):
        # No Send operation exists in this driver. Use only a synthetic card
        # and a local preference to expose legacy aliasing in the two lists.
        m, d = self.m, self.d
        def preference(path):
            assert path == m.SMS_SIM_FILE
            return "2"
        m._read_text = preference
        tokens = [object(), object()]
        d.persim.card_now = lambda lane: (tokens[lane], None)
        assert not d.bus.events
        d.bus.local_draft = True
        drafts = []
        for slot, modem in enumerate((m.MODEM, m.MODEM2), 1):
            path, = d.message_call(modem, d.persim.MSG, "Create", [dict(number="00", text=f"D{slot}")]).unpack()
            assert d.persim.owner_of[path][1] is tokens[d.persim.lane_of(path)]
            drafts.append((modem, path))
        lists = []
        for modem in (m.MODEM, m.MODEM2):
            paths, = d.message_call(modem, d.persim.MSG, "List", ()).unpack()
            assert m.PROPS[modem][d.persim.MSG]["Messages"].unpack() == paths
            lists.append(",".join(str(1 + d.persim.lane_of(p)) + ":" +
                                  m.PROPS[p][m.I + ".Sms"]["Text"].unpack() for p in paths))
        for modem, path in drafts:
            d.message_call(modem, d.persim.MSG, "Delete", [path])
            try:
                d.message_call(modem, d.persim.MSG, "Delete", [path])
            except m.PerSimRefused as refusal:
                assert refusal.error == "NotFound"
            else:
                raise AssertionError("an absent local draft reappeared")
        d.bus.local_draft = False
        events, d.bus.events = d.bus.events, []
        assert len(d.sms) == 2 and not d.outbox
        self.storage = []
        return ";".join([*lists, ",".join(sorted(events)), "NotFound"])

    def apply(self, command):
        m, d = self.m, self.d
        op, _, arg = command.partition(" ")
        if op == "catalogue":
            return self.catalogue()
        if command.startswith("new history "):
            _, _, slot, body = command.split()
            if slot == "legacy":
                self.legacy = filename(slot, body)
            (m.INBOX / filename(slot, body)).write_text(body + "\n", encoding="ascii")
        if op == "batch":
            for entry in arg.rstrip(";").split(";"):
                _, lane, body = entry.split()
                path = m.INBOX / filename(str(int(lane)+1), body)
                with path.open("x", encoding="ascii") as output:
                    output.write(body + "\n")
                os.utime(path, (NOW, NOW))
        if op == "delete":
            parent = (m.MODEM, m.MODEM2)[int(arg)-1]
            paths, = d.message_call(parent, d.persim.MSG, "List", ()).unpack()
            path, = paths
            d.message_call(parent, d.persim.MSG, "Delete", [path])
        if op == "foreign":
            lane = int(arg) - 1
            path, = [p for p in d.sms if d.persim.lane_of(p) == lane]
            target = (m.MODEM2, m.MODEM)[lane]
            try:
                d.message_call(target, d.persim.MSG, "Delete", [path])
            except m.PerSimRefused as refused:
                assert refused.error == "InvalidArgs" and not (self.mirror and lane == 1)
                d.bus.events.append(refused.error)
            else:
                assert self.mirror and lane == 1
        if op in ("before", "expired"):
            self.now = NOW + m.SMS_PART_WAIT + int(op == "expired")
        with contextlib.redirect_stdout(io.StringIO()):
            assert d.sms_poll() is True
        messages = []
        self.storage = []
        for lane, parent in enumerate((m.MODEM, m.MODEM2)):
            paths, = d.message_call(parent, d.persim.MSG, "List", ()).unpack()
            assert d.get(d.bus, "", parent, d.persim.MSG, "Messages").unpack() == paths
            for path in paths:
                actual = d.persim.owner_of[path]
                assert actual == (lane, None) or (self.mirror and lane == 0 and actual == (1, None))
                row = m.PROPS[path][m.I + ".Sms"]
                values = {k: v.unpack() for k, v in row.items()}
                assert row["Storage"].get_type_string() == "u"
                self.storage.append(f"{lane + 1}/{values['Storage']}")
                assert not values["Data"] and row["Timestamp"].get_type_string() == "s"
                messages.append("/".join(map(str, (lane+1, values["State"], values["PduType"],
                    values["Number"].encode().hex(), values["Text"].encode().hex(),
                    values["Timestamp"], len(d.sms[path]["files"])))))
        aliases = sum(1 for path in d.sms if self.mirror and d.persim.lane_of(path) == 1)
        assert len(d.bus.registered) == len(d.sms) == len(messages) - aliases
        def names(directory):
            return sorted(x.name for x in directory.glob("*.hex"))
        events, d.bus.events = d.bus.events, []
        return "|".join([",".join(messages if self.ordered else sorted(messages)),
                         ",".join(sorted(events)), ",".join(sorted(self.routed)),
                         ",".join(names(m.INBOX)), ",".join(names(m.READ))])


def compare(args):
    source, revision, m = load(args.tree.resolve(strict=True))
    calls = Counter()
    def trace(frame, event, result):
        if event == "call" and frame.f_code.co_filename == str(source):
            code = frame.f_code
            calls[f"{code.co_qualname}@{code.co_firstlineno}"] += 1
    sys.setprofile(trace)
    records = []
    scenarios = [*scripts(), *boundaries(), *routing()]
    assert len(list(scripts())) == 67 and len(scenarios) == 102
    try:
        reach = reachability(source, m)
        reach_calls = dict(calls)
        calls.clear()
        with tempfile.TemporaryDirectory(dir=TEMP) as tmp:
            for index, (name, command) in enumerate(scenarios):
                if command.startswith("new"):
                    trial = Trial(m, Path(tmp) / str(index), command.partition(" ")[2])
                value = trial.apply(command)
                records.append(dict(name=name, python=value, calls=dict(calls), python_storage=trial.storage))
                calls.clear()
    finally:
        sys.setprofile(None)
    command = (["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []) + [str(args.program)]
    payload = "".join(command + "\n" for _, command in scenarios).encode()
    run = subprocess.run(command, input=payload, stdout=subprocess.PIPE, timeout=120, check=True)
    results = run.stdout.decode().splitlines()
    assert len(results) == len(records)
    primary_storage = {}
    for record, line in zip(records, results, strict=True):
        rust, storage = line.rsplit("|", 1)
        record["rust_storage"] = storage.split(",") if storage else []
        if record["name"].endswith("-mixed-catalogue"):
            assert record["python"] == rust, (record["name"], record["python"], rust)
            assert not record["rust_storage"] and not record["python_storage"]
            record.update(rust=rust, status="OFFLINE_PASS", scope="PerSim mixed lists and draft ownership",
                          reason="Ordered aliases and events checked with local unsent drafts and both confirmed incoming rows.")
            continue
        # The client-visible Storage field is an independent comparison.
        # Check every object, then report once for each physical lane.
        for key, value in [("python", 2), ("rust", 0)]:
            messages = record["python"] if key == "python" else rust
            rows = messages.partition("|")[0]
            lanes = sorted(row.partition("/")[0] for row in rows.split(",") if row)
            assert record[key + "_storage"] == [f"{lane}/{value}" for lane in lanes]
        if record["name"] == "same-message-both-lines":
            primary_storage = {key: record[key + "_storage"] for key in ["python", "rust"]}
        if record["name"].startswith(("history-", "binary-identity-later-")):
            reason = difference(record["name"], record["python"], rust)
            record.update(rust=rust, status="DIFFERENCE", scope="D18 historical and binary handling", reason=reason)
            continue
        assert record["python"] == rust, (record["name"], record["python"], rust)
        record.update(rust=rust, status="OFFLINE_PASS", scope="D18 PerSim, published incoming objects and spool",
                      reason="Exact rows and archive sets. Object handles and event order are process-local.")
    for lane in [1, 2]:
        python = int(primary_storage["python"][lane - 1].split("/")[1])
        rust = int(primary_storage["rust"][lane - 1].split("/")[1])
        records.append(dict(name=f"received-storage-{lane}", python=python, rust=rust, calls={},
                            status="DIFFERENCE", scope="Raw shared MM SMS Storage from same-message-both-lines at 47f7e10",
                            reason="Python declares ME (2). The native shared MM child dictionary reports unknown (0)."))
    return dict(source_revision=revision, source_sha256=HASHES[revision],
                target_baseline=CURRENT, driver_sha256=digest(args.program), scenarios_sha256=hashlib.sha256(payload).hexdigest(),
                architecture="arm64-qemu" if args.sysroot else "host", cases=records,
                reachability=reach, reach_calls=reach_calls, physical="NOT_RUN", activation="NOT_RUN")


def arguments():
    parser = argparse.ArgumentParser()
    parser.add_argument("program", type=Path)
    parser.add_argument("--sysroot", type=Path)
    parser.add_argument("--tree", type=Path, default=ROOT)
    return parser.parse_args()


if __name__ == "__main__":
    os.environ["A22X_PERSIM_LEGACY_SMS"] = ""
    print(json.dumps(compare(arguments()), sort_keys=True))
