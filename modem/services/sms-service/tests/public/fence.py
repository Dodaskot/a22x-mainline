"""One shared submission fence. This separate comparison never issues any I/O."""
import argparse
import json
from pathlib import Path
import subprocess

from records import DAEMON, Trial, oracle, sha


def decision(source, slot):
    trial = Trial(oracle(source), 2, 0, 0)
    for i, lane in enumerate([slot, slot, 3-slot], 1):
        assert trial.call(lane, "Create", "number:s:3030", f"text:s:4{i}") == f"C{i}"
    assert trial.call(slot, "Send", "1", "open") == "Sending"
    assert trial.t.apply("event", slot, 101, 0x040a, 2, bytes([1])*12)
    assert trial.d.sms_pending[2] == 1 and trial.t.parts == 1
    assert trial.poll(30, "ordinary", "ok") == "P/0/check,deliver//Timeout"
    assert trial.d.sms_uncertain == {slot-1}
    same = trial.call(slot, "Send", "2", "open")
    other = trial.call(3-slot, "Send", "3", "open")
    assert (same, other) == ("WrongState", "Sending")
    assert trial.t.parts == 1 and trial.t.lookups == 2 and trial.d.sms_pending[2] == 10
    return ["Timeout", same, other]


def run(args):
    runner = ["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []
    result = subprocess.run([*runner, args.binary, "--exact", "unknown_submit_fences_both_bindings",
                             "--nocapture", "--test-threads=1"], stdout=subprocess.PIPE,
                            timeout=60, check=True, text=True)
    records = [line.split("fence ", 1)[1].split() for line in result.stdout.splitlines() if "fence " in line]
    assert len(records) == 2 and "1 passed; 0 failed" in result.stdout
    rows = []
    for slot, response in enumerate(records, 1):
        assert response == [str(slot), "Timeout", "WrongState", "WrongState"]
        want = decision(args.source, slot)
        for label, py, rust in zip(("timeout", "same", "other"), want, response[1:]):
            assert (py == rust) == (label != "other")
            rows.append(dict(name=f"fence-{slot}-{label}", python=py, rust=rust, equal=py == rust))
    report = dict(source_sha256=sha(args.source.read_bytes()), binary_sha256=sha(args.binary.read_bytes()),
                  architecture="arm64-qemu" if args.sysroot else "host", rows=rows)
    args.out.write_text(json.dumps(report, indent=2, sort_keys=True)+"\n")
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--source", type=Path, default=DAEMON)
    parser.add_argument("--sysroot", type=Path)
    run(parser.parse_args())
