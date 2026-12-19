"""Public MM method checks. No transport, users, devices, directories or bus handles."""
import argparse
import ast
import binascii
import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
from types import SimpleNamespace as Obj

ROOT = Path(__file__).resolve().parents[3]
DAEMON = ROOT / "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py"
PINS = {"040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9",
        "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9"}


class V:
    def __init__(self, sig, val):
        self.sig, self.val = sig, val

    def get_type_string(self):
        return self.sig

    def unpack(self):
        if isinstance(self.val, tuple):
            return tuple(x.unpack() if isinstance(x, V) else x for x in self.val)
        return self.val

    def get_string(self):
        return self.val

    def get_variant(self):
        return self

    def get_child_value(self, i):
        return self.val[i]

    def n_children(self):
        return len(self.val)


def reference(data):
    names = {
        "_Sms2Inbox": {"call", "changed", "props", "get", "valid", "refresh"},
        "Modemd": {"sms_list", "sms_floor", "sms_received", "message_call"},
    }
    selected = []
    for node in ast.parse(data).body:
        if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name) and node.targets[0].id == "SMS_PROPS":
            selected.append(node)
        if isinstance(node, ast.ClassDef) and node.name in names:
            node.body = [x for x in node.body if isinstance(x, ast.FunctionDef) and x.name in names[node.name]]
            assert {x.name for x in node.body} == names[node.name]
            selected.append(node)
        if getattr(node, "name", "") in {"PerSimRefused", "voice_create_types", "call_destination",
                                          "sms_create_types", "sms_draft", "sms_file_lane", "_new_events"}:
            selected.append(node)
    scope = dict(I="MM", MODEM="m0", MODEM2="m1", DBUS_PROPS="props", V=V, re=re,
                 CALLS=0, CALLS1=1, unhexlify=binascii.unhexlify)
    exec(compile(ast.Module(selected, []), DAEMON.name, "exec"), scope)
    return scope


def canonical(props):
    def item(v):
        value = v.unpack()
        if v.sig == "s":
            return value.encode().hex()
        if v.sig == "ay":
            return value.hex()
        if v.sig == "(uv)":
            return ",".join(map(str, value))
        return str(int(value))
    return ",".join(sorted(f"{key}/{v.sig}/{item(v)}" for key, v in props.items()))


def token(name, v):
    if v.sig == "(uv)":
        kind, minutes = v.val
        return f"{name}:v{minutes.sig}:{kind}:{minutes.val}"
    if v.sig in ("s", "ay"):
        arg = (v.val.encode() if v.sig == "s" else v.val).hex()
    else:
        arg = str(int(v.val))
    return f"{name}:{v.sig}:{arg}"


def create_cases():
    num, text = ("number", V("s", "(0)-0")), ("text", V("s", "AB"))
    for kind in ("voice", "sms"):
        extra = [] if kind == "voice" else [text]
        for x in ["", "+", "*", "#", "1#", "++0", "0+0", "٠", "０", "x", "0\n", "0 0", " .(0)-0 ",
                  "+(00)", "*#", "0" * 20, "0" * 21, "0" * 80, "0" * 81,
                  "+" + "0" * 80, "+" + "0" * 81,
                  *(" " * n + "0" for n in [62, 63, 64, 126, 127, 128])]:
            yield kind, "number", [("number", V("s", x)), *extra]
        for fields in [extra, [num, ("extra", V("s", "")), *extra]]:
            yield kind, "fields", fields
        standard = [num, *extra] if kind == "voice" else [
            num, text, ("data", V("ay", b"")), ("delivery-report-request", V("b", True)),
            ("validity", V("(uv)", (1, V("u", 720))))]
        for i, (name, value) in enumerate(standard):
            yield kind, "duplicate", [*standard, (name, value)]
            for sig, val in [("i", 1), ("u", 1), ("s", "0"), ("ay", b""), ("b", False)]:
                if sig != value.sig:
                    yield kind, "wire", standard[:i] + [(name, V(sig, val))] + standard[i+1:]
        yield kind, "unknown-duplicate", [num, ("x", V("u", 1)), ("x", V("u", 1)), *extra]
    for length in (0, 1, 255*153, 255*153+1):
        yield "sms", "length", [num, ("text", V("s", "ї" * length))]
    for value in (b"", b"\x01"):
        for fields in ([], [text], [("text", V("s", ""))]):
            yield "sms", "binary", [num, ("data", V("ay", value)), *fields]
    for report in (False, True):
        for kind in (0, 1, 2):
            for minutes in (0, 1, 720, 635040, 635041):
                yield "sms", "validity", [num, text, ("delivery-report-request", V("b", report)),
                                         ("validity", V("(uv)", (kind, V("u", minutes))))]
    yield "sms", "wire", [num, text, ("validity", V("(uv)", (1, V("i", 1))))]


def evaluate(ns, request):
    m = Obj(**ns)
    for service, group, fields in create_cases():
        args = V("", [V("", [V("", [V("s", key), v]) for key, v in fields])])
        try:
            (m.voice_create_types if service == "voice" else m.sms_create_types)(args)
            values = {key: v.unpack() for key, v in fields}
            outcome = m.call_destination(values) if service == "voice" else canonical(m.sms_draft(values))
        except m.PerSimRefused as refusal:
            outcome = refusal.error
        request.append(" ".join([service, *(token(k, v) for k, v in fields)]))
        yield service + "-" + group, outcome
    for stem in ("", "f", "a.b", "f.sim2", "f.sim1", "f.SIM1", "f.sim10", "sim1"):
        for suffix in (".hex", ".sim1.hex", ".sim2.hex", ".hex.bak", ".HEX"):
            name = stem + suffix
            lane = m.sms_file_lane(Obj(name=name))
            assert m.sms_file_lane(name) == lane
            request.append("lane " + name)
            yield "file-lane", "0" if lane is None else str(lane+1)
    d = m.Modemd()
    for lane in (0, 1):
        for raw in [b"\n", b"1 0 040102\n", b"2 10 040102", b"7 4 01\n",
                    b"1 0 040102\n9 0 040102\n", b"1 0 040102\n1 0 040102\n",
                    b"8 4 040102\n3 5 040102\n", b"2 0 040102\nbad\n",
                    b"4294967295 3 040102\n", b"4294967296 0 040102\n"]:
            def read(path, mode, buffering):
                assert path == lane and mode == "rb" and buffering == 0
                return io.BytesIO(raw)
            ns["open"] = read
            d.call_seq, d.call1_seq = 0, 0
            try:
                outcome = str(d.sms_floor(lane))
            except OSError:
                outcome = "Boundary"
            request.append("ring " + raw.hex())
            yield "ring", outcome
    request.append("D17")
    changes, inv = [], []
    d.persim, d.sms = None, {}
    d.add = lambda kind, props: changes.append(props) or "item"
    d.emit = lambda *a: None
    d.update = lambda *a, **k: None
    d.sms_received([], dict(tz=0, time=None, sender="00"), "AB")
    yield "incoming-fields", canonical(changes[0])
    x = m._Sms2Inbox()
    x.messaging, x.sms = "MM.Modem.Messaging", "MM.Sms"
    x.running, x.updating, x.mask = True, False, 2
    x._one_cut = lambda: True
    x.store, x.paths, x.deleted, x.values = None, {"item": 1}, set(), {"item": changes[0]}
    x.bus = Obj(unregister_object=lambda _: None, emit_signal=lambda *a: None)
    reply = Obj(return_value=inv.append, return_dbus_error=lambda name, _: inv.append(name.split(".")[-1]))
    for op in ("List", "Delete", "List", "Delete"):
        x.call(x.bus, "local", m.MODEM2, x.messaging, op, V("(o)", ("item",)), reply)
        response = inv.pop()
        if op == "List":
            actual, = response.unpack()
            assert actual == x.get(x.bus, "local", m.MODEM2, x.messaging, "Messages").unpack()
            yield "secondary-list", str(len(actual))
        elif not x.paths and len(changes) == 1:
            assert response is None
            changes.append("removed")
        else:
            yield "secondary-repeat-delete", response or "OK"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--source", type=Path, default=DAEMON)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--sysroot", type=Path)
    args = parser.parse_args()
    source = args.source.read_bytes()
    sha = hashlib.sha256(source).hexdigest()
    if sha not in PINS:
        raise ValueError("unverified source")
    request = []
    reference_rows = list(evaluate(reference(source), request))
    raw = ("\n".join(request)+"\n").encode()
    runner = ["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []
    got = subprocess.run([*runner, args.binary], input=raw, stdout=subprocess.PIPE, timeout=30, check=True)
    actual = got.stdout.decode().splitlines()
    assert len(reference_rows) == len(actual)
    rows = []
    differences = {}
    for i, ((group, want), result) in enumerate(zip(reference_rows, actual)):
        # Keep properties as stable digests. Never persist generated message bodies.
        def compact(value):
            if len(value) < 20:
                return value
            return dict(sha256=hashlib.sha256(value.encode()).hexdigest(), size=len(value))
        rows.append(dict(group=group, index=i, python=compact(want), rust=compact(result),
                         equal=want == result))
        if want != result:
            if group == "incoming-fields":
                assert result.replace("Storage/u/0,", "Storage/u/2,") == want
            differences[group] = differences.get(group, 0) + 1
            print("difference", group, i, compact(want), compact(result))
    out = dict(source_sha256=sha, input_sha256=hashlib.sha256(raw).hexdigest(),
               binary_sha256=hashlib.sha256(args.binary.read_bytes()).hexdigest(),
               output_sha256=hashlib.sha256(got.stdout).hexdigest(), rows=rows)
    args.out.write_text(json.dumps(out, sort_keys=True, indent=2)+"\n")
    print("checked", len(rows), "differences", sum(not x["equal"] for x in rows))
    # MM .4 fixed all three Create errors. Pin both implementations, including
    # the exact case of the still-unattributed child and the D17 repeat Delete.
    assert len(rows) == 196
    for i, group, error in ((34, "voice-unknown-duplicate", "InvalidArgs"),
                            (90, "sms-unknown-duplicate", "InvalidArgs"),
                            (100, "sms-binary", "Unsupported")):
        assert reference_rows[i] == (group, error) and actual[i] == error
    assert differences == {"incoming-fields": 1, "secondary-repeat-delete": 1}
    assert [row["index"] for row in rows if not row["equal"]] == [192, 195]
    assert rows[192]["group"] == "incoming-fields"
    assert rows[192]["python"] == dict(size=245, sha256="f17e6510758b359b587860efef8131046c4c8726fd40551d7d19d1efc83c7aa1")
    assert rows[192]["rust"] == dict(size=245, sha256="c471814b6642e9ecc4f0dd4b523e4e92784dfa2ede16ca1d184027214d15be4a")
    assert reference_rows[195] == ("secondary-repeat-delete", "OK") and actual[195] == "NotFound"


if __name__ == "__main__":
    main()
