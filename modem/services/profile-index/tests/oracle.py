# SPDX-License-Identifier: GPL-2.0-or-later
"""Run the original Python functions on synthetic in-memory documents only."""
import ast
import functools
import io
import json
from pathlib import Path, PurePosixPath
import random
import re
import stat
import struct
import sys
from types import SimpleNamespace


class Memory(io.BytesIO):
    def fileno(self):
        return 1


def reference():
    source = (Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x"
              / "lib/a22x-d17-auto-v1/a22x-modemd.py")
    tree = ast.parse(source.read_bytes())
    names = {"APN_TYPES", "HPLMN", "LABEL", "valid_apn", "_profile_pairs",
             "_data_profiles", "apn_auto", "_initial_name"}
    chosen = []
    for statement in tree.body:
        if isinstance(statement, ast.FunctionDef) and statement.name in names:
            chosen.append(statement)
        if isinstance(statement, ast.Assign) and any(
                isinstance(t, ast.Name) and t.id in names for t in statement.targets):
            chosen.append(statement)
    assert len(chosen) == len(names)
    env = {
        "json": json, "re": re, "stat": stat, "lru_cache": functools.lru_cache,
        "APN_FILE": "synthetic/apn", "DATA_PROFILE_FILE": "memory", "APNS_CONF": None,
        "Path": PurePosixPath,
        "open": lambda *args: Memory(env["raw"]),
        "os": SimpleNamespace(
            O_RDONLY=0, O_NONBLOCK=1, O_NOFOLLOW=2,
            open=lambda *args: 1, fdopen=lambda *args: Memory(env["raw"]),
            fstat=lambda _: SimpleNamespace(st_mode=stat.S_IFREG)),
        # The target, after JSON selection and normalisation, is our boundary.
        "_initial_from_catalogue": lambda path, home, target: ("ok", target),
    }
    exec(compile(ast.Module(chosen, type_ignores=[]), "<reference>", "exec"), env)
    return env


REF = reference()
HOME = "00001"
OTHER = "000002"
DATA = "data_profiles_v1"
INITIAL = "initial_profiles_v1"


def expected(raw, home):
    if not REF["HPLMN"].fullmatch(home):
        return "I", "I"
    REF["raw"] = raw
    REF["_data_profiles"].cache_clear()
    index = REF["_data_profiles"]("memory")
    if index is None:
        data = "I"
    elif home not in index:
        data = "A"
    elif index[home] is None:
        data = "B"
    else:
        kind, name, _, _ = REF["apn_auto"](home)
        data = f"D{kind}/{name}"

    # Select a matching candidate to expose the pure JSON pair, without
    # conflating the caller's source match and XML check with JSON validity.
    try:
        candidate = json.loads(raw)[INITIAL][home][0].lower()
    except (ValueError, KeyError, TypeError, IndexError, AttributeError, RecursionError):
        candidate = "no-match"
    result = REF["_initial_name"](home, candidate)
    if result is None:
        initial = "I"
    elif isinstance(result, tuple):
        initial = f"P{candidate}/{result[1]}"
    else:
        initial = "A"
    return data, initial


def packed(obj):
    return json.dumps(obj, separators=(",", ":"), ensure_ascii=False).encode()


def cases():
    seed = {DATA: {HOME: ["ipv4v6", "Data-1.TEST"], OTHER: None}}
    pair = {INITIAL: {HOME: ["DATA-1.test", "Attach-2.TEST"]}}
    for sample in [{}, seed, pair, {DATA: {}}, {INITIAL: {}}, {**seed, **pair},
                   {DATA: None}, {INITIAL: None}, [], True, 42, "not a map", None]:
        for home in [HOME, OTHER, "000001", "", " 00001", "0000", "0000000", "００００１"]:
            yield packed(sample), home
    for sample in [seed, pair, {**seed, "extra": [{"🌐": "💡"}, {}, [1, -3.1e-9, True, None]]}]:
        text = json.dumps(sample, ensure_ascii=False, indent=2)
        for enc in ["utf-8", "utf-8-sig", "utf-16", "utf-16-le", "utf-16-be",
                    "utf-32", "utf-32-le", "utf-32-be"]:
            raw = text.encode(enc)
            yield raw, HOME
            yield raw[:-1], HOME

    for raw in [
        b"", b"   ", b"{", b"[]", b"{}null", b'{"a":1,"a":2}',
        br'{"x":[1,{"deep":[{"key":0,"\u006bey":1}]}]}',
        br'{"data_profiles_v1":{"00001":null,"0000\u0031":null}}',
        br'{"initial_profiles_v1":{"00001":["a","b"],"00001":["c","d"]}}',
        br'{"\u0064ata_profiles_v1":{"00001":["i\u0070","Ab\u0043"]}}',
        br'{"initial_profiles_v1":{"00001":["a\u0042","d\u0065"]}}',
        br'{"x":"\ud83d\udca1","y":{"z":[[],[null],[0,2.1e-3]]}}',
        b'{"x":[' + b"[" * 800 + b"0" + b"]" * 800 + b"]}",
        b'{"x":[' + b"[" * 1100 + b"0" + b"]" * 1100 + b"]}",
        b'{"x":[' + b"[" * 65536 + b"0" + b"]" * 65536 + b"]}",
        b'{"x":' + b"1" * 4300 + b"}", b'{"x":' + b"1" * 4301 + b"}",
    ]:
        yield raw, HOME
    names = ["", "a", "Z", "-", "a.b", "a..b", "-a", ".x", "x.", "x-", "0-0", "a---z",
             "a_b", "a b", "a\t", "a\x00", "é", "Ｋ", "a" * 63, "a" * 64,
             "a" * 63 + "." + "b" * 35, "a" * 63 + "." + "b" * 36,
             None, True, False, 1, 0.1, [], {}]
    wrong = [None, False, True, [], {}, 0, "data", ["ip"], ["ip", "a", None]]
    for root in [DATA, INITIAL]:
        valid = seed[DATA][HOME] if root == DATA else pair[INITIAL][HOME]
        for row in wrong:
            for mapping in [{HOME: row}, {HOME: valid, OTHER: row}]:
                yield packed({root: mapping}), HOME
        for key in ["0", "0000", "0000011", "００００２", "0000 ", "0000+", "00001\n"]:
            yield packed({root: {HOME: valid, key: valid}}), HOME

    for name in names:
        for proto in ["ip", "ipv6", "ipv4v6", "ipv4", "IP", None, True, 6, [], {}]:
            yield packed({DATA: {HOME: [proto, name]}}), HOME
        for target in names:
            yield packed({INITIAL: {HOME: [name, target]}}), HOME

    rng = random.Random(1600)
    for _ in range(600):
        other = f"{rng.randrange(2, 99999):05d}"
        name = rng.choice(names)
        rows = {HOME: ["ipv4v6", "D.test"], other: [rng.choice(["ip", "ipv6", "IP"]), name]}
        meta = {"x": [[[0, -100, 1.5], {"nested": True}]], "z": [[], {}, None, False]}
        raw = packed({"meta": meta, DATA: rows})
        yield raw, rng.choice([HOME, OTHER, other])
        off = rng.randrange(len(raw))
        yield raw[:off] + rng.choice([b"", b"]", b" ", b'\\', b"0", b"\0"]) + raw[off + 1:], HOME


for blob, query in cases():
    first, second = expected(blob, query)
    for field in [blob, query.encode(), first.encode(), second.encode()]:
        sys.stdout.buffer.write(struct.pack("<I", len(field)))
        sys.stdout.buffer.write(field)
