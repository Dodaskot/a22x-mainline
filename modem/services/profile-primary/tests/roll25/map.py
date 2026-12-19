"""Cross-check every recorded projection, track contracts and verify source provenance."""
import ast
from collections import Counter
import csv
from functools import cache
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

assert __debug__ and sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
here = Path(__file__).resolve().parent
result = Path(sys.argv[1]).resolve()
rev = sys.argv[2]
assert rev in {"18ba908eff64138648a7b5d50a6e4dcbbb35c590", "17301684cd74f87f94540ce01ac1910aeda62a1a"}
ordered = rev.startswith("17301684")
py_rev = "17a5639100a1e45840d5b123717a8368f648749d"
py_rel = "lib/a22x-d17-auto-v1/a22x-modemd.py"
py_path = "modem-userspace/root-usr/lib/a22x/" + py_rel
py_hash = "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"


@cache
def source(revision, rel):
    spec = revision + ":packaging/a22x/" + rel
    return subprocess.check_output(["git", "show", spec])


def digest(content):
    return hashlib.sha256(content).hexdigest()


py_file = source(py_rev, py_path)
assert digest(py_file) == py_hash
tree = ast.parse(py_file)
symbols = {cls.name + "." + fn.name: (min([fn.lineno, *(n.lineno for n in fn.decorator_list)]), fn.end_lineno)
           for cls in tree.body if isinstance(cls, ast.ClassDef)
           for fn in cls.body if isinstance(fn, ast.FunctionDef)}
with (here / "gaps.tsv").open() as f:
    gaps = list(csv.DictReader(f, delimiter="\t"))
assert len(gaps) == 5 and sum(int(row["lines"]) for row in gaps) == 315
for row in gaps:
    assert row["source"] == py_rel and symbols[row["method"]] == (int(row["from"]), int(row["through"]))

files = {}
for row in (result / "source-prefix.tsv").read_text().splitlines():
    original, rel, tested = row.split()
    raw = source(rev, "native/mm-daemon/" + rel)
    assert digest(raw) == original and rel not in files
    child = {"profiles": "primary", "primary": "verify_primary",
             "service": "verify_service", "source": "verify_source"}.get(Path(rel).stem)
    if child:
        raw += (f'\n#[cfg(test)]\n#[allow(dead_code)]\n#[path = "{child}.rs"]\n'
                f'pub(crate) mod {child};\n').encode()
    assert digest(raw) == tested
    files[rel] = original
assert all(f"src/{name}.rs" in files for name in ("main", "primary", "profiles", "source", "service"))


def read(name, is_rust):
    raw = (result / name).read_text()
    if is_rust:
        assert f"test result: ok. {7 + int(ordered)} passed; 0 failed" in raw
    rows = {}
    for line in raw.splitlines():
        if is_rust:
            _, found, line = line.partition("R25\t")
            if not found:
                continue
        group, key, trace, detail = line.split("\t", 3)
        assert trace and detail and (group, key) not in rows
        if not is_rust:
            json.loads(detail)
        rows[group, key] = (trace, detail)
    if is_rust:
        out = "".join("\t".join((*tag, *rows[tag])) + "\n" for tag in sorted(rows))
        (result / name.replace(".log", ".tsv")).write_text(out)
    return rows


python = read("python.tsv", False)
host = read("host.log", True)
arm = read("arm64.log", True)
assert host == arm and python.keys() == host.keys()
counts = dict(tray=400, advance=384, presence=224, invoke=24, identity=20, sequence=20,
              lifecycle=12, visibility=7, reexport=1)
if ordered:
    counts.update(tray_owner=400, presence_up=8, presence_down=256)
assert Counter(group for group, key in host) == counts

primary = "native/mm-daemon/src/primary.rs#"
mm = "native/mm-daemon/src/service.rs#"
decoder = "native/mm-daemon/src/source.rs#"
owner = "profile-primary/src/owner.rs#"
second = "profile-primary/src/secondary.rs#"
service = "profile-service/src/service.rs#"
effects = "mm-sim-state/src/effects.rs#"
view = "mm-sim-state/src/visibility.rs#"
methods = {
    "AutomaticSecond.advance": (
        {"advance", "sequence"},
        [primary + "advance_secondary", owner + "advance", owner + "deferred",
         second + "advance", second + "deferred", second + "finish", service + "observe", service + "lost"],
        "DIFFERENCE",
        "384 admission decisions agree. Four sequence differences include a second Python reset "
        "and its receivers callback. Rust retires stale bindings and limits a passive resample to one."),
    "Modemd.set_present": (
        {"presence", "presence_up", "presence_down"},
        [view + "set_present"] + ([view + "apply"] if ordered else []),
        "OFFLINE_PASS" if ordered else "PARTIAL",
        ("Ordered typed effects, failure to export before announcement, optional saved modes and "
         "idle/edge transitions. The owner supplies a parsed mode and reconciles failed external work."
         if ordered else "Only edge, mode, clear-data and stop-service flags. Ordered owner callbacks are absent.")),
    "Modemd.sim_call": (
        {"invoke"},
        [mm + "reply", mm + "discover", mm + "mutating", mm + "sensitive",
         "native/mm-daemon/src/bus.rs#methods", "native/src/bin/shared/contract.rs#validate_with",
         "native/src/bin/private_bus/mm_signatures.rs#methods"],
        "DIFFERENCE",
        "Manager replies Unsupported for all four methods. Twelve SendPin/SendPuk errors differ. "
        "Only empty strings are used. No successful operation, credential or delivery is tested."),
    "Modemd.sim_identity": (
        {"identity", "lifecycle", "tray_owner"},
        [primary + "plan", primary + "sync", primary + "finish", primary + "dispatch", primary + "interrupt",
         owner + "sim_identity", effects + "sim_identity", effects + "execute_home", effects + "reselect",
         effects + "complete", effects + "expire", view + "observe_at"],
        "DIFFERENCE",
        "Synthetic HOME and removal lifecycle. Rust checks owner, radio, freshness and deadline. "
        "An explicit interrupt on a lost read clears the cached result. Displayed operator fields and "
        "the live event reader are outside the projection."),
    "Modemd.sync_primary_sim": (
        {"tray", "visibility", "reexport"},
        [view + "primary_status", view + "sync_primary_sim", view + "observe_at", view + "publish_sim",
         view + "confirm_export", decoder + "primary_card", decoder + "primary",
         mm + "update", mm + "discover", mm + "snapshot"],
        "DIFFERENCE",
        "Manager hides the modem on four transitions. Rust also combines lost-READY cleanup "
        "with tray reconciliation. The definitive export refusal now permits a fresh observation.")
}
assert set(methods) == {row["method"] for row in gaps}
lookup = {g: name for name, (groups, _, _, _) in methods.items() for g in groups}
assert set(counts) <= set(lookup)
cases = []
contrasts = Counter()
for (group, key), (py, _) in sorted(python.items()):
    rs = host[group, key][0]
    entry = dict(name=f"{group}.{key}", scope=lookup[group], python=py, rust=rs,
                 status="OFFLINE_PASS", reason="Identical recorded projection.")
    expected = None
    contract = []
    reason = None
    if group == "tray":
        # Neither mask this flag nor treat the extra cleanup as a link change.
        previous = "READY"
        for label, p, r in zip(key.split("."), py.split("|"), rs.split("|"), strict=True):
            assert p[:2] == r[:2] and p[3:] == r[3:]
            removed = label in {"CARD_NOT_PRESENT", "CARD_ERROR", "ABSENT"}
            lost_ready = previous == "READY" and label != "READY"
            assert p[2] == str(int(removed))
            assert r[2] == str(int(removed or lost_ready))
            previous = label
        if ordered:
            assert host["tray_owner", key] == host["tray", key]
            assert python["tray_owner", key][0] == rs
        if py != rs:
            expected = py, rs  # Both sides checked independently, per transition above.
            reason = "The Rust observation also forgets the cached route on loss of READY."
            if ordered:
                contract = [view + "observe_at"]
                reason += " Python sim_identity performs this before calling sync_primary_sim. See tray_owner." + key
    elif group == "visibility" and key in {"CARD_ERROR", "CARD_NOT_PRESENT", "NO_REPORT", "INSIDE_PF_ERROR"}:
        missing = key in {"CARD_NOT_PRESENT", "CARD_ERROR"}
        expected = ("1111|1000|1111" if missing else "1111|1111|1111", "1111|0000|1111")
        reason = "Manager drops the complete line. Python preserves the modem and may retain the SIM link."
    elif group == "invoke":
        method, lock, busy = key.split(".")
        if method in {"SendPin", "SendPuk"}:
            match = lock == {"SendPin": "2", "SendPuk": "4"}[method]
            expected = ("InProgress" if busy == "1" else "InvalidArgs" if match else "WrongState", "Unsupported")
            reason = "The current dispatch lacks the Python busy, lock and argument decision."
        else:
            assert py == rs == "Unsupported"
    elif group == "identity":
        start = "inspect,begin:100:-"
        if key in {"off", "unregistered", "owner_lost", "service_busy", "hidden"}:
            expected = start, ":000:-"
            contract = [primary + "plan", owner + "sim_identity", effects + "sim_identity"]
            reason = "Admission requires ownership, idle service, radio, packet registration and an exposed SIM."
        elif key in {"stale", "gap", "other", "empty", "wrong_card"}:
            answer = {"stale": "010:00101", "wrong_card": "010:00101", "gap": "000:-"}.get(key, "100:-")
            expected = start + "|drain:" + answer, start + "|drain:001:-"
            contract = [effects + "execute_home", primary + "dispatch"]
            reason = "Rejected evidence leaves a sent request uncertain. Old owner or card evidence has no Python gate."
        elif key in {"timeout", "retry_boundary"}:
            expected = (start + ("|drain:100:-" if key == "timeout" else "|drain,inspect,begin:100:-"),
                        start + "|:101:-")
            contract = [effects + "expire", primary + "sync"]
            reason = "The 4.5 second deadline holds an unresolved request and prevents another automatic Begin."
        elif key == "read_error":
            prefix = start + "|drain:010:00101|"
            expected = prefix + ":010:00101", prefix + ":000:-"
            reason = "Python keeps cached HOME. The fixture explicitly interrupts the Rust owner on lost evidence."
    elif group == "sequence":
        if key == "line_bus":
            expected = "detach,withdraw,detach:000:ok", "detach,withdraw:000:ok"
            reason = "The Python profile observes two resets, while the Rust plan emits a single detach."
        elif key == "receivers":
            expected = "settings,receivers,track:100:ok", "settings,track:100:ok"
            reason = "No matching receivers callback is produced by the Rust scheduling path."
        elif key == "unlock_stale":
            expected = "passive,track:100:ok", "passive,detach,withdraw:000:ok"
            contract = [service + "lost", service + "observe"]
            reason = "A spent callback may survive, but the old profile binding cannot track another card."
        elif key == "defer_twice":
            expected = "defer:100:EAGAIN", "defer,detach,withdraw:000:ok"
            contract = [second + "deferred"]
            reason = "After one passive 24 ms resample a second deferral retires the line."
    elif group == "reexport":
        assert key == "same_witness" and py == rs == "000|101|011"
    if expected is not None:
        assert py == expected[0] and rs == expected[1] and py != rs and reason
        entry.update(status="DIFFERENCE", reason=reason)
        if contract:
            entry.update(contract="INTENTIONAL", contract_source=contract, contract_reason=reason)
    else:
        assert py == rs, (group, key, py, rs)
    contrasts[entry.get("contract", entry["status"])] += 1
    cases.append(entry)
assert contrasts == ({"OFFLINE_PASS": 1387, "INTENTIONAL": 350, "DIFFERENCE": 19} if ordered else
                     {"OFFLINE_PASS": 723, "INTENTIONAL": 14, "DIFFERENCE": 355}), contrasts

rows = []
sources = {}
for gap in gaps:
    name = gap["method"]
    _, rust, status, reason = methods[name]
    for symbol in rust:
        rel, fn = symbol.split("#")
        data = source(rev, rel)
        sources[rel] = digest(data)
        assert len(re.findall(rb"\bfn\s+" + fn.encode() + rb"\s*\(", data)) == 1, symbol
    selected = [item["name"] for item in cases if item["scope"] == name]
    assert selected
    start, end = symbols[name]
    rows.append(dict(symbol=name, lineno=start, end_lineno=end, rust=rust, scenarios=selected,
                     status=status, reason=reason))
assert sum(len(row["scenarios"]) for row in rows) == len(cases)
raw = {name: digest((result / name).read_bytes())
       for name in ("source-prefix.tsv", "python.tsv", "host.tsv", "arm64.tsv")}
fixtures = {name: digest((here / name).read_bytes())
            for name in ("prepare.py", "private_bus.py", "oracle.py", "verify_primary.rs", "verify_service.rs",
                         "verify_source.rs", "gaps.tsv")}
assert raw["host.tsv"] == raw["arm64.tsv"]
mapped = dict(source_path=py_rel, source_sha256=py_hash, source_revision=py_rev, target_revision=rev,
              target_overlays=[], architectures=["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu (QEMU)"],
              methods=rows, cases=cases, counts=counts, verdicts=dict(contrasts), source_files=sources,
              fixtures=fixtures, results=raw,
              limits=["Synthetic data and inert owner callbacks only. No daemon was started.",
                      "The isolated test crate adds cfg(test) child declarations and the SIM state dependency.",
                      "Test-only HOME, empty arguments, no credential, hardware, real system bus or mobile network.",
                      "See README.uk.md for compared fields, missing integrations and projections."])
output = result / "mapping.json"
output.write_text(json.dumps(mapped, ensure_ascii=False, indent=2, sort_keys=True) + "\n")
print(rev, len(cases), dict(contrasts), digest(output.read_bytes()))
