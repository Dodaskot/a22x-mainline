"""Replay synthetic signals through isolated AST definitions and the Rust probe.

The daemon is never imported. Its lane reader receives an in-memory string.
All differences from raw Python have explicit fail-closed expectations.
"""
import ast
from collections import Counter
import hashlib
from itertools import product
import json
from pathlib import Path
import re
import subprocess
import sys
from typing import NamedTuple

SOURCE = (Path(__file__).resolve().parents[2] /
          "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py")
MAX = 2**64 - 1
UNKNOWN = (0, False)


def oracle():
    raw = SOURCE.read_bytes()
    definitions = {"Slot2Sample", "Slot2Evidence", "slot2_v1", "slot2_v2",
                   "quality", "signal2_quality", "signal2_from_lane"}
    constants = {"_SIGNAL2_MAX", "_SIGNAL2_TTL", "_SIGNAL2_TAIL", "_SLOT2_V1",
                 "_SLOT2_V2", "_SLOT2_VISIBLE", "_SLOT2_INDEX"}
    selected = []
    for node in ast.parse(raw).body:
        if isinstance(node, (ast.ClassDef, ast.FunctionDef)) and node.name in definitions:
            selected.append(node)
        if isinstance(node, ast.Assign) and len(node.targets) == 1:
            target = node.targets[0]
            if isinstance(target, ast.Name) and target.id in constants:
                selected.append(node)
    module = ast.Module(body=selected, type_ignores=[])
    assert len(selected) == len(definitions | constants)
    assert not any(isinstance(n, (ast.Import, ast.ImportFrom)) or
                   isinstance(n, ast.Name) and n.id in ("open", "os", "sys", "subprocess")
                   for n in ast.walk(module))
    scope = {"NamedTuple": NamedTuple, "re": re, "__name__": __name__, "DATA_LANE": object()}

    def read_synthetic(key):
        assert key is scope["DATA_LANE"]
        return scope["fixture"]

    scope["_read_text"] = read_synthetic
    exec(compile(module, "synthetic_signal_reference", "exec"), scope)
    assert (definitions | constants) <= scope.keys()
    return scope, hashlib.sha256(raw).hexdigest()


def snapshot(cs=(2, 33), ps=(2, 33), *, card=3, status="READY", events=None):
    a, x = cs or (-1, -1)
    b, y = ps or (-1, -1)
    circuit, packet = (4 if cs else 0), (5 if ps else 0)
    if events is None:
        events = max(card, circuit, packet)
    return (f"version=2 run_ns=100 channel=195 boundary=2 card_event={card}"
            f" cs_event={circuit} ps_event={packet} epoch=1 events={events} status={status}"
            f" cs={a} ps={b} cs_act={x} ps_act={y}\n")


def direct(row, observed=200, metric="lte_rsrp", quality=50):
    prefix = row.rstrip("\n").replace("version=2 ", "version=1 ", 1)
    return f"{prefix} observed_boot_ns={observed} metric={metric} quality={quality}\n"


def line(gsm=75, lte=105, age=0, count=1, length=6):
    return f"lane=1 sig1=3/6/52/80/0 sig2={count}/{length}/{gsm}/{lte}/{age} rest=0\n"


def samples():
    # Keep raw Python results intact. Tag explicit changes separately in replay.
    for state, rsrp, nr in product(("home", "roaming", "searching"),
                                   (None, -2**31, *range(-150, 2), 2**31 - 1),
                                   (None, -130, -119, -108, -100, -80, -1, 0, 1)):
        yield "primary", state, rsrp, nr
    domains = [None, *product((0, 1, 2, 6), (1, 2, 3, 33, 255))]
    for cs, ps in product(domains, repeat=2):
        row = snapshot(cs, ps)
        codes = {entry[0] for entry in (cs, ps) if entry and entry[0] in (2, 6)}
        state = "home" if codes == {2} else "roaming" if codes == {6} else "searching"
        for metric, value in (("lte_rsrp", 50), ("gsm_asu", 32)):
            yield "secondary", state, row, direct(row, metric=metric, quality=value), 210
        reason = "conflicting_registration" if codes == {2, 6} else ""
        yield "lane", state, row, line(), 0, 0, reason

    for act, metric in ((33, "lte_rsrp"), (2, "gsm_asu")):
        row = snapshot((2, act), None)
        for value in (*range(1001), "00", "01", "+1", "-1", "2.5", "٠", "", MAX):
            yield "secondary", "home", row, direct(row, metric=metric, quality=value), 200
        for reading in range(256):
            for age in (0, 14999, 15000):
                yield "lane", "home", row, line(reading, reading, age), 1, 1, ""
        for age, delay in product((0, 1, 14999, 15000, MAX), (0, 1, 14999, 15000, MAX - 1)):
            reason = "queue_expired" if age + delay >= 15000 else ""
            yield "lane", "home", row, line(age=age), 0, delay, reason

    row = snapshot()
    for observed, now in product((0, 99, 100, 101, 200, MAX-1, MAX, MAX+1, "0100", "+100"),
                                 (0, 99, 100, 200, 15_000_000_099, 15_000_000_100, MAX-1, MAX)):
        yield "secondary", "home", row, direct(row, observed), now
    frame = direct(row)
    for field in frame.split():
        name, value = field.split("=")
        for replacement in ("", "0"+value, "9", "x", " "+value, value+" ", value+" "+field):
            yield "secondary", "home", row, frame.replace(field, f"{name}={replacement}", 1), 200
    for malformed in ("", frame.rstrip(), frame + "\n", frame*2, frame+"x"*513, "é", "x"*512):
        yield "secondary", "home", row, malformed, 200
    for newer in (snapshot(events=6), snapshot(None, None, status="LOCKED", card=2),
                  snapshot(None, None), snapshot(None, (6, 33))):
        state = "roaming" if "ps=6" in newer else "home"
        yield "secondary", state, newer, direct(newer), 210
        yield "lane", state, newer, line(), 0, 0, ""
    old = snapshot().replace("card_event=3 cs_event=4", "card_event=4 cs_event=3")
    yield "secondary", "home", old, direct(old), 200
    yield "lane", "home", old, line(), 0, 0, "pre_card_report"

    for count, length in product((0, 1, "01", MAX), (0, 1, "02", MAX)):
        yield "lane", "home", row, line(count=count, length=length), 0, 0, ""
    for value in ("", "x", "-1", "+0", "10x", "0_", "10/1", "10.0", "١"):
        reason = "malformed_lane" if value in ("10/1", "10.0", "١") else ""
        yield "lane", "home", row, line(age=value), 1, 1, reason
    for malformed in (line().rstrip()+" sig2=1/6/75/80/0", line()+"extra=1",
                      "a"*8192 + line(), line(count=MAX+1), line()+"\0"):
        yield "lane", "home", row, malformed, 1, 1, "malformed_lane"
    for malformed in ("", "lane=1 sig1=2/6/93/105/1", "sig2=1/6/93/105/1",
                      "lane=1 sig2= /6/93/105/1", "lane=1 sig2=1/6/93/105"):
        yield "lane", "home", row, malformed, 1, 1, ""
    yield "lane", "home", row, line(), 4, 3, "clock_regression"


def evaluate(ref, sample):
    operation, state, *args = sample
    reason = ""
    if operation == "primary":
        measurements = {k: v for k, v in zip(("rsrp", "nr_rsrp"), args) if v is not None}
        raw = ref["quality"](state != "searching", measurements)
        if state == "searching":
            reason = "unregistered"
        elif not raw[1]:
            reason = "unmeasured_placeholder"
        wire = tuple("-" if x is None else str(x) for x in args)
    else:
        row, value, *times = args
        evidence = ref["slot2_v2"](row)
        assert evidence is not None
        if operation == "secondary":
            raw = ref["signal2_quality"](value, evidence, times[0])
        else:
            reason = times.pop()
            ref["fixture"] = value
            raw = ref["signal2_from_lane"](evidence)
        wire = (row.encode().hex(), value.encode().hex(), *map(str, times))
    expected = UNKNOWN if reason else raw
    request = "\t".join((operation, state, *wire))
    return request, raw, expected, reason


def main(command):
    if not command:
        raise SystemExit("Pass the release probe command")
    ref, digest = oracle()
    rows = [evaluate(ref, sample) for sample in samples()]
    data = "\n".join(row[0] for row in rows) + "\n"
    result = subprocess.run(command, input=data, capture_output=True, text=True, timeout=90, check=True)
    counts, differences, matches = Counter(), Counter(), Counter()
    unexpected = 0
    for i, ((request, raw, expected, reason), output) in enumerate(zip(rows, result.stdout.splitlines(), strict=True)):
        op = request.partition("\t")[0]
        counts[op] += 1
        want = f"{expected[0]} {str(expected[1]).lower()}"
        if output != want:
            unexpected += 1
            if unexpected <= 8:
                print(f"index={i} operation={op} reference={raw} expected={want} result={output}")
        elif raw != expected:
            assert reason and expected == UNKNOWN
            differences[reason] += 1
        else:
            matches[op] += 1
    print(json.dumps({"source_sha256": digest, "total": len(rows), "operations": counts,
                      "raw_matches": matches, "explicit_unknown_policy": differences,
                      "unexpected": unexpected}, sort_keys=True))
    assert unexpected == 0
    assert counts["secondary"] == matches["secondary"]
    assert sum(matches.values()) + sum(differences.values()) == len(rows)


if __name__ == "__main__":
    main(sys.argv[1:])
