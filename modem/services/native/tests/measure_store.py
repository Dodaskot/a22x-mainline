"""Measure real worker processes using only generated, owner-private staging."""
import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import resource
import select
import signal
from statistics import median
import subprocess
from tempfile import TemporaryDirectory
import time

from runner import SYSROOT
from store_candidate import CANDIDATE, source
from store_fixture import DIGEST, Fixture, PROGRAM, Row, expected, reference, synthetic, typical


def cpu():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def stats(start, before):
    return {"wall_us": (time.perf_counter_ns() - start) // 1000,
            "cpu_us": round((cpu() - before) * 1_000_000)}


def summary(runs):
    return {k: median(row[k] for row in runs) for k in runs[0]}


def invocation(f, rust):
    if rust:
        return [str(PROGRAM), str(f.base), "n084"]
    return ["/bin/sh", str(f.script)]


def cold(parent, raw, rust, rows, tracing=False):
    with Fixture(raw, parent=parent) as f:
        f.inputs(rows)
        cmd = invocation(f, rust)
        if tracing:
            log = f.base / "starts"
            cmd = ["strace", "-qq", "-f", "-s", "0", "-e", "trace=execve",
                   "-e", "status=successful", "-o", str(log)] + cmd
        before = cpu()
        start = time.perf_counter_ns()
        ret = subprocess.run(cmd, cwd=f.base, env=f.env, capture_output=True, timeout=60)
        result = stats(start, before)
        assert ret.returncode == 0 and not ret.stderr
        assert f.files() == expected(rows) and len(f.receipts()) == len(rows)
        if tracing:
            count = sum("execve(" in s for s in log.read_text().splitlines())
            assert count == 1 if rust else count > 1
            return count
        return result


def memory(pid):
    fields = {}
    for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
        if line.startswith(("Pss:", "Rss:")):
            key, value, _ = line.split()
            fields[key[:-1].lower() + "_kib"] = int(value)
    assert len(fields) == 2
    return fields


def idle(parent, raw, rust):
    # The observer watches this process's temporary ordinary file. Send
    # USR1 to our own shell only to turn on its built-in exit condition
    # during the eighth and final polling interval. The worker source is
    # unmodified. Neither the observer nor its CPU time is in the result.
    libc = ctypes.CDLL(None, use_errno=True)
    with Fixture(raw, parent=parent) as f:
        fd = libc.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
        assert fd >= 0
        try:
            assert libc.inotify_add_watch(fd, os.fsencode(f.feed), 0x10) >= 0  # IN_CLOSE_NOWRITE
            f.env.update(A22X_SMS_ONCE="", A22X_SMS_TICK="0.5")
            if rust:
                cmd = invocation(f, True) + ["--idle"]
            else:
                cmd = ["/bin/sh", "-c", """trap 'A22X_SMS_ONCE=1' USR1; . "$1" """,
                       "idle-store", str(f.script)]
            before = cpu()
            start = time.perf_counter_ns()
            with subprocess.Popen(cmd, cwd=f.base, env=f.env, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE) as proc:
                samples = []
                try:
                    for tick in range(1, 9):
                        assert select.select([fd], [], [], 4)[0]
                        event = os.read(fd, 4096)
                        assert len(event) == 16 and int.from_bytes(event[4:8], "little") == 0x10
                        if tick in (2, 4, 6):
                            samples.append(memory(proc.pid))
                        if tick == 7 and not rust:
                            proc.send_signal(signal.SIGUSR1)
                    stdout, stderr = proc.communicate(timeout=3)
                finally:
                    if proc.poll() is None:
                        proc.kill()
            result = stats(start, before)
            assert proc.returncode == 0 and not stderr
            assert stdout == (b"idle 8\n" if rust else b"")
            assert not f.receipts() and not f.files()
            assert not select.select([fd], [], [], 0)[0]
            return dict(**result, **summary(samples))
        finally:
            os.close(fd)


def run(parent, candidate, samples, polls):
    raw = reference()
    variants = [("original", raw, False), ("corrected", source(candidate), False), ("rust", raw, True)]
    result = {}
    groups = {"empty": [], "mixed": typical(),
              "full": [Row(n+1, n%2, synthetic(255, n)) for n in range(16)]}
    for key, rows in groups.items():
        measurements = {name: [] for name, *_ in variants}
        launches = {name: cold(parent, script, rust, rows, True) for name, script, rust in variants}
        for iteration in range(samples):
            offset = iteration % len(variants)
            for name, script, rust in variants[offset:] + variants[:offset]:
                measurements[name].append(cold(parent, script, rust, rows))
        result[key] = dict(records=len(rows), files=len(expected(rows)),
                           execve=launches, samples=measurements,
                           median={name: summary(values) for name, values in measurements.items()})
    if polls:
        measurements = {name: [] for name, *_ in variants}
        for iteration in range(polls):
            offset = iteration % len(variants)
            for name, script, rust in variants[offset:] + variants[:offset]:
                measurements[name].append(idle(parent, script, rust))
        result["idle"] = dict(interval_ms=500, periods=8, samples=measurements,
                              median={name: summary(values) for name, values in measurements.items()})
    fs = subprocess.check_output(["stat", "-f", "-c", "%T", parent], text=True).strip()
    return dict(result="OFFLINE_PASS", physical="NOT_RUN", fs=fs, arch=os.uname().machine,
                elf=hashlib.sha256(PROGRAM.read_bytes()).hexdigest(),
                original=DIGEST, corrected=CANDIDATE, cases=result)


if __name__ == "__main__":
    if not __debug__ or SYSROOT:
        raise SystemExit("use native Python without -O and without emulation")
    parser = argparse.ArgumentParser()
    parser.add_argument("candidate", type=Path, nargs="?")
    parser.add_argument("--staging", type=Path, default=Path("/tmp"))
    parser.add_argument("--samples", type=int, choices=range(1, 16), default=7)
    parser.add_argument("--idle", type=int, choices=range(0, 6), default=3)
    args = parser.parse_args()
    with TemporaryDirectory(prefix="a22x-storage-lab-", dir=args.staging.resolve(strict=True)) as stage:
        print(json.dumps(run(Path(stage), args.candidate, args.samples, args.idle), sort_keys=True))
