"""Offline, generated inputs only. Never import or start the modem service.

Select unmodified codec functions and USSD methods by AST from two checked
sources. Substitute the clock, SEC rows, in-memory SIM bindings and invocation
objects. The Rust executable receives only generated records over stdin.
"""
import ast
import base64
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import random
import re
import shlex
import struct
import subprocess
from types import SimpleNamespace

BASE = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
MODEM = BASE / "a22x-d17-auto-v1/a22x-modemd.py"
SMS = BASE / "a22x-modem/a22x_sms.py"
EXPECTED = {
    MODEM: "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9",
    SMS: "8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1",
}
USSD = ".Modem.Modem3gpp.Ussd"
PROPS = {}
ROWS = []
NOW = 0


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    data = path.read_bytes()
    if digest(data) != EXPECTED[path]:
        raise RuntimeError("reference hash mismatch: " + path.name)
    return ast.parse(data)


class Variant:
    def __init__(self, _sig, value):
        self.value = value

    def unpack(self):
        return self.value


class Invocation:
    reply = None

    def return_value(self, value):
        assert self.reply is None
        self.reply = b"O" + (value.unpack()[0].encode() if value else b"")

    def return_dbus_error(self, _key, reason):
        assert self.reply is None
        self.reply = b"E" + reason.removeprefix("USSD: ").encode()


def reference():
    sms = {}
    code = [n for n in read(SMS).body if
            (isinstance(n, ast.ImportFrom) and n.module == "string")
            or (isinstance(n, ast.Assign) and n.targets[0].id in ("GSM", "EXT"))
            or (isinstance(n, ast.FunctionDef) and n.name in ("gsm", "to7", "septets", "pack7"))]
    exec(compile(ast.Module(code, []), str(SMS), "exec"), sms)
    env = dict(a22x_sms=SimpleNamespace(**sms), I="", V=Variant, PROPS=PROPS,
               MODEM=0, MODEM2=1, SEC=None, USSD_WAIT=30, re=re, base64=base64,
               secrets=SimpleNamespace(token_hex=lambda _n: "2".zfill(16)),
               PerSimRefused=RuntimeError,
               print=lambda *a, **k: None,
               time=SimpleNamespace(monotonic=lambda: NOW / 1000),
               _new_events=lambda _, seen: [row for row in ROWS if row[0] > seen])
    tree = read(MODEM)
    members = {"Modemd": ("ussd_call", "ussd_current", "_ussd_path", "ussd_done",
                          "ussd_poll", "ussd_timeout", "ussi_tick", "ussi_evidence",
                          "ussi_finish_probe", "ussi_request", "ussi_event", "ussi_cancel", "ussi_end"),
               "PerSim": ("ussd_busy",)}
    code = [n for n in tree.body if isinstance(n, ast.FunctionDef)
            and n.name in ("ussd_frame", "ussd_text")]
    for cls in tree.body:
        if isinstance(cls, ast.ClassDef) and cls.name in members:
            code.extend(n for n in cls.body if isinstance(n, ast.FunctionDef)
                        and n.name in members[cls.name])
    exec(compile(ast.Module(code, []), str(MODEM), "exec"), env)
    for name, names in members.items():
        env[name] = type(name, (), {key: env[key] for key in names})
    return env


def controller(env, probe):
    global NOW
    NOW = 0
    ROWS.clear()
    for slot in (0, 1):
        PROPS[slot] = {USSD: dict(State=Variant("u", 1), NetworkRequest=Variant("s", ""),
                                  NetworkNotification=Variant("s", ""))}
    d = env["Modemd"]()
    p = env["PerSim"]()
    p.owner, p.USSD = d, USSD
    p.require = p.token = lambda lane: lane + 1
    p.same = lambda lane, a, b: a == b == lane + 1
    d.persim = p
    d.ussi_cookie = 1 if probe else None
    d.ussi_available = lambda: probe
    d.ussi_now = d.ussi_modem_clock = lambda: NOW
    d.ussi_id = d.ussi_probe = d.ussd_gen = d.ussd_inv = d.cs_action = None
    d.ussi_until = None
    d.ussd_lane = 0
    d.sec_seq = 0
    d.sec_seen = d.cb_read = lambda: True
    d.ussi_selected = False
    d._radio_deadline = lambda: None
    d.update = lambda path, name, **fields: PROPS[path][name].update(fields)
    d.writes = []
    d.ussd_send = d.writes.append
    d.ims_send = lambda value: d.writes.append(value) or True
    return d


def field(data):
    return struct.pack("<H", len(data)) + data


def session(env, op, slot, payload):
    global NOW
    lane = slot - 1
    d = controller(env, op == 6 or op >= 10)
    if op >= 10:
        d.ussi_selected = True
        d.ussi_cookie = "1".zfill(16)
        NOW = 3

    def event(now, stamp, seq, kind, body):
        global NOW
        NOW = now
        ROWS.append((seq, [str(seq), str(stamp), "ipc" + str(lane), kind], body))
        d.ussd_poll()

    inv = Invocation()
    d.ussd_call("Initiate", ("*00#",), inv, lane)
    assert inv.reply is None and len(d.writes) == 1
    if op in (4, 5):
        event(1, 1, 1, "0c08/3" if op == 4 else "8001/2", payload)
    elif op == 6:
        order, seq, stamp, now = struct.unpack("<BBHH", payload)
        refused = ("8001/2", bytes([12, 8, 1, 36, 129]))
        unsupported = ("0c08/3", bytes([5, 15, 0]))
        first, second = ((refused, unsupported), (unsupported, refused),
                         (refused, refused), (unsupported, unsupported))[order]
        event(10, 10, 1, *first)
        event(now, stamp, seq, *second)
        assert len(d.writes) == 1
    elif op == 7:
        event(1, 1, 1, "0c08/3", bytes((2, 0x44, 1, 88)))
        assert inv.reply == b"OX"
        inv = Invocation()
        d.ussd_call("Respond", ("1",), inv, lane)
        assert len(d.writes) == 2
        event(2, 2, 2, "0c08/3", payload)
    elif op == 8:
        cancel = Invocation()
        d.ussd_call("Cancel", (), cancel, lane)
        assert cancel.reply == b"O" and len(d.writes) == 2
    elif op == 9:
        NOW = 30_001
        d.ussd_timeout()
    elif op >= 10:
        assert d.writes[0].split()[4] == "30003"
        if op == 11:
            NOW = 4
            d.ussi_event(d.ussi_id + " need TWVudQ==")
            assert inv.reply == b"OMenu"
            NOW = 5
            inv = Invocation()
            d.ussd_call("Respond", ("Так",), inv, lane)
            assert d.writes[1].split()[4] == "30005"
        NOW = 6
        states = ("need", "result", "result", "busy", "cancelled", "expired", "protocol",
                  "failed", "unsupported", "lost", "network1", "network2", "network3", "network4")
        code, data = payload[0], payload[1:]
        value = "!" if code == 2 else base64.b64encode(data).decode() or "-"
        d.ussi_event(" ".join((d.ussi_id, states[code], value)))
    props = PROPS[lane][USSD]
    return (bytes((props["State"].unpack(), int(d.ussi_selected)))
            + field(props["NetworkRequest"].unpack().encode())
            + field(props["NetworkNotification"].unpack().encode())
            + (bytes([int(d.writes[-1].startswith("ussi cancel "))]) if op >= 10 else b"")
            + (inv.reply or b"P"))


def corpus(env):
    sms = env["a22x_sms"]
    letters = sms.GSM.replace("\x1b", "")
    ext = "".join(sms.EXT.values())
    rng = random.Random(20261215)

    def encoding_cases():
        yield ""
        yield from letters + ext + "\x1b\0ї💬"
        for n in range(185):
            yield "A" * n
            yield "€" * n
        for _ in range(1024):
            yield "".join(rng.choices(letters + ext, k=rng.randrange(1, 192)))

    for value in encoding_cases():
        for kind in (1, 2):
            try:
                expected = env["ussd_frame"](kind, value)
            except ValueError:
                expected = None
            yield kind, 0, value.encode(), expected
    yield 3, 0, b"", env["ussd_frame"](3)
    for dcs in range(256):
        for size in (0, 1, 2, 3, 6, 7, 8, 13, 14, 15, 80, 160, 182, 255):
            data = rng.randbytes(size)
            yield 0, dcs, data, env["ussd_text"](dcs, data).encode()
    for dcs in (0x0F, 0x11, 0x44, 0x48, 0x98):
        for size in range(256):
            data = rng.randbytes(size)
            yield 0, dcs, data, env["ussd_text"](dcs, data).encode()
    for letter in range(128):
        for seq in ([letter], [27, letter], [65] * 7 + [letter]):
            data = sms.pack7(seq)
            yield 0, 15, data, env["ussd_text"](15, data).encode()
    for tail in (b"", b"\0", b"\xff", b"\0A", b"\xdc\0", b"\xd8\0\xff"):
        for high in (0xd8, 0xd9, 0xdb, 0xdc, 0xdf):
            data = bytes([high, 0]) + tail
            yield 0, 0x48, data, env["ussd_text"](0x48, data).encode()
    for slot in (1, 2):
        for status in range(256):
            for op in (4, 7):
                for dcs, body in [(15, b""), (0x44, b"OK"), (0x48, "Так".encode("utf-16-be"))]:
                    data = bytes((status, dcs, len(body))) + body + b"\xff\xff"
                    yield op, slot, data, session(env, op, slot, data)
        for code in (0, 1, 0x7fff, 0x8000, 0x8124, 0xffff):
            data = bytes((12, 8, 1)) + struct.pack("<H", code)
            yield 5, slot, data, session(env, 5, slot, data)
        for op in (8, 9):
            yield op, slot, b"", session(env, op, slot, b"")
    for op in (10, 11):
        for code in range(14):
            choices = ("", "Menu", "Так", "💬" * 182, "A\0B") if code < 2 else ("",)
            for text in choices:
                data = bytes([code]) + text.encode()
                yield op, 1, data, session(env, op, 1, data)
    for order in range(4):
        for seq in (2, 3):
            for now in (10, 11, 1509, 1510, 1511):
                for stamp in (0, 9, 10, 11, 1509, 1510):
                    data = struct.pack("<BBHH", order, seq, stamp, now)
                    yield 6, 1, data, session(env, 6, 1, data)


def main():
    if not __debug__:
        raise RuntimeError("assertions required")
    target = os.environ.get("CARGO_BUILD_TARGET", "")
    runner = shlex.split(os.environ["CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER"]) if target else []
    exe = Path(os.environ["CARGO_TARGET_DIR"]) / target / "release/examples/oracle"
    cmd = runner + [str(exe), "--compare-v1"]
    cases = list(corpus(reference()))
    request = b"".join(bytes((op, param)) + field(data) for op, param, data, _ in cases)
    run = subprocess.run(cmd, input=request, capture_output=True, check=True, timeout=90)
    assert not run.stderr
    offset = 0
    counts = Counter()
    for i, (op, param, data, expected) in enumerate(cases):
        record = b"\xff\xff" if expected is None else field(expected)
        if run.stdout[offset:offset+len(record)] != record:
            raise AssertionError(("mismatch at index, operation, parameter, bytes", i, op, param, len(data)))
        offset += len(record)
        counts[("decode", "start", "respond", "cancel", "indication", "verdict",
                "probe", "interactive", "cancel_pending", "timeout", "ussi", "ussi_reply")[op]] += 1
    assert offset == len(run.stdout)
    for invalid in (b"\x00", b"\x00\x00\x00\x04\x00", b"\xff\x00\x00\x00", b"\x01\x00\x01\x04"):
        bad = subprocess.run(cmd, input=invalid, capture_output=True, timeout=10)
        assert bad.returncode == 2 and not bad.stderr and not bad.stdout
    print(json.dumps(dict(result="OFFLINE_PASS", cases=len(cases), counts=counts, bad_framing=4,
                          qemu_user=bool(target), program_sha256=digest(exe.read_bytes()),
                          program_bytes=exe.stat().st_size, request_sha256=digest(request),
                          result_sha256=digest(run.stdout), sources={p.name:v for p,v in EXPECTED.items()},
                          device="NOT_RUN", transport="NOT_RUN"), indent=2))


if __name__ == "__main__":
    main()
