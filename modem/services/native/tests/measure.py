"""Host-only measurement of identical replay requests. No system bus access."""
import argparse
import gzip
import hashlib
import json
import lzma
import os
import select
from pathlib import Path
import platform
import resource
import statistics
import subprocess
import sys
import time

from differential import BINARY, frame
from reference import HERE, options, selection
from runner import SYSROOT

SAMPLE = b"100 " + frame()
WARM = 3072
COUNT = 50000
REPS = 3


def measure(command):
    start = time.monotonic_ns()
    run = subprocess.run(command, input=SAMPLE, stdout=subprocess.PIPE, timeout=30, check=True)
    if run.stdout != b"ps\n":
        raise RuntimeError("cold replay differed")
    cold_ms = (time.monotonic_ns() - start) / 1e6
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        try:
            # One stdout buffer is flushed by both binaries. The process then
            # waits for more input, so memory is sampled before exit.
            child.stdin.write(SAMPLE * WARM)
            child.stdin.flush()
            if not select.select([child.stdout], [], [], 10)[0]:
                raise TimeoutError("no response after warmup")
            prefix = os.read(child.stdout.fileno(), 4096)
            proc = Path("/proc") / str(child.pid)
            mem = {s.split(":")[0]: int(s.split()[1])
                   for s in (proc/"smaps_rollup").read_text().splitlines()
                   if s.startswith(("Rss:", "Pss:"))}
            elapsed_start = time.monotonic_ns()
            response, _ = child.communicate(SAMPLE * COUNT, timeout=30)
            wall_ms = (time.monotonic_ns()-elapsed_start) / 1e6
        except BaseException:
            child.kill()
            child.wait()
            raise
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if child.returncode or prefix + response != b"ps\n" * (COUNT + WARM):
        raise RuntimeError(("warm replay differed", command[0], child.returncode, len(prefix), len(response), 3 * (COUNT + WARM)))
    return dict(cold_one_ms=cold_ms, pss_kib=mem["Pss"], rss_kib=mem["Rss"],
                warm_wall_ms=wall_ms, batch_cpu_ms=1000 * (after.ru_utime + after.ru_stime -
                    before.ru_utime - before.ru_stime),
                voluntary_switches=after.ru_nvcsw - before.ru_nvcsw,
                involuntary_switches=after.ru_nivcsw - before.ru_nivcsw)


def main():
    if SYSROOT:
        raise SystemExit("Measure on native host only")
    parser = options(argparse.ArgumentParser())
    args = parser.parse_args()
    source = selection(args)
    if source.git_snapshot:
        parser.error("use --tree to exclude Git processes from registration timing")
    source.modules()
    reference = [sys.executable, "-B", HERE/"tests/reference.py","--reference",source.name]
    if source.tree is not None:
        reference += ["--tree", source.tree]
    commands = {"rust": [BINARY], "python_d18": reference}
    data = {k: [] for k in commands}
    for i in range(REPS):
        for key in list(commands)[::1 if i % 2 == 0 else -1]:
            data[key].append(measure(commands[key]))
    summary = {k: {field: round(statistics.median(r[field] for r in runs), 3)
                   for field in runs[0]} for k, runs in data.items()}
    binary = BINARY.read_bytes()
    print(json.dumps(dict(**source.evidence(),program="registration-only", arch=platform.machine(),
                          python=platform.python_version(), repeats=REPS, warmup=WARM, count=COUNT,
                          sha256=hashlib.sha256(binary).hexdigest(), stripped_bytes=len(binary),
                          gzip9_bytes=len(gzip.compress(binary, compresslevel=9, mtime=0)),
                          xz6_bytes=len(lzma.compress(binary, preset=6)), medians=summary,
                          wakeups="NOT_RUN", boot_payload="NOT_RUN", raw=data), indent=2))


if __name__ == "__main__":
    main()
