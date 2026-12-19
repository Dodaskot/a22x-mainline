"""Check the four independent captures and produce the auditable method map."""
import argparse
import ast
from collections import Counter
import hashlib
import json
from pathlib import Path
import re

BASELINE = "17a5639100a1e45840d5b123717a8368f648749d"
CURRENT = "3ab839e41b5e48821bbceb79a0ca005595fe5503"
FIX = "36898722d7742d4e90cddc0d25fcf69bb8ab1d86"
ORIGINAL_HASH = "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"
CURRENT_HASH = "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9"
SOURCE = "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py"
D = "native/mm-daemon/src/"
SERVICE = D + "service.rs#Manager::"
PUBLISH = D + "publish.rs#Manager::"
SOURCE_RS = D + "source.rs#"
ENGINE = D + "engine.rs#Work::"
API = D + "api.rs#"
BACKEND = "native/src/backend.rs#Backend::"
PARSER = "native/src/bin/shared/mm_options.rs#"
CANDIDATE = "mm-authority-test/src/lib.rs#"
PASS = "OFFLINE_PASS"
PART = "PARTIAL"
NONE = "NOT_RUN"

# A recorded call proves execution, not equivalence. Downgrade every unexercised
# path and every mismatch. Standalone projection methods never upgrade the daemon.
LINKS = {
    "PerSimRefused.__init__": (PART, "Error suffixes tested. Localized messages were not compared.",
                                ["native/src/lib.rs#Error::mm", D + "bus.rs#failure"]),
    "call_destination": (PART, "Allowed and malformed destinations and unknown properties tested. Length limits untested.",
                         [API + "ordinary", BACKEND + "create_call"]),
    "voice_create_types": (PART, "Wrong number type rejected. No duplicate dictionary key injection.",
                           [API + "fields"]),
    "sms_create_types": (PART, "Nested signed validity rejected. No duplicate dictionary key injection.",
                         [API + "fields", PARSER + "sms_options"]),
    "sms_draft": (PART, "Typed text drafts, empty and binary-only input covered. Not every encoding or validity.",
                  [PARSER + "sms_options", PARSER + "sms_text", BACKEND + "create_sms_with"]),
    "PerSim.__init__": (PART, "Explicit two-line mode exercised. No legacy environment profile.",
                        [SERVICE + "new", PUBLISH + "project"]),
    "PerSim.overlay": (PART, "Covered live SIM2 voice and messaging lists, not all exported properties.",
                       [PUBLISH + "project"]),
    "PerSim.xml_extension": (NONE, "Fixture registers the limited ordinary interfaces directly.",
                             [SERVICE + "discover", D + "bus.rs#methods"]),
    "PerSim.handler": (NONE, "Fixture uses existing private provider dispatch.", [SERVICE + "reply"]),
    "PerSim.exported": (PART, "Present and absent SIM2 tested. Detached service and missing bus untested.",
                        [SERVICE + "visible", PUBLISH + "project"]),
    "PerSim.rebind": (PART, "SIM2 replacement revokes a draft. No service centre or in-progress transfer replacement.",
                      [SERVICE + "update", ENGINE + "interrupt", BACKEND + "update_line"]),
    "PerSim.lane_of": (PART, "Owned children on both lines covered. No unattributed legacy child.",
                       [API + "object", PUBLISH + "paths"]),
    "PerSim.lane_for": (PASS, "Both recognized parent paths resolve to their exact slots.", [API + "line"]),
    "PerSim.own": (PART, "Current and stale child ownership tested. Unattributed inbox paths excluded.",
                   [BACKEND + "create_call", BACKEND + "create_sms_with", PUBLISH + "children"]),
    "PerSim.card_now": (PART, "Both synthetic card sources sampled. Ambiguous SIM1 evidence is Python-only.",
                        [SOURCE_RS + "primary_card", SOURCE_RS + "Source::card", SOURCE_RS + "Source::pair"]),
    "PerSim.token": (PASS, "Both ready and missing witnesses yield or withhold the observed token.",
                     [SOURCE_RS + "Source::sample", SERVICE + "update"]),
    "PerSim.same": (PASS, "Same and replacement witnesses, including identical public properties, tested on both slots.",
                    [SERVICE + "update", PUBLISH + "children"]),
    "PerSim.require": (PART, "Stale and foreign ownership and packet-only SIM2 tested. No emergency or IMS profile.",
                       [D + "main.rs#serve", API + "decode", ENGINE + "perform", "native/src/subscription.rs#Lines::require"]),
    "PerSim.calls_on": (PASS, "Both empty and populated line-local call lists verified.", [PUBLISH + "paths"]),
    "PerSim.publish_calls": (PART, "Verified ListCalls and ownership. Full PropertiesChanged payload untested.",
                             [PUBLISH + "added_or_removed", PUBLISH + "publish"]),
    "PerSim.call_signal": (PART, "Publication executes during call creation. Signal stream not compared field by field.",
                           [PUBLISH + "added_or_removed"]),
    "PerSim.start_call": (PART, "One outgoing synthetic transaction. IMS and fallback dialing excluded.",
                          [ENGINE + "perform", ENGINE + "issue_call"]),
    "PerSim.fallback_dial": (NONE, "No IMS fallback in the private fixture.", []),
    "PerSim.voice_modem": (PART, "List and create covered. Delete and multiparty management outside Invoke.",
                           [API + "ordinary", ENGINE + "perform", SERVICE + "reply"]),
    "PerSim.messages_on": (PART, "Both explicit message lists verified. Legacy mirroring excluded.",
                           [PUBLISH + "paths"]),
    "PerSim.modems_of": (PART, "Explicit SMS only. Legacy dual publication excluded.", [PUBLISH + "added_or_removed"]),
    "PerSim.publish_messages": (PART, "List and authority rows verified. Full property payload untested.",
                                [PUBLISH + "added_or_removed", PUBLISH + "publish"]),
    "PerSim.message_signal": (PART, "Emission executed. Full signal arguments and legacy mirroring untested.",
                              [PUBLISH + "added_or_removed"]),
    "PerSim.preferred_sms_lane": (NONE, "Legacy preference files are never opened in this fixture.", []),
    "PerSim.create_message": (PART, "Both explicit parents and invalid draft properties tested. Legacy choice excluded.",
                              [API + "ordinary", ENGINE + "perform", BACKEND + "create_sms_with"]),
    "PerSim.check_send": (PART, "Synthetic outgoing draft on both slots. Incoming and repeat submission deliberately excluded.",
                          [ENGINE + "perform", BACKEND + "check_sms_submission"]),
    "PerSim.next_lane": (PART, "Both current queue heads covered. No multi-entry stale queue.",
                         [ENGINE + "next_sms"]),
    "PerSim.check_delete": (NONE, "Delete is outside Invoke and the private provider allowlist.", [API + "ordinary"]),
    "PerSim.note_unattributed": (NONE, "Unattributed inbox warning outside this suite.", []),
    "PerSim.ussd_busy": (PART, "Cross-line dialogue and responses tested. USSI excluded.", [ENGINE + "perform"]),
    "AuthorityReply.__init__": (PASS, "Forwarded synchronous and deferred invocations preserve their response channel.",
                                 [PUBLISH + "dispatch", API + "reply"]),
    "AuthorityReply.return_value": (PASS, "Empty, object path and deferred string variants verified.",
                                    [API + "reply", PUBLISH + "publish"]),
    "AuthorityReply.return_dbus_error": (PART, "Error names compared for immediate and deferred responses. Text untested.",
                                         [D + "bus.rs#failure", PUBLISH + "publish"]),
    "ModemAuthority.__init__": (PASS, "Clean startup has no children, two public serials at one and no initial signal.",
                                [SERVICE + "new", SERVICE + "update"]),
    "ModemAuthority.authorize": (PART, "Private UID reader, missing adapter and adapter ownership loss tested. Supervised policy unchanged.",
                                 [SERVICE + "allowed", SERVICE + "sensitive", SERVICE + "mutating"]),
    "ModemAuthority.visible_token": (PART, "Owner and active property gates independently injectable only in the reference.",
                                     [SOURCE_RS + "Source::sample", SERVICE + "snapshot", PUBLISH + "project"]),
    "ModemAuthority.refresh": ("DIFFERENCE", "Native replacement counters and Changed notifications differ from the public Python serials.",
                               [SERVICE + "update", PUBLISH + "publish"]),
    "ModemAuthority.withdraw": ("DIFFERENCE", "Both reject stale callers. SIM2 return advances the native serial differently.",
                                [SERVICE + "update", ENGINE + "interrupt"]),
    "ModemAuthority.bind": ("DIFFERENCE", "Retired primary child is removed immediately in native MM but retained as unbound in Python.",
                            [PUBLISH + "children", BACKEND + "update_line"]),
    "ModemAuthority.snapshot": ("DIFFERENCE", "Typed tuples, pending and capabilities tested. Epoch and internal flag differences retained.",
                                [SERVICE + "snapshot", ENGINE + "flags", PUBLISH + "children"]),
    "ModemAuthority.invoke": ("DIFFERENCE", "All nine routes exercised. Deleted SIM1 child refusal differs. Guard reentry is internal.",
                              [API + "route", API + "decode", API + "ordinary", PUBLISH + "dispatch", ENGINE + "perform"]),
    "ModemAuthority.request": ("DIFFERENCE", "Both public methods exercised. Nested Invoke differences remain.",
                               [SERVICE + "reply", SERVICE + "allowed", SERVICE + "snapshot", PUBLISH + "dispatch"]),
}
PROJECTION = {
    "ModemAuthority.visible_token": ["Observation::visible_token"],
    "ModemAuthority.refresh": ["Authority::refresh"],
    "ModemAuthority.withdraw": ["Authority::withdraw"],
    "ModemAuthority.bind": ["Authority::bind", "Authority::remove"],
    "ModemAuthority.snapshot": ["Authority::snapshot", "Snapshot::line", "Snapshot::child"],
    "ModemAuthority.invoke": ["Snapshot::invoke"],
    "PerSim.require": ["Snapshot::invoke"],
}


def ast_methods(source, expected):
    data = source.read_bytes()
    assert hashlib.sha256(data).hexdigest() == expected
    symbols = {}
    for item in ast.parse(data).body:
        if isinstance(item, ast.ClassDef) and item.name in ("PerSim", "PerSimRefused", "AuthorityReply", "ModemAuthority"):
            for fn in item.body:
                if isinstance(fn, ast.FunctionDef):
                    symbols[f"{item.name}.{fn.name}"] = fn
        elif isinstance(item, ast.FunctionDef) and item.name in LINKS:
            symbols[item.name] = item
    assert set(symbols) == LINKS.keys(), set(symbols) ^ LINKS.keys()
    return symbols


def first(fn):
    return min(d.lineno for d in [fn, *fn.decorator_list])


def load_captures(root):
    captures = {}
    for tree, expected in (("original", ORIGINAL_HASH), ("current", CURRENT_HASH)):
        for cpu, platform in (("host", "host"), ("arm", "arm64-qemu")):
            key = f"{tree}-{cpu}"
            d = json.loads((root / (key + ".json")).read_text())
            assert d["source_sha256"] == expected and d["platform"] == platform
            assert d["target_revision"] == CURRENT and d["overlay"] == FIX
            assert d["physical"] == d["activation"] == "NOT_RUN"
            assert len(d["cases"]) == len(set(c["name"] for c in d["cases"])) == 97
            assert Counter(c["status"] for c in d["cases"]) == {PASS: 83, "DIFFERENCE": 6, "REFERENCE_ONLY": 8}
            assert sum((Counter(c["calls"]) for c in d["cases"]), Counter()) == d["calls"]
            captures[key] = d
    for cpu in ("host", "arm"):
        assert captures["original-" + cpu]["binary"] == captures["current-" + cpu]["binary"]
    assert captures["original-host"]["binary"] != captures["original-arm"]["binary"]
    return captures


def projection(root, cases):
    data = (root / "host-projection.tsv").read_bytes()
    assert data == (root / "arm-projection.tsv").read_bytes()
    rows = {}
    for row in data.decode().splitlines():
        key, value = row.split("\t")
        assert key not in rows
        rows[key] = json.loads(value)
    assert len(rows) == 18
    assert {c["name"] for c in cases if c["status"] != PASS} <= rows.keys()
    by_name = {c["name"]: c for c in cases}
    for key, value in rows.items():
        assert by_name[key]["python"] == value, key
    return [{"name": key, "scope": "standalone Rust projection", "python": by_name[key]["python"],
             "rust": value, "status": PASS, "reason": "Matched both Python captures on host and ARM64 QEMU. Not linked into MM."}
            for key, value in rows.items()]


def check_link(root, link):
    path, symbol = link.split("#")
    assert re.search(r"\bfn\s+" + re.escape(symbol.split("::")[-1]) + r"\b", (root / path).read_text()), link


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--source", choices=("original", "current"), default="original")
    opt = parser.parse_args()
    if not __debug__:
        raise RuntimeError("assertions required")
    root = opt.evidence
    base = root / "base/packaging/a22x"
    original = ast_methods(root / "python-17a5639/packaging/a22x" / SOURCE, ORIGINAL_HASH)
    current = ast_methods(base / SOURCE, CURRENT_HASH)
    captures = load_captures(root)
    control = captures["original-host"]
    cases = [{k: v for k, v in c.items() if k != "calls"} for c in control["cases"]]
    for d in captures.values():
        assert cases == [{k: v for k, v in c.items() if k != "calls"} for c in d["cases"]]
        assert control["synthetic_frames"] == d["synthetic_frames"]
    methods = []
    for symbol, old in original.items():
        new = current[symbol]
        assert ast.dump(old) == ast.dump(new), symbol
        status, reason, rust = LINKS[symbol]
        projected = [CANDIDATE + method for method in PROJECTION.get(symbol, ())]
        for link in rust:
            check_link(base, link)
        for link in projected:
            check_link(Path(__file__).resolve().parents[2], link)
        counts, scenarios = {}, []
        for run, d in captures.items():
            fn = old if run.startswith("original-") else new
            key = f"{symbol}@{first(fn)}"
            counts[run] = d["calls"].get(key, 0)
            seen = [case["name"] for case in d["cases"] if key in case["calls"]]
            if run == "original-host":
                scenarios = seen
            else:
                assert scenarios == seen, (run, symbol)
        assert len(set(counts.values())) == 1
        assert (status == NONE) == (counts["original-host"] == 0), symbol
        fn = old if opt.source == "original" else new
        methods.append(dict(symbol=symbol, lineno=first(fn), def_lineno=fn.lineno, end_lineno=fn.end_lineno,
                            co_firstlineno=first(fn), calls=counts[opt.source + "-host"],
                            calls_by_run={k: v for k, v in counts.items() if k.startswith(opt.source)},
                            rust=rust, standalone_rust=projected, scenarios=scenarios, status=status, reason=reason))
    output = dict(source_sha256=ORIGINAL_HASH if opt.source == "original" else CURRENT_HASH,
                  source_revision=BASELINE if opt.source == "original" else CURRENT,
                  source_path="lib/a22x-d17-auto-v1/a22x-modemd.py", source=SOURCE,
                  target_revision=CURRENT, target_overlays=[dict(revision=FIX, paths=[
                      "native/mm-daemon/src/incoming.rs", "native/mm-daemon/tests/inbox.py"])],
                  methods=methods, cases=cases, architectures=["host", "arm64-qemu"],
                  comparisons=len(cases), simulated=["isolated D-Bus", "synthetic UNIX datagram peer", "temporary card rows"],
                  normalization="Object handles compared by owner, type and pending state. Error text excluded.",
                  standalone_cases=projection(root, cases), binary_sha256={k: v["binary"] for k, v in captures.items() if k.startswith(opt.source)},
                  synthetic_frames=control["synthetic_frames"], physical="NOT_RUN", activation="NOT_RUN",
                  scope="Private in-memory providers. Method calls are per run. Scenarios include setup calls before each observation.")
    print(json.dumps(output, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
