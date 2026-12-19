"""Map observed methods without counting the disconnected paired adapter."""
import argparse
import ast
from collections import Counter
import hashlib
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[4]
PKG = ROOT / "packaging/a22x"
SOURCE = "lib/a22x-d17-auto-v1/a22x-modemd.py"
RELATIVE = Path("packaging/a22x/modem-userspace/root-usr/lib/a22x") / SOURCE
ORIGINAL = "17a5639100a1e45840d5b123717a8368f648749d"
CURRENT = "47f7e100e3ad2e12baea7f190ed6e9f5ceff85a9"
HASHES = {
    ORIGINAL: "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9",
    CURRENT: "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9",
}
I = "inbox-service/src/lib.rs#Inbox::"
W = "inbox-service/src/writer.rs#Inbox::"
A = "inbox-service/src/archive.rs#Inbox::"
V = "inbox-service/src/snapshot.rs#Inbox::"
C = "inbox-core/src/lib.rs#"
S = "sms-service/src/lib.rs#Service::"
B = "native/src/backend.rs#Backend::"
CHILD = "native/src/bin/shared/mm_child.rs#mm_child"
PASS, PART, DIFF = "OFFLINE_PASS", "PARTIAL", "DIFFERENCE"
METHODS = {
    "sms_file_lane": (PASS, "Exact .sim1.hex, .sim2.hex and legacy source discrimination. Publication decisions separate.",
                      [C + "file_slot", "inbox-io/src/lib.rs#Record::slot"]),
    "Modemd.attach_secondary_store": (PART, "Python gate only. Active D18 refuses an injected store before begin. No D17 adapter in Rust.", []),
    "Modemd.sms_poll": (DIFF, "Explicit and legacy incoming, hold, gaps and assembly exercised. Historical and binary exceptions differ. Outbox expiry excluded.",
                        [I + "poll_with", I + "observe", I + "publish", C + "State::drain"]),
    "Modemd.sms_received": (DIFF, "Raw MM dictionary Storage differs. Incoming text, source, timestamp, ownership and changes checked. Paired insertion excluded.",
                            [I + "incoming", I + "publish", V + "snapshot", S + "received", CHILD]),
    "Modemd._sms_key": (DIFF, "Native equality also preserves binary octets, PID, DCS and port boundaries.",
                         [C + "State::observe"]),
    "Modemd.sms_repeat": (DIFF, "Independent TP-MMS copies archive on the same line. Distinct same-length binary bodies remain independent in Rust.",
                           [C + "State::observe", A + "archive", A + "finish_archive"]),
    "Modemd.sms_list": (PART, "PerSim branches observed. Legacy single-modem branch and full bus signal payload excluded.",
                         [S + "list", V + "snapshot"]),
    "Modemd.message_call": (PART, "List, ordinary incoming Delete, foreign refusal and local drafts exercised. No Send or hardware.",
                            [S + "prepare", S + "archived", A + "delete", A + "finish_archive"]),
    "PerSim.own": (PART, "Per-line ownership and aliases visible. Adapter child binding not exercised.",
                    [B + "incoming", S + "received", V + "snapshot"]),
    "PerSim.messages_on": (PASS, "Ordered lists on both lines, explicit routing, alias and mirrored modes, mixed incoming objects and drafts.",
                            [S + "list", S + "message"]),
    "PerSim.modems_of": (PASS, "Primary, secondary, legacy primary alias and both mirrored targets observed on creation and removal.",
                          [S + "message", "sms-service/src/lib.rs#Targets::contains"]),
    "PerSim.publish_messages": (PART, "Both Messages values verified on every observation. Full PropertiesChanged payload outside the driver.",
                                [S + "list", V + "snapshot"]),
    "PerSim.message_signal": (PART, "Targets and Added or Deleted transitions checked. No bus delivery or unpublished secondary endpoint.",
                               [S + "received", S + "message", S + "archived"]),
    "PerSim.check_delete": (PASS, "Own, foreign, mirrored, primary alias and already absent local children. No second archive.",
                            [S + "prepare", S + "message", A + "delete"]),
    "PerSim.note_unattributed": (DIFF, "Python warns about legacy input and shows it on the primary modem. Rust retains it as unowned history.",
                                  [I + "history", W + "admit"]),
}
# D18 performs the role, not the D17 sealed-cut protocol. Never count either
# as Rust coverage of the original private method.
ALTERNATIVES = {
    "attach": [I + "attach", I + "history", "inbox-io/src/lib.rs#Spool::scan"],
    "snapshot": [W + "queue", W + "poll_writer", W + "admit", V + "snapshot"],
    "_confirmed": [W + "poll_writer", W + "admit"],
    "_one_cut": [I + "poll_with", I + "publish"],
    "refresh": [I + "refresh", I + "poll_with"],
    "valid": [I + "healthy", V + "publication"],
    "dismiss_primary": [A + "delete", A + "finish_archive"],
    "_retire": [I + "interrupt", B + "update_line"],
    "call": [S + "prepare", S + "list", S + "archived"],
    "get": [S + "view", V + "snapshot"],
    "props": [S + "list", V + "snapshot"],
}


def check_link(link):
    path, symbol = link.split("#")
    assert re.search(r"\bfn\s+" + re.escape(symbol.split("::")[-1]) + r"\b", (PKG / path).read_text()), link


def load_source(path, revision):
    data = path.read_bytes()
    assert hashlib.sha256(data).hexdigest() == HASHES[revision]
    symbols = {}
    for item in ast.parse(data).body:
        if isinstance(item, ast.FunctionDef) and item.name in METHODS:
            symbols[item.name] = item
        if isinstance(item, ast.ClassDef):
            for fn in item.body:
                if isinstance(fn, ast.FunctionDef):
                    name = f"{item.name}.{fn.name}"
                    if item.name == "_Sms2Inbox" or name in METHODS:
                        symbols[name] = fn
    assert METHODS.keys() <= symbols.keys() and len(symbols) == len(METHODS) + 15
    return symbols


def capture(evidence, kind, revision, cpu):
    path = evidence / f"receive-{kind}-{cpu}.json"
    doc = json.loads(path.read_bytes())
    assert doc["source_revision"] == revision and doc["source_sha256"] == HASHES[revision]
    assert doc["target_baseline"] == CURRENT
    assert doc["architecture"] == ("host" if cpu == "host" else "arm64-qemu")
    assert doc["physical"] == doc["activation"] == "NOT_RUN"
    assert not doc["reachability"]["attached"] and not doc["reachability"]["store_events"]
    assert Counter(row["status"] for row in doc["cases"]) == {PASS: 97, DIFF: 7}
    assert len({c["name"] for c in doc["cases"]}) == 104
    assert all((c["python"] == c["rust"]) == (c["status"] == PASS) for c in doc["cases"])
    assert all(not name.startswith("_Sms2Inbox.") for c in doc["cases"] for name in c["calls"])
    return doc


def build(symbols, revision, target, docs):
    control = docs["host"]
    cases = [{k: v for k, v in c.items() if k not in ("calls", "python_storage", "rust_storage")}
             for c in control["cases"]]
    cases.append(dict(name="paired-store-guard", python=False, rust=None, status="REFERENCE_ONLY",
                      scope="D18 PerSim attach_secondary_store",
                      reason="The original guard refuses the injected store before begin. No D17 source exists in this build."))
    methods = []
    for symbol, fn in symbols.items():
        first = min(d.lineno for d in [fn, *fn.decorator_list])
        name = f"{symbol}@{first}"
        calls = sum(c["calls"].get(name, 0) for c in control["cases"])
        observed = [c["name"] for c in control["cases"] if name in c["calls"]]
        if name in control["reach_calls"]:
            calls += control["reach_calls"][name]
            observed.append("paired-store-guard")
        replacement = []
        if symbol in METHODS:
            status, reason, rust = METHODS[symbol]
            assert calls > 0 and observed, symbol
        else:
            assert symbol.startswith("_Sms2Inbox.") and not calls and not observed
            status, rust = "NOT_RUN", []
            reason = "Offline paired adapter has no active D18 caller. Active alternatives do not implement its receipt protocol."
            replacement = ALTERNATIVES.get(fn.name, [])
        for link in rust + replacement:
            check_link(link)
        methods.append(dict(symbol=symbol, lineno=first, def_lineno=fn.lineno, end_lineno=fn.end_lineno,
                            co_firstlineno=first, calls=calls, calls_by_run={cpu: calls for cpu in docs},
                            rust=rust, active_d18_role=replacement, scenarios=observed, status=status, reason=reason))
    return dict(source_path=SOURCE, source_revision=revision, source_sha256=HASHES[revision],
                target_revision=target, target_baseline=CURRENT, methods=methods, cases=cases,
                comparisons=104, reference_only=1, architectures=["host", "arm64-qemu"],
                profile="D18 real PerSim and SMS handlers with synthetic files. Three routing modes. No physical I/O.",
                not_exercised=["D17 sealed paired source", "radio", "network", "actual MMS collector",
                               "live D-Bus", "owner activation", "outgoing transmission"],
                projection="List contents and changes sorted for unscheduled batches. Ordered direct, send and mirror scripts. Synthetic paths local.",
                storage="Raw mm_child in 47f7e10. Later Manager::object_view is outside this comparison.",
                evidence={cpu: dict(binary_sha256=d["driver_sha256"], scenarios_sha256=d["scenarios_sha256"])
                          for cpu, d in docs.items()})


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--target", required=True)
    opt = parser.parse_args()
    if not __debug__ or not re.fullmatch(r"[a-f0-9]{40}", opt.target):
        raise RuntimeError("assertions and a full target revision required")
    root = opt.evidence
    earlier = load_source(root / "original" / RELATIVE, ORIGINAL)
    current = load_source(ROOT / RELATIVE, CURRENT)
    assert earlier.keys() == current.keys()
    reference = None
    for kind, revision, symbols, output in [("original", ORIGINAL, earlier, "mapping.json"),
                                           ("current", CURRENT, current, "mapping-current.json")]:
        docs = {cpu: capture(root, kind, revision, cpu) for cpu in ("host", "arm")}
        assert docs["host"]["cases"] == docs["arm"]["cases"]
        assert docs["host"]["reach_calls"] == docs["arm"]["reach_calls"]
        assert docs["host"]["driver_sha256"] != docs["arm"]["driver_sha256"]
        result = build(symbols, revision, opt.target, docs)
        if reference is not None:
            assert reference["cases"] == result["cases"] and reference["evidence"] == result["evidence"]
        reference = result
        print(kind, Counter(m["status"] for m in result["methods"]), Counter(c["status"] for c in result["cases"]))
        (root / output).write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
