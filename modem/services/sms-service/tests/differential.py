"""Compare the release example to selected intact D18 methods, synthetic input only."""
import argparse
import ast
import hashlib
import itertools
import json
from pathlib import Path
import re
import subprocess
from types import SimpleNamespace as Obj

ROOT = Path(__file__).resolve().parents[2]
LIB = ROOT / "modem-userspace/root-usr/lib/a22x/lib"
DAEMON = LIB / "a22x-d17-auto-v1/a22x-modemd.py"
CODEC = LIB / "a22x-modem/a22x_sms.py"
QUEUE = ROOT / "sms-core/tests/parity.py"
INBOX = ROOT / "inbox-core/tests/differential.py"
PINS = {
    DAEMON: "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9",
    CODEC: "8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1",
    QUEUE: "88e49826eec1d1a451ae07cedef4a7fe1cbc934a743f0d3540b727b7e70192f1",
    INBOX: "1150317a5811ab64fd4c472ecea89ee2821970eba136a93bf68a9a459fd09bd7",
}


def source(path):
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != PINS[path]:
        raise ValueError(f"Unverified fixture source {path.name}")
    return data


class Variant:
    def __init__(self, _signature, value):
        self.value = value

    def unpack(self):
        if isinstance(self.value, tuple):
            return tuple(v.unpack() if isinstance(v, Variant) else v for v in self.value)
        return self.value


def reference(daemon=DAEMON):
    if daemon == DAEMON:
        program = source(DAEMON)
    else:
        program = daemon.read_bytes()
        if hashlib.sha256(program).hexdigest() != "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9":
            raise ValueError("Unverified baseline source")
    codec = {}
    exec(compile(source(CODEC), CODEC, "exec"), codec)
    scope = dict(ast=ast, a22x_sms=Obj(**codec), Obj=Obj, NOW=2_000_000, re=re, PROPS={}, V=Variant,
                 SMS_PROPS={"MessageReference": Variant("u", 0)}, SMS_PART_WAIT=1800, I="MM",
                 MODEM=1, MODEM2=2, SMS_SIM_FILE="sms", VOICE_SIM_FILE="voice",
                 print=lambda *a, **k: None)
    # Share the earlier in-memory test doubles only. No imports or entry points.
    for path, names in [(QUEUE, {"names", "Invocation", "Trial"}), (INBOX, {"File", "Directory"})]:
        nodes = [n for n in ast.parse(source(path)).body if getattr(n, "name", "") in names]
        assert len(nodes) == len(names)
        exec(compile(ast.Module(nodes, []), path, "exec"), scope)
    names = scope["names"]
    selected = names(ast.parse(program).body, [
        "Modemd", "PerSim", "PerSimRefused", "sms_file_lane", "sms_draft"])
    for node in selected:
        if node.name == "Modemd":
            node.body = names(node.body, [
                "_sms_key", "sms_repeat", "sms_poll", "sms_received", "message_call",
                "SMS_TIMEOUT", "sms_finish", "sms_abort_queue", "sms_expire", "send_next",
                "sms_reply", "sent"])
        if node.name == "PerSim":
            node.body = names(node.body, [
                "lane_for", "lane_of", "own", "same", "require", "guard", "messages_on",
                "message_signal", "modems_of", "preferred_sms_lane", "create_message",
                "check_delete", "check_send", "next_lane"])
    exec(compile(ast.Module(selected, []), daemon, "exec"), scope)
    return scope


def fixture(scope, mode, sms=0, voice=0):
    prefs = {"sms": sms, "voice": voice}
    moved, signals, routed = [], [], []

    def preference(key):
        if prefs[key]:
            return str(prefs[key])
        raise OSError()

    def move(file, _):
        moved.append(file)
        scope["INBOX"].remove(file)
        scope["READ"].append(file)

    scope.update(_read_text=preference, INBOX=scope["Directory"](), READ=scope["Directory"](),
                 time=Obj(time=lambda: scope["NOW"]), os=Obj(replace=move))
    scope["File"].rename = move
    m = Obj(**scope)
    t = m.Trial(m)
    d, p = t.d, t.d.persim
    p.legacy_sms, p.legacy_send, p.created_on0 = mode == 2, mode > 0, set()
    p.exported, p.MSG = lambda: True, "MM.Modem.Messaging"
    d.authority = None
    d.sms_list = lambda: None
    d.emit = lambda modem, _, signal, args: signals.append((modem, signal, args.unpack()))
    d.remove = lambda path: m.PROPS.pop(path)
    d.mms = Obj(check=lambda: None, collect=lambda *a: routed.append(1),
                deliver=lambda _: None, forget=lambda _: None)

    def add(kind, props):
        assert kind == "Sms"
        path = len(d.sms) + 1
        m.PROPS[path] = {"MM.Sms": props}
        return path

    d.add = add
    return t, prefs, moved, signals, routed


def outgoing(scope, mode, sms, voice, modem, length, case):
    t, prefs, _, signals, _ = fixture(scope, mode, sms, voice)
    d, m, p = t.d, t.m, t.d.persim
    routes = lists = 0
    for serial, target, size in [(1, modem, length), (2, 1, 161)]:
        fields = {"number": "(0) 00", "text": "a" * size, "delivery-report-request": serial == 1,
                  "validity": (1, 720) if serial == 2 else (0, 0)}
        path, = d.message_call(target, p.MSG, "Create", [fields]).unpack()
        assert path == serial
        modems = p.modems_of(path)
        assert signals == [(slot, "Added", (path, False)) for slot in modems]
        signals.clear()
        owner = p.lane_of(path) + 1
        routes = 100 * routes + 10 * owner + sum(modems)
        prefs["sms"] = 3 - owner
        call = m.Invocation(t, serial)
        t.calls.append(call)
        d.message_call(path, "MM.Sms", "Send", (), invocation=call)
        try:
            d.message_call(target, p.MSG, "Delete", [path])
        except m.PerSimRefused as refused:
            assert refused.error == "InProgress"
        else:
            raise AssertionError("inflight deletion")
    for slot in (1, 2):
        paths, = d.message_call(slot, p.MSG, "List", ()).unpack()
        lists = 10 * lists + sum(paths)
    while d.sms_pending is not None:
        (path, _, last), lane, request, floor = d.sms_pending
        lookup = request == 10
        if case == 2 or not lookup and case in (3, 4, 8):
            if case in (2, 8):
                t.now = 30
            elif case == 3:
                d.blocked = True
            else:
                t.cards[lane] = object()
            assert d.sms_poll()
            break
        if lookup:
            receipt = (0x040a, 2, bytes([int(case != 5)]) * 12)
        elif case == 7:
            receipt = (0x8001, 0, bytes([4, 1, 0, 1, 0]))
        else:
            failed = case == 1 and last or case == 6
            receipt = (0x0401, 3, bytes([0, int(failed), 0, 0 if path == 1 else 255]))
        assert d.sms_reply(lane, floor, *receipt)
        t.floor[lane] = floor + 1
        assert d.sms_reply(lane, floor + 1, *receipt)
    assert not d.outbox and all(c.verdict for c in t.calls)
    state = t.report(True)
    return ("O", routes, lists, *state[3:8], *state[9:])


def incoming(scope, mode):
    t, _, moved, signals, routed = fixture(scope, mode)
    m, d, p = t.m, t.d, t.d.persim
    for seq, lane, part, flags in [(1, 0, 2, 64), (2, 1, 2, 64), (3, 1, 1, 64),
                                    (4, 0, 1, 64), (5, 0, 1, 68)]:
        raw = bytes.fromhex(f"02010000{seq:02x}1700{flags:02x}028100000862215121436500080500030702{part:02x}00{part+64:02x}")
        m.INBOX.append(m.File(seq, lane + 1, 6 - seq, raw))
    assert d.sms_poll()
    metadata = []
    for path in d.sms:
        props = m.PROPS[path]["MM.Sms"]
        assert props["Text"].unpack() == "AB" and props["Number"].unpack() == "00"
        assert props["Timestamp"].unpack() == "2026-12-15T12:34:56+00:00"
        modems = p.modems_of(path)
        assert all((slot, "Added", (path, True)) in signals for slot in modems)
        metadata.append(10 * (1 + p.lane_of(path)) + sum(modems))
    duplicates = len(moved)
    target = next(path for path in d.sms if p.lane_of(path) == 1)
    modems = p.modems_of(target)
    signals.clear()
    d.message_call(modems[0], p.MSG, "Delete", [target])
    assert signals == [(slot, "Deleted", (target,)) for slot in modems]
    return ("I", *sorted(metadata), len(routed), duplicates, len(moved) - duplicates,
            len(moved), len(p.messages_on(0)), len(p.messages_on(1)))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("program", type=Path)
    parser.add_argument("--sysroot", type=Path)
    args = parser.parse_args()
    command = (["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []) + [str(args.program)]
    result = subprocess.run(command, check=True, stdout=subprocess.PIPE, timeout=90)
    rows = result.stdout.decode("ascii").splitlines()
    ref = reference()
    expected = []
    for mode in range(3):
        for case in itertools.product(range(3), range(3), (1, 2), (1, 161, 307), range(9)):
            expected.append(((mode, *case), outgoing(ref, mode, *case)))
        expected.append(((mode, "incoming"), incoming(ref, mode)))
    assert len(rows) == len(expected)
    for (case, expected_row), row in zip(expected, rows):
        assert tuple(row.split()) == tuple(map(str, expected_row)), (case, expected_row, row)
    print(json.dumps(dict(result="OFFLINE_PASS", physical="NOT_RUN",
                          architecture="arm64-qemu" if args.sysroot else "host",
                          outbound=len(rows)-3, replies=2*(len(rows)-3), inbound=3,
                          metadata_sha256=hashlib.sha256(result.stdout).hexdigest(),
                          reference={p.name: value for p, value in PINS.items()}), sort_keys=True))


if __name__ == "__main__":
    main()
