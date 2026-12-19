"""Matched CPU windows and actual 150 ms pacing, private data only."""
import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import platform
import statistics
import subprocess
import sys
import tempfile
import time

from baseline import COMMIT, SHA, library, make_snapshot, reference

REPEATS = 5
NATIVE_STEPS = 100000
SOURCES = ((True, 32, 0), (False, 8, 0), (True, 32, 1))


def timed(f, args, rounds):
    start = time.process_time_ns()
    for _ in range(rounds):
        f(*args)
    return (time.process_time_ns() - start) / rounds


def ffi(native, lib, exe):
    direct = [json.loads(subprocess.check_output([exe], timeout=15)) for _ in range(REPEATS)]
    spans = (ctypes.c_uint32 * 256)()
    call = native._call
    first = b"1 1 010203\n"
    assert call(first, len(first), 0, 1, spans, 64) == 1
    assert spans[0] == 1 and spans[1] == 1
    cases = {"abi": (lib.a22x_mm_abi_v1, ()), "empty": (call, (first, 0, 0, 0, spans, 64)),
             "one": (call, (first, len(first), 0, 1, spans, 64))}
    py = [{k: timed(f, args, NATIVE_STEPS) for k, (f, args) in cases.items()} for _ in range(REPEATS)]

    def medians(rows):
        return {k: round(statistics.median(r[k] for r in rows), 3) for k in cases}

    a, b = medians(direct), medians(py)
    return dict(native_c_ns=a, python_ctypes_ns=b, extra_ns={k: round(b[k]-a[k], 3) for k in cases})


def footprint():
    # Keep ctypes unloaded until the sampler has observed the baseline.
    program = """
from pathlib import Path
import sys, time, binascii
def measure():
    with open('/proc/self/smaps_rollup') as f:
        return [int(line.split()[1]) for line in f if line.startswith(('Rss:', 'Pss:'))]
measure()
old = measure()
begin = time.process_time_ns()
import ctypes
end_ctypes = measure()
sys.path.insert(0,sys.argv[1])
from a22x_mm_core import EventSelector
selector = EventSelector(ctypes.CDLL(sys.argv[2]))
assert len(selector.select(b'1 1 010203\\n', 0, calls=True)) == 1
elapsed = time.process_time_ns() - begin
new = measure()
print(old[0], old[1], end_ctypes[0], end_ctypes[1], new[0], new[1], elapsed)
"""
    from baseline import HERE
    rows = []
    for _ in range(REPEATS):
        values = subprocess.check_output([sys.executable, "-IB", "-c", program,
                    HERE / "python", HERE / "target/release/liba22x_mm_core.so"], timeout=15)
        rss, pss, rss_c, pss_c, end_rss, end_pss, elapsed = map(int, values.split())
        rows.append(dict(pss_delta_kib=end_pss-pss, rss_delta_kib=end_rss-rss,
                         pss_after_ctypes_kib=end_pss-pss_c, rss_after_ctypes_kib=end_rss-rss_c,
                         one_time_cpu_ns=elapsed))
    return {k: statistics.median(r[k] for r in rows) for k in rows[0]}


def files(root, layout, step=0):
    root.mkdir()
    snapshots = []
    total = 0
    events = 0
    for i, (calls, depth, lane) in enumerate(SOURCES):
        count = 0 if layout == "empty" else depth
        size = (64 if calls else 600) if layout.startswith("max") else (8 if calls else 14)
        # Simulated occasional new traffic, with all earlier history retained.
        start = 1 + (step + 9 - i * 3) // 10 if layout == "paced" else 1
        data = make_snapshot(calls, start, count, size, lane)
        path = root / str(i)
        path.write_bytes(data)
        added = count if layout == "max-new" else int(
            layout == "one" or (layout == "paced" and step % 10 == 1 + 3*i))
        floor = start + count - 1 - added if count else 0
        total += len(data)
        events += added
        snapshots.append((path, floor, calls))
    return snapshots, total, events


def reader(decoder):
    def read(path, seen, *, calls):
        with open(path, "rb", buffering=0) as source:
            data = source.read()
        return decoder(data, seen, calls=calls)
    return read


def cycle(decode, snapshots):
    return [decode(path, cursor, calls=calls) for path, cursor, calls in snapshots]


def full(root, decoders):
    result = {}
    for layout in ("empty", "seen", "one", "max-seen", "max-new"):
        blobs, size, events = files(root / layout, layout)
        gold = cycle(decoders["python"], blobs)
        assert sum(len(v) for v in gold) == events and cycle(decoders["rust"], blobs) == gold
        data = {"python": [], "rust": []}
        rounds = 300 if layout == "max-new" else 1500
        for rep in range(REPEATS):
            for target in list(data)[::1 if rep % 2 == 0 else -1]:
                data[target].append(round(timed(cycle, (decoders[target], blobs), rounds), 3))
        result[layout] = dict(input_bytes=size, accepted=events, files=len(blobs), rounds=rounds,
                              median_cpu_ns={k: statistics.median(v) for k, v in data.items()}, raw_ns=data)
    return result


def cadence(root, decoders):
    period = 150_000_000
    ticks = [files(root / f"tick-{i}", "paced", i) for i in range(60)]
    for blobs, _, events in ticks:
        gold = cycle(decoders["python"], blobs)
        assert sum(len(v) for v in gold) == events and cycle(decoders["rust"], blobs) == gold
    data = {"python": [], "rust": []}
    sizes, results, moments = [], [], []
    start_ns = time.monotonic_ns()
    for i, (blobs, size, events) in enumerate(ticks):
        target = start_ns + (i + 1) * period
        remaining = target - time.monotonic_ns()
        assert remaining > 0
        time.sleep(remaining / 1e9)
        moments.append(time.monotonic_ns())
        sizes.append(size)
        results.append(events)
        for key in list(data)[::1 if i % 2 == 0 else -1]:
            start = time.process_time_ns()
            selected = cycle(decoders[key], blobs)
            data[key].append(time.process_time_ns() - start)
            assert sum(map(len, selected)) == events
            del selected
    intervals = [(b-a)/1e6 for a, b in zip(moments, moments[1:])]
    return dict(cycles=len(ticks), elapsed_ms=round((moments[-1]-start_ns)/1e6, 3),
                target_ms=period // 1000000, median_ms=round(statistics.median(intervals), 4),
                max_ms=round(max(intervals), 4), input_bytes=sum(sizes),
                events=sum(results), reads=3*len(ticks),
                process_cpu_ns={k: sum(v) for k, v in data.items()},
                median_cpu_ns={k: statistics.median(v) for k, v in data.items()}, raw_ns=data)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--ffi", type=Path, required=True)
    opt = parser.parse_args()
    native, lib, sha = library()
    decoders = {"python": reference(disk=True), "rust": reader(native.select)}
    with tempfile.TemporaryDirectory(prefix="a22x-event-timing-", dir="/tmp") as name:
        root = Path(name)
        assert root.parent == Path("/tmp") and root.is_dir()
        report = dict(ffi=ffi(native, lib, opt.ffi), process_load=footprint(),
                      file_cycle=full(root, decoders), paired=cadence(root, decoders))
    assert hashlib.sha256(Path(lib._name).read_bytes()).hexdigest() == sha
    print(json.dumps(dict(result="OFFLINE_PASS", source=COMMIT, daemon=SHA, library=sha,
                          input="synthetic regular files", platform=platform.machine(),
                          python=platform.python_version(), repeats=REPEATS, hardware="NOT_RUN",
                          modem_io="NOT_RUN", battery="NOT_RUN", **report), sort_keys=True))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test requires assertions")
    main()
