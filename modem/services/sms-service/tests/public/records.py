"""Full, source-pinned PerSim calls. File operations and callbacks are local values."""
import argparse
import ast
from collections import Counter
import gzip
import hashlib
import itertools
import json
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace as Obj

from compare import DAEMON, PINS, V, canonical, create_cases, token

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from differential import fixture, reference
from ingress import packet as text_packet


def sha(value):
    return hashlib.sha256(value).hexdigest()


def oracle(path):
    data = path.read_bytes()
    assert sha(data) in PINS
    namespace = reference(path)
    namespace["V"] = V
    wanted = {"Modemd": ["sms_list"], "PerSim": ["publish_messages", "note_unattributed"]}
    ast_nodes = ast.parse(data).body
    find = namespace["names"]
    captured = find(ast_nodes, ["SMS_PROPS", *wanted])
    extensions = {key: namespace[key] for key in ("MODEM", "MODEM2", "V", "I", "print")}
    for cls in captured:
        if isinstance(cls, ast.ClassDef):
            cls.body = find(cls.body, wanted[cls.name])
    exec(compile(ast.Module(captured, []), path, "exec"), extensions)
    namespace["SMS_PROPS"] = extensions["SMS_PROPS"]
    for cls, methods in wanted.items():
        for method in methods:
            setattr(namespace[cls], method, getattr(extensions[cls], method))
    return namespace


def join(values):
    return ",".join(map(str, values))


class Trial:
    def __init__(self, scope, mode, sms, voice):
        self.scope = scope
        scope["NOW"] = 2_000_000
        self.t, _, self.moved, self.signals, _ = fixture(scope, mode, sms, voice)
        self.d = d = self.t.d
        self.p = p = d.persim
        self.m = m = self.t.m
        self.next = self.legacy = 0
        self.lists = {1: [], 2: []}
        self.callbacks = []
        del d.sms_list
        p.unattributed = False
        update, note = d.update, p.note_unattributed

        def note_file():
            self.legacy += 1
            note()

        def change(path, iface, **values):
            if iface == p.MSG:
                self.lists[path] = values["Messages"].unpack()
            else:
                update(path, iface, **values)

        def add(kind, props):
            assert kind == "Sms"
            self.next += 1
            m.PROPS[self.next] = {"MM.Sms": props}
            return self.next

        p.note_unattributed, d.add, d.update = note_file, add, change
        self.move = scope["os"].replace

    def add(self, kind, i, lane, age, body):
        file = self.m.File(int(i), int(lane) or None, int(age) - self.t.now, bytes.fromhex(body))
        (self.m.READ if kind == "read" else self.m.INBOX).append(file)

    def poll(self, offset, mode, fail):
        d, m, t = self.d, self.m, self.t
        calls, duplicates = [], []
        self.legacy = 0
        t.now = int(offset)
        d.owns_bus_name, d.present, d.blocked = True, True, False
        self.scope["time"].time = lambda: self.scope["NOW"] + t.now

        def replace(file, dest):
            duplicates.append(file.name)
            if fail != "ok":
                raise OSError()
            self.move(file, dest)

        def collect(pushes, file, message, raw):
            assert file.raw == raw and not file.name.endswith(".sim2.hex")
            calls.append(file.name)
            if mode == "error":
                raise ValueError()
            if mode in ("hold", "push") and message["part_format"][1] == 4:
                first = 21 + (1 + raw[21] if raw[7] & 64 else 0)
                pushes.append((file, message, raw[first:21+raw[20]]))
                return True
            return False

        def deliver(pushes):
            calls.append("deliver")
            if mode == "push":
                for file, message, data in pushes:
                    d.sms_received([file], message, "", data=data)

        self.scope["os"].replace = replace
        d.mms.check = lambda: calls.append("check")
        d.mms.collect, d.mms.deliver = collect, deliver
        assert d.sms_poll() is True
        outcome = f"P/{self.legacy}/{join(calls)}/{join(duplicates)}/{join(self.callbacks)}"
        self.callbacks.clear()
        return outcome

    def call(self, modem, verb, *params):
        d, m, p = self.d, self.m, self.p
        args, path, iface = (), int(modem), p.MSG
        invocation = None
        if verb in ("Send", "Store"):
            path, iface = int(params[0]), "MM.Sms"
            if verb == "Send":
                gate = params[1]
                d.owns_bus_name, d.present, d.blocked = gate != "unowned", gate != "absent", gate == "blocked"
                invocation = Obj(return_value=lambda _: self.callbacks.append("ok"),
                                 return_dbus_error=lambda name, _: self.callbacks.append(name.rsplit(".", 1)[-1]))
        elif verb == "Delete":
            args = [int(params[0])]
        elif verb == "Create":
            fields = {}
            for param in params:
                key, sig, val = param.split(":", 2)
                if sig == "s":
                    fields[key] = bytes.fromhex(val).decode()
                elif sig == "b":
                    fields[key] = bool(int(val))
                elif sig == "vu":
                    fields[key] = tuple(map(int, val.split(":")))
                elif sig == "ay":
                    fields[key] = bytes.fromhex(val)
                else:
                    raise AssertionError(sig)
            args = [fields]
        try:
            outcome = d.message_call(path, iface, verb, args, invocation)
        except m.PerSimRefused as refusal:
            return refusal.error
        if verb == "List":
            paths, = outcome.unpack()
            return "L"+join(paths)
        if verb == "Create":
            item, = outcome.unpack()
            return f"C{item}"
        assert outcome is None
        return "D" if verb == "Delete" else "Sending"

    def emit(self, outcome):
        events = []
        for slot, op, args in self.signals:
            kind = "-" if op == "Deleted" else "+" if args[1] else "d"
            events.append(f"{kind}{slot}:{args[0]}")
        assert all(self.lists[i] == self.p.messages_on(i-1) for i in (1, 2))
        props = []
        for path in self.d.sms:
            values = self.m.PROPS[path]["MM.Sms"]
            assert len(values) == 16
            props.append(f"{path}:" + canonical(values))
        row = "|".join([outcome, join(events), join(file.name for file in self.moved),
                        join(self.lists[1]), join(self.lists[2]), ";".join(props)])
        self.signals.clear()
        self.moved.clear()
        return row


def packet(text="A", *, flags=0, zone=0, group=None, pid=0, binary=None):
    if binary is None:
        raw = text_packet(text, group=group, pid=pid)
    else:
        raw = text_packet("X"*len(binary), group=group, dcs=4, pid=pid)
        raw = raw[:-len(binary)] + binary
    raw = bytearray(raw)
    raw[7] |= flags
    raw[19] = zone
    return bytes(raw)


def file(index, lane, raw, age=0, *, read=False):
    return f"{'read' if read else 'in'} {index} {lane} {age} {raw.hex()}"


def poll(offset=0, mode="ordinary", archive="ok"):
    return f"poll {offset} {mode} {archive}"


def call(slot, method, *args):
    return " ".join(map(str, ["call", slot, method, *args]))


def create(lane, text="AB", number="00", *extra):
    fields = [("number", V("s", number)), ("text", V("s", text)), *extra]
    return call(lane, "Create", *(token(k, v) for k, v in fields))


def scripts():
    for mode in range(3):
        start = f"new {mode} 0 0"
        # Empty sender is valid for receiving, never eligible as a repeat.
        empty = bytearray(packet())
        empty[5] -= 1
        empty[8] = 0
        del empty[10]
        for lane in (0, 1, 2):
            slot = lane or 1
            yield "history", [start, file(1, lane, packet("Ї", zone=0x1a)), poll(), poll(1),
                              call(1, "List"), call(2, "List"), call(slot, "Send", 1, "open"),
                              call(slot, "Store", 1), call(slot, "Delete", 1),
                              call(slot, "Delete", 1), call(slot, "Send", 1, "blocked")]
            for age in (259199, 259200, 259201):
                for same in (False, True):
                    yield "read-window", [start, file(1, lane, packet(), age, read=True),
                           file(1 if same else 2, lane, packet(flags=4)), poll(), poll(1)]
        for lane in (1, 2):
            other = 3-lane
            yield "no-sender", [start, file(1, lane, empty), file(2, lane, empty), poll(), poll(1)]
            yield "legacy-key", [start, file(1, 0, packet()), file(2, lane, packet()), poll(), poll(1)]
            yield "invalid-history", [start, file(1, lane, b"\0", read=True), file(2, lane, packet()), poll()]
            yield "zero-zone", [start, file(1, lane, packet(zone=8)), file(2, lane, packet()), poll()]
            yield "sender-zone", [start, *(file(i+1, lane, packet(zone=zone)) for i, zone in
                    enumerate((0x01, 0x09, 0x12, 0x1a, 0x42, 0x4a, 0x96, 0x9e))), poll()]
            for length in (1, 2, 8, 63, 139, 140):
                yield "binary-size", [start, file(1, lane, packet(binary=bytes(length))),
                        file(2, lane, packet(binary=b"Y"*length)), poll(), poll(1)]
                yield "mms-data", [start, file(1, lane, packet(binary=b"X"*length)), poll(mode="push"),
                        call(lane, "Delete", 1)]
            yield "cross-seed", [start, file(1, other, packet(), 259200, read=True),
                    file(2, lane, packet()), poll(), file(3, other, packet()), poll(1)]
            yield "repeat-archive-failure", [start, file(1, lane, packet()), poll(),
                    file(2, lane, packet(flags=4)), poll(1, archive="fail"), poll(2), poll(3)]
            yield "repeat-after-delete", [start, file(1, lane, packet()), poll(),
                    call(lane, "Delete", 1), file(2, lane, packet(flags=128)), poll(1)]
            yield "history-vs-other", [start, file(1, lane, packet(), read=True),
                    file(2, other, packet()), file(3, lane, packet()), poll()]
            yield "binary-identity", [start, file(1, lane, packet(binary=b"ABC")), poll(),
                    file(2, lane, packet(binary=b"XYZ")), poll(1),
                    file(3, other, packet(binary=b"XYZ")), poll(2),
                    file(4, lane, packet(binary=b"XYZ0")), poll(3)]
            yield "format-scope", [start, file(1, lane, packet("Ї", pid=1)),
                    file(2, lane, packet("Ї", pid=2)), file(3, lane, packet("Ї", zone=0x22)),
                    file(4, other, packet("Ї", zone=0x18)), poll()]
            for action in ("hold", "push", "error"):
                yield "mms-"+action, [start, file(1, lane, packet(binary=b"\0\x80\xff")),
                        file(2, other, packet(binary=b"XYZ")), poll(mode=action), poll(1)]
            yield "mms-delete", [start, file(1, 1, packet(binary=b"\0\x80\xff")), poll(mode="push"),
                    call(1, "Delete", 1), poll(1)]
            yield "skip", [start, file(1, lane, b"\x00"), file(2, lane, packet(flags=2)),
                    file(3, lane, packet("valid")), poll(), poll(1)]
            yield "mixed-order", [start, file(1, lane, packet("Z")), file(2, other, packet("Y"), 1),
                    file(3, lane, packet("X"), 2), file(4, other, packet("W"), 1), poll()]
            yield "wrong-delete", [start, file(1, lane, packet()), poll(), call(other, "Delete", 1),
                    call(lane, "Delete", 1), call(lane, "Delete", 1)]
            for ref in (0, 0x1ffff):
                for order in itertools.permutations((1, 2, 3)):
                    records = [file(i, lane, packet(chr(64+i), group=(ref, 3, i))) for i in order]
                    yield "multipart", [start, *records[:2], poll(), records[2], poll(1), poll(2),
                            call(lane, "Delete", 1)]
                yield "gap", [start, file(1, lane, packet("B", group=(ref, 4, 2))),
                        file(2, lane, packet("C", group=(ref, 4, 3))), poll(), poll(1800), poll(1801),
                        call(lane, "Delete", 1)]
                yield "newest-index", [start, file(1, lane, packet("A", group=(ref, 2, 1)), 4),
                        file(2, lane, packet("C", group=(ref, 2, 2)), 3),
                        file(3, lane, packet("B", group=(ref, 2, 1)), 2), poll(), poll(1)]
                yield "multipart-binary", [start, file(1, lane, packet(group=(ref, 2, 1), binary=b"ABC")),
                        file(2, lane, packet(group=(ref, 2, 1), binary=b"XYZ")),
                        file(3, lane, packet(group=(ref, 2, 2), binary=b"XYZ")), poll(), poll(1)]
            fields = [("delivery-report-request", V("b", True)), ("validity", V("(uv)", (1, V("u", 720))))]
            for sms, voice in itertools.product(range(3), repeat=2):
                new = f"new {mode} {sms} {voice}"
                yield "call-order", [new, create(lane, "AB", "(0)-0", *fields), create(other),
                    call(1, "List"), call(2, "List"), call(lane, "Store", 1),
                    *(call(lane, "Send", 1, gate) for gate in ("unowned", "absent", "blocked", "open", "blocked", "open")),
                    call(lane, "Delete", 1), call(other, "Send", 2, "open"),
                    call(other, "Delete", 2), poll(29), file(1, lane, packet()), poll(30),
                    call(lane, "Send", 1, "open"), call(other, "Send", 2, "open"),
                    call(lane, "Delete", 1), call(other, "Delete", 2), call(1, "List"), call(2, "List")]
            for kind, group, fields in create_cases():
                if kind != "sms" or group in ("wire", "duplicate", "unknown-duplicate"):
                    continue
                command = call(lane, "Create", *(token(k, v) for k, v in fields))
                yield "create-"+group, [start, command, call(lane, "List")]
            yield "draft-validation", [start, create(lane, ""), create(lane, "A", "not-a-number"),
                    create(lane, "", "00", ("data", V("ay", b"X"))),
                    create(lane, "A", "00", ("data", V("ay", b"X"))),
                    create(lane, "A", "00", ("validity", V("(uv)", (1, V("u", 0))))),
                    create(lane), call(other, "Delete", 1), call(lane, "Delete", 1)]


def run(args):
    scope = oracle(args.source)
    events = Counter()
    tracked = {getattr(scope["Modemd"], name).__code__: name for name in
               ("message_call", "sms_poll", "sms_received", "sms_repeat", "_sms_key", "sms_list")}

    def count(frame, event, _):
        if event == "call" and frame.f_code in tracked:
            events[tracked[frame.f_code]] += 1

    program, expected, groups = [], [], Counter()
    sys.setprofile(count)
    try:
        for index, (group, commands) in enumerate(scripts()):
            groups[group] += 1
            program.extend(commands)
            trial = Trial(scope, *map(int, commands[0].split()[1:]))
            for command in commands[1:]:
                kind, *params = command.split()
                if kind in ("read", "in"):
                    trial.add(kind, *params)
                    continue
                outcome = trial.poll(*params) if kind == "poll" else trial.call(*params)
                expected.append((index, group, kind if kind == "poll" else params[1], trial.emit(outcome)))
    finally:
        sys.setprofile(None)
    assert set(events) == set(tracked.values())
    raw = ("\n".join(program)+"\n").encode()
    runner = ["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []
    result = subprocess.run([*runner, args.binary, "--records"], input=raw,
                            stdout=subprocess.PIPE, timeout=90, check=True)
    actual = result.stdout.decode().splitlines()
    assert len(actual) == len(expected), (len(actual), len(expected))
    rows = []
    for position, ((index, group, label, want), got) in enumerate(zip(expected, actual)):
        if want != got:
            column = next(k for k, (a, b) in enumerate(zip(want.split("|"), got.split("|"))) if a != b)
            raise AssertionError((position, index, group, label, column,
                                  want.split("|")[column][:600], got.split("|")[column][:600]))
        rows.append(dict(group=group, index=index, method=label, python=sha(want.encode()), rust=sha(got.encode())))
    body = "".join(row[-1]+"\n" for row in expected).encode()
    assert body == result.stdout
    if args.synthetic_transcripts:
        args.synthetic_transcripts.mkdir(parents=True, exist_ok=True)
        for label, blob in (("program", raw), ("python", body), ("rust", result.stdout)):
            (args.synthetic_transcripts / (label+".gz")).write_bytes(gzip.compress(blob, mtime=0))
    report = dict(source_sha256=sha(args.source.read_bytes()), binary_sha256=sha(args.binary.read_bytes()),
                  input_sha256=sha(raw), python_sha256=sha(body), rust_sha256=sha(result.stdout),
                  scenarios=sum(groups.values()), decisions=len(rows), calls=events, groups=groups,
                  architecture="arm64-qemu" if args.sysroot else "host", rows=rows)
    args.out.write_text(json.dumps(report, sort_keys=True, indent=2)+"\n")
    del report["groups"], report["rows"]
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--source", type=Path, default=DAEMON)
    parser.add_argument("--sysroot", type=Path)
    parser.add_argument("--synthetic-transcripts", type=Path)
    run(parser.parse_args())
