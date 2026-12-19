"""Inside the private test root only. No path, transport or bus overrides."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

BOOT = "12345678-1000-4000-8000-0123456789ab"
RUN = Path("/run/a22x-sim/current.json")
HISTORY = Path("/var/lib/a22x-sim")
FILES = ("last-read.json", "uicc-file.json", "atr.json")
PYTHON = ["/usr/bin/python3", "-I", "-B", "/lab/legacy.py"]


def metric(pid):
    path = Path("/proc") / str(pid)
    cpu = int((path / "schedstat").read_text().split()[0])
    memory = {line.split(":")[0]: int(line.split()[1])
              for line in (path / "smaps_rollup").read_text().splitlines()
              if line.startswith(("Pss:", "Rss:"))}
    switches = {line.split(":")[0]: int(line.split()[1])
                for line in (path / "status").read_text().splitlines()
                if line.startswith(("voluntary_ctxt_switches:", "nonvoluntary_ctxt_switches:"))}
    return dict(cpu_ns=cpu, pss_kib=memory["Pss"], rss_kib=memory["Rss"],
                switches=switches["voluntary_ctxt_switches"],
                preemptions=switches["nonvoluntary_ctxt_switches"])


def io_counts(pid):
    return {line.split(":")[0]: int(line.split()[1])
            for line in (Path("/proc") / str(pid) / "io").read_text().splitlines()
            if line.startswith(("syscr:", "syscw:", "rchar:", "wchar:"))}


def normalized(program):
    data = json.loads(subprocess.check_output(program + ["--json"], timeout=8))
    assert data["live"]["boot_id"] == BOOT and data["live"]["state"] == "LIVE"
    for name in ("utc", "boottime_ns"):
        del data["live"][name]
    return data


def run(program, rounds, *, rust):
    before = RUN.stat().st_ino if RUN.exists() else None
    start = time.monotonic_ns()
    proc = subprocess.Popen(program + ["--collect"], stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True)
    try:
        until = time.monotonic() + 8
        while not RUN.exists() or RUN.stat().st_ino == before:
            assert proc.poll() is None, proc.communicate()
            assert time.monotonic() < until
            time.sleep(.002)
        startup = (time.monotonic_ns() - start) / 1e6
        data = json.loads(RUN.read_bytes())
        assert data["boot_id"] == BOOT and data["state"] == "LIVE"
        if not rounds:
            if rust:
                other = subprocess.run(program + ["--collect"], capture_output=True, timeout=4)
                assert other.returncode and b"WouldBlock" in other.stderr
            return dict(startup_ms=round(startup, 3))
        # A full healthy n084 sample has five fresh opens, four EOF
        # checks and one header read. Count actual reads in the child.
        time.sleep(.25)
        before_io = io_counts(proc.pid)
        before_cpu = metric(proc.pid)
        begin = time.monotonic_ns()
        target = before_io["syscr"] + rounds * 9
        while io_counts(proc.pid)["syscr"] < target:
            assert proc.poll() is None
            assert time.monotonic() < until + rounds / 10
            time.sleep(.02)
        time.sleep(.004)
        after_io = io_counts(proc.pid)
        end = metric(proc.pid)
        elapsed = (time.monotonic_ns() - begin) / 1e6
        delta = {key: after_io[key] - before_io[key] for key in after_io}
        assert delta["syscr"] == rounds * 9, delta
        assert proc.poll() is None
        return dict(startup_ms=round(startup, 3), cpu_ms=(end["cpu_ns"]-before_cpu["cpu_ns"])/1e6,
                    elapsed_ms=round(elapsed, 3), pss_kib=end["pss_kib"], rss_kib=end["rss_kib"],
                    switches=end["switches"]-before_cpu["switches"],
                    preemptions=end["preemptions"]-before_cpu["preemptions"], **delta)
    finally:
        if proc.poll() is None:
            proc.terminate()
        out, err = proc.communicate(timeout=5)
        assert not out and not err, (out, err)


def main():
    if not __debug__ or os.getuid() != 0 or Path("/proc/sys/kernel/random/boot_id").read_text().strip() != BOOT:
        raise SystemExit("requires the isolated synthetic namespace")
    assert Path("/lab/legacy.py").is_file() and Path("/lab/a22x-sim").is_file()
    assert not Path("/run/dbus/system_bus_socket").exists()
    action, count, *rust = sys.argv[1:]
    assert rust in (["/lab/a22x-sim"], ["/usr/bin/qemu-aarch64", "-L", "/arm", "/lab/a22x-sim"])
    if action == "handover":
        previous = None
        for program in (PYTHON, rust, PYTHON):
            run(program, 0, rust=program == rust)
            history = HISTORY / "uicc-file.json"
            note = "one two three four five six seven"
            assert note.count(" ") == 6
            if previous is None:
                saved = json.loads(history.read_bytes())
                saved["last_success"]["report"]["note"] = note
                history.write_text(json.dumps(saved, separators=(",", ":")) + "\n")
            assert json.loads(history.read_bytes())["last_success"]["report"]["note"] == note
            snapshots = [(HISTORY / name).read_bytes() for name in FILES]
            if previous is not None:
                assert snapshots == previous
            previous = snapshots
            assert normalized(PYTHON) == normalized(rust)
            assert subprocess.check_output(PYTHON) == subprocess.check_output(rust)
        proof = HISTORY / "physical-sim1.json"
        assert not proof.exists()
        for present in (False, True):
            if present:
                proof.write_bytes(b'{"verified_at_utc":"2026-01-02T03:04:05.000+00:00","source":"synthetic"}\n')
                os.utime(proof, ns=(1, 1))
            assert normalized(rust)["physical_card_confirmation"] is None
            assert "Перевірка фізичної SIM1" not in subprocess.check_output(rust, timeout=8).decode()
            if present:
                assert proof.stat().st_atime_ns == 1
        result = dict(owners=3, legacy_spaces=6, legacy_preserved=True, rollback="python", histories_preserved=3, public_views=3,
                      second_rust_owner="blocked", missing_confirmation=None,
                      synthetic_confirmation=None, proof_atime="unchanged")
    else:
        assert action in ("python", "rust") and rust == ["/lab/a22x-sim"]
        result = run(rust if action == "rust" else PYTHON, int(count), rust=action == "rust")
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
