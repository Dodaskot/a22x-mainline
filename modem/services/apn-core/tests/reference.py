"""Run only the original APN definitions against generated, isolated files."""
import ast
from dataclasses import dataclass
from functools import lru_cache
import itertools
import json
import os
from pathlib import Path
import random
import re
import stat
import sys
import tempfile
import xml.etree.ElementTree as ET


def load(root):
    source = (Path(__file__).resolve().parents[2] /
              "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py")
    tree = ast.parse(source.read_bytes(), str(source))
    functions = {"valid_apn", "Row", "internet_row", "_profile_pairs", "_data_profiles",
                 "_local_apn", "apn_auto", "_initial_name", "_initial_from_catalogue",
                 "initial_profile"}
    constants = {"PDP", "HPLMN", "LABEL", "APN_TYPES"}
    selected = []
    for node in tree.body:
        if isinstance(node, (ast.ClassDef, ast.FunctionDef)) and node.name in functions:
            selected.append(node)
        if (isinstance(node, ast.Assign) and len(node.targets) == 1
                and getattr(node.targets[0], "id", None) in constants):
            selected.append(node)
    assert len(selected) == len(functions) + len(constants)
    scope = dict(__name__=__name__, dataclass=dataclass, lru_cache=lru_cache, json=json,
                 os=os, stat=stat, re=re, ET=ET, Path=Path, APN_FILE=str(root / "override"),
                 APNS_CONF=str(root / "apns.xml"), DATA_PROFILE_FILE=str(root / "index.json"))
    exec(compile(ast.Module(body=selected, type_ignores=[]), str(source), "exec"), scope)
    return scope


def row(attrs="", name="Attach.test", mnc="01"):
    return f"<apn mcc='001' mnc='{mnc}' apn='{name}' {attrs}/>"


def documents():
    good = row("type='default,supl'")
    yield f"<apns>{good}</apns>".encode()
    yield None
    yield b""
    yield b"\xff"
    for template in [
        "<apns>{}</apns>", "<apns>{}<other/></apns>", "<apns>{}</bad>",
        "<apns xmlns='urn:fixture'>{}</apns>", "<r>{}</r>", "<apns>{}<apn/></apns>",
        "<!-- <!Entity --><apns>{}</apns>", "<!-- <!DOCTYPE --><apns>{}</apns>",
        "<?xml version='1.0' encoding='utf-8'?><apns>{}</apns>",
        "<?xml version='1.0' encoding='unknown'?><apns>{}</apns>",
        "<apns><apn>{}</apn></apns>", "<apns><![CDATA[{}]]></apns>",
        "<apns><apn mcc='001' mnc='01' apn='DATA.test'/>{}</apns>",
    ]:
        yield template.format(good).encode()
    choices = [
        "", "type='DEFAULT,SuPl'", "type='supl, default'", "type='default,supl,supl'",
        "type='mms'", "type='default'", "type='*'", "type=''", "type=' '",
        "type='default,supl' carrier_enabled='true' protocol='IPV4v6'",
        "type='default,supl' user=''", "type='default,supl' carrier='fixture'",
        "type='default,supl' xmlns:n='urn:test' n:carrier='fixture'",
        "type='default,supl' xmlns:n='urn:test'", "type='default,supl' extra=''",
        "type='default,supl' carrier_enabled='false'", "carrier_enabled='unknown'",
        "protocol='IPv4' roaming_protocol='IP'", "protocol='ipv6'", "protocol='bad'",
        "roaming_protocol='ipv6'", "auth='0'", "authtype='-1' user='!'",
        "authtype='0' password='?'", "authtype='1'", "user='-'", "password='reopen'",
        "user=' '", "password='é'", "user='" + "!" * 99 + "'", "user='" + "!" * 100 + "'",
    ] + [f"{key}='1'" for key in ["mvno_type", "mvno_match_data", "proxy", "port", "roaming",
                                  "databearer", "bearer", "bearer_bitmask", "network_type_bitmask",
                                  "profile_id", "carrier_id", "apn_set_id"]]
    for attrs in choices:
        for body in [row(attrs), good + row(attrs), row(attrs) + good]:
            yield f"<apns>{body}</apns>".encode()
    rng = random.Random(661)
    for _ in range(120):
        rows = [row(rng.choice(choices), rng.choice(["attach.test", "Data.test", "-bad",
                "a..b", "K.test", "a" * 64, "a" * 63, "a&#46;test"]),
                rng.choice(["01", "01", "010"])) for _ in range(rng.randrange(1, 6))]
        yield ("<apns>" + "".join(rows) + "</apns>").encode()


INDICES = [
    ("absent", None),
    ("absent", "{}"),
    ("blocked", '{"data_profiles_v1":{"00101":null}}'),
    ("invalid", "not-json"),
    ("invalid", '{"data_profiles_v1":{"00101":null,"00101":null}}'),
    ("2:Data.test", '{"data_profiles_v1":{"00101":["ip","Data.test"]}}'),
    ("5:Data.test", '{"data_profiles_v1":{"00101":["ipv6","Data.test"]}}'),
    ("6:Data.test", '{"data_profiles_v1":{"00101":["ipv4v6","Data.test"]}}'),
]
POLICIES = [
    ("absent", None),
    ("absent", '{"initial_profiles_v1":{"00102":["Data.test","attach.test"]}}'),
    ("invalid", "broken-link"),
    ("invalid", '{"initial_profiles_v1":{},"initial_profiles_v1":{}}'),
    ("invalid", '{"initial_profiles_v1":{"00101":["Data.test","DATA.TEST"]}}'),
    ("invalid", '{"initial_profiles_v1":{"00102":["-bad","Attach.test"]}}'),
    ("other.test:attach.test", '{"initial_profiles_v1":{"00101":["other.test","attach.test"]}}'),
    ("DATA.test:ATTACH.test", '{"initial_profiles_v1":{"00101":["DATA.test","ATTACH.test"]}}'),
]
WANTED = [None, (2, "data.test", "", ""), (6, "DATA.test", "", ""), (6, "data.test", "!", ""),
          (6, "data.test", "", "?"), (6, "data.test", "", "")]


def replace(path, value):
    path.unlink(missing_ok=True)
    if value == "broken-link":
        path.symlink_to("missing-fixture")
    elif value is not None:
        path.write_text(value)


def fields(row):
    return ",".join(map(str, row)) if row else "-"


def transcript(root):
    oracle = load(root)
    for index, xml in enumerate(documents()):
        home = "00101" if index < 150 or index % 3 else "001010"
        path = Path(oracle["APNS_CONF"])
        path.unlink(missing_ok=True)
        if xml is not None:
            path.write_bytes(xml)
        oracle["_initial_from_catalogue"].cache_clear()
        local = oracle["_local_apn"](home)
        attach = oracle["_initial_from_catalogue"](str(path), home, "attach.test")
        print("C", home, xml.hex() if xml is not None else "-", fields(local), attach or "", sep="\t")
        cases = [(INDICES[0], POLICIES[0], None, False),
                 (INDICES[-1], POLICIES[-1], WANTED[-1], False)]
        if index == 0:
            cases = itertools.product(INDICES, POLICIES, WANTED, [True, False])
        for (indexed, data), (initial, policy), wanted, override in cases:
            if home != "00101":
                indexed, initial = "absent", "absent"
            replace(Path(oracle["DATA_PROFILE_FILE"]), data)
            replace(root / "initial-apns.json", policy)
            replace(Path(oracle["APN_FILE"]), "broken-link" if override else None)
            oracle["_data_profiles"].cache_clear()
            auto = oracle["apn_auto"](home)
            name = oracle["_initial_name"](home, "data.test")
            payload = oracle["initial_profile"](home, wanted)
            print("Q", indexed, initial, fields(wanted), int(override), fields(auto),
                  name or "", payload.hex() if payload is not None else "", sep="\t")


if __name__ == "__main__":
    if not sys.flags.isolated or not sys.dont_write_bytecode or not sys.flags.no_site:
        raise SystemExit("use python3 -I -B -S tests/reference.py")
    with tempfile.TemporaryDirectory(dir=os.environ.get("EVIDENCE")) as directory:
        transcript(Path(directory))
