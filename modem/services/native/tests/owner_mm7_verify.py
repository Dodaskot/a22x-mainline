"""Read the normalized private MM .7 / owner .6 results. No bus or subprocess."""
import argparse
import hashlib
import json
from pathlib import Path

BASE = "d9f88a92f2069f959b519631c6fb41938b25bb08"
OWNER = "cc4426ba5d01fbc5634e779c1f4b8611dd20a1d9"
PINS = {
    "x": ("11df1a478a6f9373241dd00ba38b4673494727f2b91655ef120e9158531741df",
          "4f0f1f9df7ccf9390f2b7085598d7007f7fda3b2d55707dc150f336649417e0a"),
    "arm": ("30014477e006795246ed142cb7df880ac812349e317a89172df68663cfc62e4a",
            "b95f639dde7d0e847d9199d9e3cb99806ca15b7d1872048265a67dfa7fb22975"),
}
UPSTREAM = "d554525ad2db1ccd2fe3ed733e437d76997e7f443c085b87e6be1fded020bc8f"
CONTRACT = "72fc0068d254b9381833c4914fa81a16449cb4bef8942c9346733ea15539e0c3"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read(folder, arch, probe):
    path = folder / f"{arch}-{probe}.json"
    doc = json.loads(path.read_bytes())
    errors = path.with_suffix(".err").read_bytes()
    assert doc["physical"] == "NOT_RUN" and doc["result"] == "OFFLINE_PASS"
    assert doc["qemu"] is (arch == "arm")
    if probe == "selected":
        assert doc["program"] == PINS[arch][0] and doc["restart_submissions"] == 0
        # Both selected sources deliberately exit on selector withdrawal and
        # independently on competing oFono ownership (return code 73).
        assert errors == b"a22x-modemd: service unavailable\n" * 4
        assert doc["refused"] == {"boot": 98, "package": 99}
    else:
        assert not errors and (doc["mm"], doc["owner"]) == PINS[arch]
    return doc


def slots(rows, key, values):
    assert len(rows) == 2 * len(values)
    assert {(r["slot"], r[key]) for r in rows} == {(s, x) for s in (1, 2) for x in values}


def validate(folder, arch):
    paired = read(folder, arch, "owner_mm7")
    guards = read(folder, arch, "owner_mm7_guard")["guarded"]
    selected = read(folder, arch, "selected")
    control = read(folder, arch, "owner_single_control")
    coverage = read(folder, arch, "owner_mm_pair")
    assert coverage["upstream"] == paired["upstream"] == UPSTREAM
    assert coverage["service"] == paired["service"] == "NOT_RUN"
    assert coverage["retries"] == coverage["wrong_slot_frames"] == control["retries"] == 0
    slots(paired["paths"], "extended", [False, True])
    for row in paired["paths"]:
        expected = {"GetSnapshot": ["", "ua{o(outu)}a{o(utb)}"], "Invoke": ["otosav", "av"]}
        if row["extended"]:
            expected["VoiceOperations"] = ["", "(uu)"]
        assert row["authority"] == expected
        initial, locked, restored, fresh = row["generations"]
        assert (initial, locked) == (1, 0) and fresh > restored > 1
        assert row["neighbor_unchanged"] and row["stale_refusals"] == 16 and row["frames"] == 0
        assert row["invoke_refusals"] == 1 and row["mmcli_reads"] == 2 and row["list_modems"] == 3
    assert paired["restart"] == dict(mm_peers=2, reused_generation=1, stale_refusals=8, frames=0)
    rows = paired["paired_sms"]
    assert len(rows) == 8
    assert {(r["mm"], r["order"][0], r["ofono_state"]) for r in rows} == {
        (i, j, state) for i in (1, 2) for j in (1, 2) for state in ("sent", "failed")}
    for row in rows:
        assert row["mm"] + row["ofono"] == 3 and sorted(row["order"]) == [1, 2]
        assert row["mm_state"] == "sent" and row["frames"] == 4 and row["repeats"] == 0
        assert row["mm_busy_refusal"] == (row["order"][0] == row["mm"])
    slots(paired["lost_sms"], "replacement", [False, True])
    for row in paired["lost_sms"]:
        assert row["marker_retained"] and row["late_success_ignored"] and row["result"] == "failed"
        assert row["frames"] == 2 and row["repeats"] == 0
    reasons = {"before": "refused-generation", "after": "accepted-current", "pending": "refused-pending"}
    assert len(guards) == 12
    for extra in (False, True):
        slots([row for row in guards if row["extended"] == extra], "scenario", reasons)
    for row in guards:
        assert row["admission"] == reasons[row["scenario"]] and row["mm_same"]
        assert row["frames"] == (0 if row["scenario"] == "before" else 2) and row["repeated_writes"] == 0
    slots(control["scenarios"], "mode", ["one", "all", "reject", "unknown", "lost-release",
                                        "dual-control", "dual-all", "dual-one"])
    for row in control["scenarios"]:
        if row["mode"] == "lost-release":
            assert row["reply"] == "uncertain-blocked" and row["tx"] == [7, 2, 3] and row["markers"] == 2
    assert len(coverage["voice"]) == 15 and len(coverage["voice_extra"]) == 12
    for row in coverage["voice_extra"]:
        assert row["tx"].count(9) == 1 and row["markers"] == 2
        if row["mode"].endswith("unconfirmed"):
            assert row["reply"] == "accepted" and row["inventory"] == 2
    assert coverage["mm_client"] == dict(state_changed="iiu", slots=2, pairs=4, mmcli_reads=12,
                                         calls="ao", call_property_types="iii", call_added="o")
    slots(coverage["ussd"], "mode", ["normal", "legacy", "cancel", "cancel-response",
                                       "reject", "unknown", "swap"])
    slots(coverage["ussd_deadlines"], "missing", ["network", "cancel"])
    for row in coverage["ussd_deadlines"]:
        assert row["elapsed_ms"] >= 29000 and row["replies"] == ["Failed"] * row["tx"]
        assert row["retained"] == (2 if row["missing"] == "cancel" else 0)
    assert len(coverage["access"]) == 15 and len(coverage["generation"]) == 4
    assert len(coverage["sim_refusals"]) == 10 and all(r[2] == "NotImplemented" for r in coverage["sim_refusals"])
    return dict(mm=coverage["mm"], owner=coverage["owner"], slots=2, paths=4, mm_restart=1,
                retired_object_refusals=72, sms=8, late_sms=4, rat=15, generation=4,
                guarded=12, controlled_renewal=4, pending_or_stale_preflight=8,
                voice=15, additional_voice=12, single_controls=16, unsupported_sim=10,
                ussd=14, ussd_deadlines=4, policy_refusals=selected["refused"],
                wrong_slot_frames=0, automatic_retries=0)


def verify(inputs, folder):
    assert digest(inputs / "mm-contract-76716e2.json") == CONTRACT
    assert digest(inputs / "ofono-2.19.tar.xz") == UPSTREAM
    results = {}
    for arch in PINS:
        assert tuple(digest(inputs / f"{p}-{arch}") for p in ("mm", "owner")) == PINS[arch]
        results[arch] = validate(folder, arch)
    return dict(result="OFFLINE_PASS", mm_source=BASE, owner_source=OWNER, private_only=True,
                selected_pair_allowed=False, activation_changed=False, real_modem="NOT_RUN",
                bus="private dbus-daemon", architectures=results, upstream=UPSTREAM,
                authority=1, paired_voice_ack="accepted only, state observation required")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = argparse.ArgumentParser()
    parser.add_argument("inputs", type=Path)
    parser.add_argument("results", type=Path)
    options = parser.parse_args()
    print(json.dumps(verify(options.inputs, options.results), indent=2, sort_keys=True))
