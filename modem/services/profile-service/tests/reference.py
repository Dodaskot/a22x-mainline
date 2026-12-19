"""Isolated synthetic APN and AutomaticProfile decision transcript."""
import ast
from dataclasses import dataclass
from functools import lru_cache
import itertools
import json
import os
from pathlib import Path
import re
import stat
import sys
import tempfile
from types import SimpleNamespace as NS
import xml.etree.ElementTree as ET


def definitions(path, names, constants, scope):
    nodes = ast.parse(path.read_bytes(), str(path)).body
    selected = [n for n in nodes
                if isinstance(n, (ast.ClassDef, ast.FunctionDef)) and n.name in names
                or isinstance(n, ast.Assign) and len(n.targets) == 1
                and getattr(n.targets[0], "id", None) in constants]
    assert len(selected) == len(names) + len(constants)
    exec(compile(ast.Module(body=selected, type_ignores=[]), str(path), "exec"), scope)
    return NS(**scope)


def load(root):
    base = Path.cwd().parent / "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1"
    api = definitions(
        base / "a22x-modemd.py",
        {"Row", "valid_apn", "internet_row", "_profile_pairs", "_data_profiles",
         "_local_apn", "apn_auto", "_initial_from_catalogue", "_initial_name", "initial_profile"},
        {"APN_TYPES", "PDP", "HPLMN", "LABEL"},
        dict(__name__=__name__, lru_cache=lru_cache, re=re, ET=ET, Path=Path, dataclass=dataclass,
             os=os, stat=stat, json=json, APN_FILE=str(root / "override"),
             APNS_CONF=str(root / "android"), DATA_PROFILE_FILE=str(root / "index")))
    api.SWITCH = str(root / "switch")
    api.MODEM, api.MM_MODEM = 0, 1
    api.PROPS = {0: {1: {"CurrentModes": NS(unpack=lambda: (8, 0))}}}
    # The class has no OS open/write methods available in this namespace.
    profile = definitions(
        base / "lib/sim2_profile.py", {"AutomaticProfile", "networks"}, set(),
        dict(__name__=__name__, lru_cache=lru_cache, re=re, ET=ET, Path=Path, Records=None,
             HomeRead=None, ReadSettings=None, matched_home=None, os=NS(path=NS(lexists=lambda _: False))))
    return api, profile


def decide(api, cls, mode):
    event = NS(run_ns=10**9, boundary=1, card_event=3, cs_event=4, ps_event=5,
               sample=NS(status="READY", epoch=1, cs=2, ps=2, cs_act=3, ps_act=3))
    key = (10**9, 1, 3)
    bus = object()
    line = NS(bus=bus, last=event, witness=lambda _: key, active_query=False, objects=True,
              generation=1, note=lambda *_: None)
    state = dict(d17q_reg1=1, d17d_lost=0, d17d_flags=0, d17d_run=10**9, d17e_run=10**9)
    owner = NS(bus=bus, owns_bus_name=True, ims_registered=False)
    parent = NS(owner=owner, line=line, flight=None, wake=0, awake=lambda: True, idle=lambda: True,
                clock=lambda: 4*10**9, elapsed=lambda: 4*10**9, port=lambda _: True, status=lambda: state,
                probe=NS(generation_of=lambda _: 1, crosscheck=lambda _: event))
    obj = cls(parent, api, True)
    obj.line, obj.card, obj.home, obj.work = line, key, "00101", "resolved"
    obj.waiting, obj.selected = object(), event
    claims, bodies = [], []
    obj.claim = lambda name, key: claims.append(name)

    def simulate(body, guard):
        assert guard()
        bodies.append(body)
        return mode == 1

    obj.submit = simulate
    obj.decision(obj.waiting, mode != 0)
    assert len(bodies) == len(claims) <= 1
    return obj.work, ((obj.next - parent.elapsed()) // 10**9 if obj.next else 0), bodies


def documents():
    data = [None, b"{}", b"{", b'{"data_profiles_v1":{"00101":null}}',
            b'{"data_profiles_v1":{"00101":["ipv4v6","Data.test"]}}',
            br'{"data_profiles_v1":{"00101":["ipv4v6","da\u0074a.test"]}}',
            b'{"data_profiles_v1":{"00101":["ipv6","data.test"]}}',
            b'{"data_profiles_v1":{"00101":["ip","data.test"]}}',
            b'{"data_profiles_v1":{"00101":["ipv4v6","data.test"],"00102":false}}']
    initial = [None, b"{}", b'{"initial_profiles_v1":{}}',
               b'{"initial_profiles_v1":{"00101":["data.test","attach.test"]}}',
               b'{"initial_profiles_v1":{"00101":["other.test","attach.test"]}}',
               b'{"initial_profiles_v1":{"00101":["Data.test","DATA.TEST"]}}']
    mbpi = b'<serviceproviders><network-id mcc="001" mnc="01"/></serviceproviders>'
    good = b'<apns><apn mcc="001" mnc="01" apn="attach.test" type="default,supl"/></apns>'
    catalogues = [(mbpi, good),
                  (b'<?xml version="1.0"?><!-- fixture --><!DOCTYPE serviceproviders SYSTEM "serviceproviders.2.dtd">' + mbpi, good), (mbpi, b"<apns/>"), (b"<r/>", b"<apns/>"),
                  (b"<r/>", good), (b"<r>", good), (mbpi, b"<apns>"),
                  (mbpi, good.replace(b"default,supl", b"default")),
                  (mbpi, good.replace(b"<apn ", b'<apn carrier_enabled="false" ')),
                  (mbpi, good.replace(b"</apns>", b'<apn mcc="001" mnc="01" apn="other.test"/></apns>'))]
    return itertools.product(data, initial, catalogues)


def run(root):
    api, profile = load(root)
    for data, initial, (mbpi, android) in documents():
        files = [data, initial, mbpi, android]
        for field, raw in zip(["index", "initial-apns.json", "mbpi", "android"], files):
            path = root / field
            path.unlink(missing_ok=True)
            if raw is not None:
                path.write_bytes(raw)
        api._data_profiles.cache_clear()
        api._initial_from_catalogue.cache_clear()
        profile.networks.cache_clear()
        try:
            known = "00101" in profile.networks(root / "mbpi", api.APNS_CONF,
                                                 api.DATA_PROFILE_FILE, api._data_profiles)
        except (ValueError, ET.ParseError):
            known = False
        selection = api.apn_auto("00101") if known else None
        print("D", *(value.hex() if value is not None else "-" for value in files),
              int(known), selection[0] if selection else 0, selection[1] if selection else "", sep="\t")
        if known:
            for mode in range(3):
                work, delay, bodies = decide(api, profile.AutomaticProfile, mode)
                print("Q", mode, work, delay, bodies[0].hex() if bodies else "", sep="\t")


if __name__ == "__main__":
    if not sys.flags.isolated or not sys.flags.no_site or not sys.dont_write_bytecode:
        raise SystemExit("use python3 -I -B -S tests/reference.py")
    with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as scratch:
        run(Path(scratch))
