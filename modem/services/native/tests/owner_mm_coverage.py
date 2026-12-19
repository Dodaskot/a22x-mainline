"""Bind two real MM/owner runs to the earlier v4 Python differential map.

The old 316 cases, their verdicts and the production baseline are immutable.
Only the optional, private VoiceOperations v1 profile can add method coverage.
"""
import argparse
from collections import Counter
import json
from pathlib import Path

from owner_map import COLUMNS, GAPS, HERE, LEGACY, SOURCE, as_table, sha

OWNER_REV = "0670003ca2f212a65843e5c57dc38f77e925be7d"
MM_REV = "8d98f5ecdb9fc3fc99f5dce8f43f35f622583d7a"
UPSTREAM = "d554525ad2db1ccd2fe3ed733e437d76997e7f443c085b87e6be1fded020bc8f"
PINS = {
    "x": dict(baseline="1164c334fb54f5dc599b32bf9166974185cf82061a092619676de7883f4d0fcb",
              owner="5698eb7dd73528adb1e2181063dae31a20145d1b38febce281781b1cc4d908c5",
              mm="96cad4461e1494b6f99e563c1de7f0c682dbe61e56cac83cbc1232a2052c2a82"),
    "arm": dict(baseline="cef46fa38a8f9b0f07f59717cc4a7b206793bd77784d6122904ba72e6d1a4063",
                owner="9d644d4885d971a3d15b76c5977276d02a64454fc484569e9a0f76c77f020e11",
                mm="483b67e1d1bc60dded179d03db5ec4a8fd61e6ca4da66f554374a1b18fdf38cf"),
}
SIM = ("EnterPin", "ResetPin", "ChangePin", "LockPin", "UnlockPin")
VOICE = ("HoldAndAnswer", "ReleaseAndAnswer", "SendTones")
PROBE = "native/tests/owner_mm_pair.py"
EMPTY = "native/tests/owner_mm_unbound.py"


def checked_baseline(path, arch):
    pin = PINS[arch]
    data = path.read_bytes()
    assert sha(data) == pin["baseline"]
    old = json.loads(data)
    assert old["physical"] == "NOT_RUN" and old["private"] and old["qemu"] == (arch == "arm")
    assert old["target_revision"] == OWNER_REV and old["binary_sha256"] == pin["owner"]
    assert old["source_sha256"] == LEGACY == sha(SOURCE.read_bytes())
    assert old["oracle_sha256"] == sha((HERE / "tests/owner_diff.py").read_bytes())
    assert old["provider_sha256"] == sha((HERE / "tests/owner_diff_provider.py").read_bytes())
    assert len(old["cases"]) == 316 and old["summary"]["counted"] == 910
    assert {row["method"] for row in old["methods"] if row["status"] == "GAP"} == (
        {"OfModem._sim"} | {"OfModem.m_SimManager_" + m for m in SIM} |
        {"OfModem.m_VoiceCallManager_" + m for m in VOICE})
    for row in old["methods"]:
        for symbol, digest in zip(row["rust"], row["rust_sha256"].split(","), strict=True):
            assert sha((HERE.parent / symbol.split("#")[0]).read_bytes()) == digest
    return old


def check_voice(data):
    sessions = {(row["slot"], row["mode"]): row for row in data["voice"]}
    assert len(sessions) == len(data["voice"]) == 15
    for slot in (1, 2):
        modes = ["legacy", "hold", "release", "unknown", "reject", "release-unknown", "release-reject"]
        if slot == 2:
            modes.append("fresh")
        for mode in modes:
            row = sessions[slot, mode]
            assert row["generation"] == (2 if mode == "fresh" else 1)
            if mode == "legacy":
                assert row["tx"] == [1]
                continue
            assert row["active"] == "ok" and row["invalid"] == "InvalidFormat"
            assert row["idle"] == "NotAvailable"
            release = mode.startswith("release")
            assert row["operation"] == ("ReleaseAndAnswer" if release else "HoldAndAnswer")
            status = {"unknown": "Timedout", "reject": "Failed"}.get(mode.removeprefix("release-"), "ok")
            assert row["reply"] == status and row["call_events"] == (4 if status == "ok" else 2)
            query = status == "Failed" or (not release and status == "ok")
            assert row["tx"] == [1, 8, 8, 8, 8, 7, 9] + ([7] if query else [])
    assert data["python_voice"] == [
        dict(slot=slot, idle="Failed", invalid="InvalidFormat", active="NotImplemented",
             hold="NotImplemented", release="NotImplemented", tx=[1, 7]) for slot in (1, 2)]
    assert data["sim_refusals"] == sorted([[s, m, "NotImplemented"] for s in (1, 2) for m in SIM])
    assert data["python_sim_refusals"] == data["sim_refusals"]
    trace = data["reference_trace"]
    assert trace["calls"] == {"677": 10, "686": 2, "692": 2, "698": 2, "704": 2,
                              "710": 2, "770": 2, "773": 2, "776": 6}
    assert set(trace["observed"]).isdisjoint(trace["unvisited"])
    empty = data["empty_slots"]
    assert data["empty_probe"] == sha((HERE.parent / EMPTY).read_bytes())
    assert empty["transport"] is False and empty["grants"] == 0 and empty["slots"] == 2
    assert empty["result"] == "NotImplemented" and empty["per_adapter"] == {m: 4 for m in SIM}
    assert empty["calls"] == {"677": 10, "686": 4, "692": 4, "698": 4, "704": 4, "710": 4}


def check_ussd(data):
    rows = {(row["slot"], row["mode"]): row for row in data["ussd"]}
    assert len(rows) == len(data["ussd"]) == 14
    expected = dict(normal=["ok", "ok"], legacy=["ok", "ok"], cancel=["ok", "Terminated"],
                    reject=["Failed", "ok"], unknown=["Failed", "Failed"], swap=["NotAvailable", "Terminated"])
    expected["cancel-response"] = ["ok", "ok", "Terminated"]
    for slot in (1, 2):
        for mode, replies in expected.items():
            row = rows[slot, mode]
            menu = mode in ("normal", "legacy", "cancel-response")
            tx = ["Initiate"] + (["Respond"] if menu else [])
            if mode not in ("normal", "legacy"):
                tx.append("Cancel")
            assert row["tx"] == tx and row["replies"] == replies
            assert row["retained"] == (2 if mode in ("unknown", "swap") else 0)
            states = ["idle", "active"] + (["user-response", "active"] if menu else [])
            if mode == "reject":
                states.append("active")
            assert row["states"] == states + ([] if row["retained"] else ["idle"])
    assert all(29999 <= row["elapsed_ms"] < 46000 for row in data["ussd_deadlines"])
    assert [{k: v for k, v in row.items() if k != "elapsed_ms"} for row in data["ussd_deadlines"]] == [
        dict(slot=slot, missing="cancel" if cancel else "network", replies=["Failed"] * (1 + cancel),
             retained=2 * cancel, tx=1 + cancel) for slot in (1, 2) for cancel in (0, 1)]


def checked_pair(path, arch):
    data = json.loads(path.read_bytes())
    assert data["result"] == "OFFLINE_PASS" and data["qemu"] == (arch == "arm")
    assert all(data[key] == "NOT_RUN" for key in ("service", "physical", "audio"))
    assert data["profile"] == "private voice-fixture v1" and data["bus"] == "private dbus-daemon"
    assert data["mm"] == PINS[arch]["mm"] and data["owner"] == PINS[arch]["owner"]
    assert data["python"] == LEGACY and data["upstream"] == UPSTREAM
    assert data["probe"] == sha((HERE.parent / PROBE).read_bytes())
    assert data["retries"] == data["wrong_slot_frames"] == 0
    assert data["clients"] == ["list-modems", "list-calls"]
    lte, nsa = 16384, 49152
    expected_access = [
        ["both-lte", lte, lte], ["sim2-nr", lte, nsa], ["both-nr", nsa, nsa],
        ["wrong-channel", nsa, lte], ["channel-restored", nsa, nsa], ["stale", nsa, lte],
        ["fresh", nsa, nsa], ["sim1-nr", nsa, lte], ["sim2-gsm", nsa, 8],
        ["sim2-home", nsa, nsa], ["old-indication", nsa, lte], ["sim2-roaming", nsa, nsa],
        ["node-replaced", nsa, lte], ["both-lte-again", lte, lte], ["node-created-late", nsa, lte],
    ]
    assert data["access"] == expected_access
    assert len(data["generation"]) == 4
    assert {(r["profile"], r["rapid"]) for r in data["generation"]} == {
        (a, b) for a in (False, True) for b in (False, True)}
    for row in data["generation"]:
        assert row["tx"] == 0 and row["primary"] >= 4 and row["secondary"] == [2, 3, 4]
        assert row["primary_events"] in ((2, 4) if row["rapid"] else (4,))
    check_voice(data)
    check_ussd(data)
    return data


def normalized(data):
    """The card watcher may observe the intermediate withdrawal separately."""
    cleaned = {k: v for k, v in data.items() if k not in ("mm", "owner", "qemu")}
    cleaned["ussd_deadlines"] = [{k: v for k, v in row.items() if k != "elapsed_ms"}
                                 for row in data["ussd_deadlines"]]
    cleaned["generation"] = [{k: v for k, v in row.items() if k not in ("primary", "primary_events")}
                             for row in data["generation"]]
    return cleaned


def overlay(old, evidence, arch, path):
    rows = [r.copy() for r in old["methods"]]
    trace = evidence["reference_trace"]
    empty = evidence["empty_slots"]
    visited = set(trace["observed"]) | set(empty["observed"])
    focus = set()
    for row in rows:
        if row["status"] != "GAP":
            continue
        span = set(range(row["from"], row["through"] + 1))
        focus.update(span)
        hits = sorted(span & visited)
        key = str(row["from"])
        row.update(oracle=PROBE, oracle_sha256=evidence["probe"], python_oracles=PROBE,
                   python_calls=trace["calls"][key], visited_lines=hits)
        if row["method"].startswith("OfModem.m_SimManager_") or row["method"] == "OfModem._sim":
            row.update(oracle=PROBE + "," + EMPTY, python_oracles=PROBE + "," + EMPTY,
                       oracle_sha256=evidence["probe"] + "," + evidence["empty_probe"],
                       python_calls=row["python_calls"] + empty["calls"][key])
            note = ("На MM 0.1.5 обидва адаптери повертають NotImplemented без передач. "
                    "Позитивного маршруту керування SIM немає.")
        else:
            assert row["method"].split("_")[-1] in VOICE and set(hits) == span
            note = ("Обидві SIM через приватний VoiceOperations v1. Python на прямому MM і Rust "
                    "без цього профілю повертають NotImplemented для активного виклику або пари.")
            if row["method"].endswith("SendTones"):
                note += " Без активного виклику Rust повертає NotAvailable, Python повертає Failed."
            row.update(status="INTENTIONAL", verdict="FULL", counted=row["unique_lines"])
        row.update(note_uk=note, reason=note)
    assert len(focus) == 43 and focus == set(trace["observed"] + trace["unvisited"])
    assert visited <= focus and focus - visited == {689, 695, 701, 707, 713}
    assert all(SOURCE.read_text().splitlines()[n - 1].strip() == "else:" for n in focus - visited)
    gaps = [r for r in rows if r["verdict"] != "FULL"]
    assert len(gaps) == 6 and sum(r["unique_lines"] for r in gaps) == 30
    assert sum(r["counted"] for r in rows) == 923
    assert sum(r["unique_lines"] for r in rows) == 953
    # Keep the original trace and all case classifications in the original file.
    # This profile covers three more methods. It does not rerun or redefine
    # those 316 cases, or turn 10 refused SIM requests into successful actions.
    summary = dict(source_lines=1181, functions=len(rows), classes=len(old["classes"]),
                   unique_method_lines=953, counted=923, remaining=30,
                   functions_by_status=Counter(r["status"] for r in rows),
                   baseline_counted=910, additional_conditional_lines=13,
                   traced_focus_lines=len(visited), mm_traced_focus_lines=len(trace["observed"]),
                   non_executable_focus_lines=sorted(focus - visited))
    return dict(schema="a22x-ofono-private-coverage-v1", source_sha256=LEGACY,
                target_revision=OWNER_REV, binary_sha256=evidence["owner"], qemu=evidence["qemu"],
                physical="NOT_RUN", service="NOT_RUN", private=True, profile=evidence["profile"],
                mm_revision=MM_REV, mm_sha256=evidence["mm"], pair_sha256=sha(path.read_bytes()),
                oracle_sha256=evidence["probe"], baseline_map_sha256=PINS[arch]["baseline"],
                baseline_trace_sha256=old["reference_trace_sha256"], baseline_summary=old["summary"],
                pair=evidence, summary=summary, classes=old["classes"], methods=rows)


def build(baseline, target, logs):
    maps = {}
    for arch, log in logs.items():
        old = checked_baseline(baseline / arch / "mapping.json", arch)
        data = checked_pair(log, arch)
        maps[arch] = overlay(old, data, arch, log)
    canonical = normalized(maps["x"]["pair"])
    assert canonical == normalized(maps["arm"]["pair"])
    assert maps["x"]["summary"] == maps["arm"]["summary"]
    # Baseline polling stopped after one extra observation on QEMU. Preserve
    # the original per-CPU counts and reject any new behavioral difference.
    for left, right in zip(maps["x"]["methods"], maps["arm"]["methods"], strict=True):
        if left["method"] in ("Adapter.manager_call", "Adapter.live_modems"):
            assert (left["python_calls"], right["python_calls"]) == (152, 153)
            assert all(left[k] == right[k] for k in left if k != "python_calls")
        else:
            assert left == right
    target.mkdir(parents=True, exist_ok=False)
    for arch, result in maps.items():
        folder = target / arch
        folder.mkdir()
        (folder / "mapping.json").write_text(json.dumps(result, indent=2, sort_keys=True,
                                                         ensure_ascii=False) + "\n")
        as_table(folder / "mapping.tsv", COLUMNS, result["methods"])
        as_table(folder / "gaps.tsv", GAPS, (r for r in result["methods"] if r["verdict"] != "FULL"))
        (folder / "pair.json").write_bytes(logs[arch].read_bytes())
    summary = dict(result="OFFLINE_PASS", normalized_sha256=sha(json.dumps(canonical, sort_keys=True).encode()),
                   profile=maps["x"]["profile"], service="NOT_RUN", physical="NOT_RUN",
                   summary=maps["x"]["summary"],
                   mapping_sha256={k: sha((target / k / "mapping.json").read_bytes()) for k in logs})
    (target / "coverage.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
    print(json.dumps(summary, sort_keys=True))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test assertions are required")
    parser = argparse.ArgumentParser()
    parser.add_argument("--baseline", type=Path, required=True, help="directory with {x,arm}/mapping.json")
    parser.add_argument("--x", type=Path, required=True)
    parser.add_argument("--arm", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    build(args.baseline, args.output, {"x": args.x, "arm": args.arm})
