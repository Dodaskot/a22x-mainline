"""Offline cross-check of service traces with selected, hash-pinned Python methods.

Use only generated requests and SEC rows. No daemon imports, device paths,
host bus, network, real clocks, real subscribers, or worker processes.
"""
import ast
import base64
from binascii import unhexlify
from collections import Counter
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shlex
import struct
import subprocess
from types import SimpleNamespace


BASE = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
MODEM = BASE / "a22x-d17-auto-v1/a22x-modemd.py"
SMS = BASE / "a22x-modem/a22x_sms.py"
SOURCES = {
    MODEM: "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9",
    SMS: "8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1",
}
USSD = ".Modem.Modem3gpp.Ussd"
SEC, STATE, SWITCH = object(), object(), object()
NOW = 0
ROWS = bytearray()
PROPS = {}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    data = path.read_bytes()
    if digest(data) != SOURCES[path]:
        raise RuntimeError("Reference hash changed for " + path.name)
    return ast.parse(data)


def snapshot(path, mode, buffering):
    assert path is SEC and mode == "rb" and buffering == 0
    return io.BytesIO(ROWS)


def state(path):
    assert path is STATE
    return "act=33"


def switching(path):
    assert path is SWITCH
    return False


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


class PerSimRefused(Exception):
    pass


def reference():
    sms = {}
    code = [n for n in read(SMS).body if
            (isinstance(n, ast.ImportFrom) and n.module == "string")
            or (isinstance(n, ast.Assign) and n.targets[0].id in ("GSM", "EXT"))
            or (isinstance(n, ast.FunctionDef) and n.name in ("gsm", "to7", "septets", "pack7"))]
    exec(compile(ast.Module(code, []), str(SMS), "exec"), sms)
    env = dict(a22x_sms=SimpleNamespace(**sms), I="", V=Variant, PROPS=PROPS,
               MODEM=0, MODEM2=1, SEC=SEC, STATE=STATE, SWITCH=SWITCH, USSD_WAIT=30,
               re=re, base64=base64, unhexlify=unhexlify, open=snapshot, _read_text=state,
               os=SimpleNamespace(path=SimpleNamespace(exists=switching)),
               secrets=SimpleNamespace(token_hex=lambda _n: "2".zfill(16)),
               PerSimRefused=PerSimRefused, print=lambda *a, **k: None,
               time=SimpleNamespace(monotonic=lambda: NOW / 1000, monotonic_ns=lambda: NOW * 10**6,
                                    clock_gettime_ns=lambda _id: NOW * 10**6, CLOCK_BOOTTIME=7))
    tree = read(MODEM)
    members = {"Modemd": ("ussd_call", "ussd_current", "_ussd_path", "ussd_done", "ussd_send",
                          "ussd_poll", "ussd_timeout", "sec_seen", "_sec_head", "_radio_deadline",
                          "ussi_now", "ussi_modem_clock", "ussi_reset", "ussi_available",
                          "ussi_tick", "ussi_evidence", "ussi_finish_probe", "ussi_request",
                          "ussi_event", "ussi_cancel", "ussi_end"),
               "PerSim": ("ussd_busy",)}
    code = [n for n in tree.body if isinstance(n, ast.FunctionDef)
            and n.name in ("ussd_frame", "ussd_text", "_new_events")]
    for cls in tree.body:
        if isinstance(cls, ast.ClassDef) and cls.name in members:
            code.extend(n for n in cls.body if isinstance(n, ast.FunctionDef)
                        and n.name in members[cls.name])
    exec(compile(ast.Module(code, []), str(MODEM), "exec"), env)
    for name, names in members.items():
        env[name] = type(name, (), {key: env[key] for key in names})
    return env


def controller(env):
    global NOW
    NOW = 0
    ROWS.clear()
    for slot in (0, 1):
        PROPS[slot] = {USSD: dict(State=Variant("u", 1), NetworkRequest=Variant("s", ""),
                                  NetworkNotification=Variant("s", ""))}
    d = env["Modemd"]()
    p = env["PerSim"]()
    p.owner, p.USSD = d, USSD
    p.generations = [7, 8]
    p.require = p.token = lambda lane: p.generations[lane]
    p.same = lambda lane, a, b: a == b == p.generations[lane]
    d.persim = p
    d.ussi_cookie = d.ussi_mode = d.ussi_id = d.ussi_probe = d.ussi_until = None
    d.ussd_gen = d.ussd_inv = d.cs_action = None
    d.ussd_lane = d.sec_seq = 0
    d.present = d.cb_dedicated = True
    d.ims_registered = d.ims_stopping = d.ims_pending_end = d.ussi_selected = False
    d.ims_proc = SimpleNamespace(poll=lambda: None)
    d.call_current = lambda: None
    d.ims_enabled = d.connected = d.cb_read = lambda: True
    d.update = lambda path, name, **fields: PROPS[path][name].update(fields)
    d.invocations = []
    d.writes = []
    d.command = lambda value: d.writes.append(value.encode())
    d.ims_send = lambda value: d.writes.append(value.encode()) or True
    return d


def field(value):
    return struct.pack("<H", len(value)) + value


def observe(d):
    result = bytearray([d.ussi_selected])
    for lane in (0, 1):
        props = PROPS[lane][USSD]
        phase = props["State"].unpack()
        result.extend([phase, phase in (2, 3) and d.ussd_lane == lane and d.ussd_gen is not None])
        for name in ("NetworkRequest", "NetworkNotification"):
            result.extend(field(props[name].unpack().encode()))
    result.append(len(d.invocations))
    for inv in d.invocations:
        result.extend(field(inv.reply or b""))
    result.append(len(d.writes))
    for data in d.writes:
        result.extend(field(data))
    return result


def simulate(env, lane, steps):
    global NOW
    d = controller(env)
    out = bytearray()
    for NOW, action in steps:
        op, value = action[0], action[1:]
        if op in "IRCB":
            method = {"I": "Initiate", "R": "Respond", "C": "Cancel", "B": "Cancel"}[op]
            inv = Invocation()
            d.invocations.append(inv)
            d.ussd_call(method, (value,) if value else (), inv, 1 - lane if op == "B" else lane)
        elif op == "S":
            ROWS.extend(value.encode() + b"\n")
            d.ussd_poll()
        elif op == "T":
            d.ussi_tick()
            d.ussd_timeout()
        elif op in "AE":
            if op == "A":
                d.ims_registered = True
            d.ussi_event(value)
        elif op == "L":
            d.ims_registered = False
            d.ussi_reset()
        elif op == "X":
            d.persim.generations[lane] += 10
            assert not d.ussd_current()
            if lane == 0:
                d.ussi_reset()
        else:
            raise ValueError("unknown generated action")
        out.extend(observe(d))
    return bytes(out)


def encode(text):
    return base64.b64encode(text.encode()).decode() or "-"


def cases():
    init = (0, "I*00#")
    ready = (0, "Aready 0000000000000001 online")
    refused = (1, "S1 1 ipc0 8001/2 0c08012481")
    unsupported = (2, "S2 2 ipc0 0c08/3 050f00")
    menu = (4, "E0000000000000002 need " + encode("Вибір"))
    ussi = [ready, init, refused, unsupported, (3, "I*00#")]
    for lane in (0, 1):
        def row(seq, kind, data):
            return seq, f"S{seq} {seq} ipc{lane} {kind} {data.hex()}"

        def text(status, dcs, body):
            return row(1, "0c08/3", bytes([status, dcs, len(body)]) + body + b"\xff\xff")

        for status in range(256):
            for body in (b"", b"abc"):
                yield "status", lane, [init, text(status, 68, body)]
        for dcs in range(256):
            for body in (b"\x1b", b"\xc3\xf1\xfa\xff\xd8", b"ABC1234", b"\x1b\x01" * 17):
                yield "dcs", lane, [init, text(1, dcs, body)]
        for code in (0, 1, 0x7fff, 0x8000, 0x8001, 0x8124, 0xffff):
            yield "verdict", lane, [init, row(1, "8001/2", b"\x0c\x08\x01" + struct.pack("<H", code))]
        for value in ("*", "^{}€[~]|", "A"*182, "^"*91, "A"*183, "^"*92, "Ж"):
            yield "frame", lane, [(0, "I"+value), (1, "C")]
        need = text(2, 68, b"Menu")
        for value in ("1", "€", "A"*182, "^"*91):
            yield "respond", lane, [init, need, (2, "R"+value), row(2, "0c08/3", b"\x01\x44\x02OK")]
        late = (30001, f"S1 29000 ipc{lane} 0c08/3 0144024f4b")
        yield "queued-answer", lane, [init, late]
        yield "queued-answer", lane, [ready, init, late]
        for suffix in [[(3, "C")], [(1, "B"), (2, "C")], [need, (3, "C")],
                       [(29999, "T"), (30001, "T")], [(3, "X")], [need, (3, "X")]]:
            yield "lifecycle", lane, [init, *suffix]
    for first, second in [("8001/2 0c08012481", "0c08/3 050f00"),
                          ("0c08/3 050f00", "8001/2 0c08012481"),
                          ("8001/2 0c08012481", "8001/2 0c08012481"),
                          ("0c08/3 050f00", "0c08/3 050f00")]:
        for delta in (0, 1, 127, 1498, 1499, 1500, 1501):
            t = delta + 1
            yield "proof", 0, [ready, init, (1, "S1 1 ipc0 "+first), (t, f"S2 {t} ipc0 "+second)]
    for suffix in [[(1501, "T")], [(2, "S2 2 ipc0 0c07/3 01"), (3, "S3 3 ipc0 0c08/3 050f00")],
                   [(2, "S2 2 ipc1 0c07/3 01"), (3, "S3 3 ipc0 0c08/3 050f00")]]:
        yield "proof", 0, [ready, init, refused, *suffix]
    for error in ("busy", "cancelled", "expired", "protocol", "failed", "unsupported",
                  "lost", "network1", "network2", "network3", "network4"):
        yield "ims-errors", 0, [*ussi, (4, "E0000000000000002 "+error+" -")]
    for value in ("", "Menu", "Дякую", "Ένα", "🇺🇦", "1"*182, "😀"*120):
        result = "E0000000000000002 result " + encode(value)
        yield "ims-result", 0, [*ussi, (5, result)]
        for response in ("1", "так", "😀", "1"*182):
            yield "ims-reply", 0, [*ussi, menu, (5, "R"+response), (6, result)]
    for suffix in [[menu], [menu, (5, "C")], [(4, "C")], [(4, "L")], [(4, "X")],
                   [(4, "B"), (5, "C")], [(4, "E0000000000000003 result -"), (5, "C")],
                   [(30002, "T"), (30003, "T")], [menu, (120003, "T"), (120004, "T")]]:
        yield "ims-lifecycle", 0, [*ussi, *suffix]


def main():
    env = reference()
    data = bytearray()
    expected = []
    counts = Counter()
    steps_count = 0
    for name, lane, steps in cases():
        counts[name] += 1
        steps_count += len(steps)
        encoded = "\t".join([str(lane), *(f"{ms}:{action}" for ms, action in steps)])
        data.extend((encoded + "\n").encode())
        expected.append((name, simulate(env, lane, steps)))
    target = os.environ.get("CARGO_BUILD_TARGET", "")
    directory = Path(os.environ["CARGO_TARGET_DIR"]) / target / "release" / "examples"
    runner = shlex.split(os.environ.get("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER", "")) if target else []
    output = subprocess.run([*runner, str(directory / "oracle")], input=data, stdout=subprocess.PIPE,
                            check=True, timeout=180).stdout
    off = 0
    for i, (name, value) in enumerate(expected):
        size, = struct.unpack_from("<I", output, off)
        off += 4
        found = output[off:off+size]
        if found != value:
            pos = next((j for j, (a, b) in enumerate(zip(found, value)) if a != b), min(len(found), len(value)))
            raise AssertionError(f"case {i} {name} diverges at byte {pos}, lengths {size}/{len(value)}")
        off += size
    assert off == len(output)
    print(json.dumps(dict(result="OFFLINE_PASS", cases=len(expected), steps=steps_count,
                          counts=counts, sources={p.name: v for p, v in SOURCES.items()},
                          request_sha256=digest(data), result_sha256=digest(output),
                          target=target or "host"), sort_keys=True, indent=2))


if __name__ == "__main__":
    main()
