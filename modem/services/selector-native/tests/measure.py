#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Synthetic startup and snapshot checks. Linux native processes only."""
from pathlib import Path
import argparse
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time

if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
    raise SystemExit("use python3 -IB")
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import parity as fixture

p = fixture.p
rt = fixture.rt

# Only public byte counts are used. No application, data or device output is
# copied. The executable-shaped bytes are synthetic and never executed.
SIZES = (398152, 436978, 39081, 660312, 398152, 51810, 332616, 791488,
         24319, 6126, 2071, 2574, 574, 152054, 8281, 4131, 1066, 76697, 15412,
         10238, 16284, 1569, 581, 152936, 8666, 4131, 1542, 77679, 15412, 10238,
         16284, 1569, 77832, 398168)
ADAPTER_SIZE = 857032
FIELDS = ("elapsed_us", "cpu_us", "peak_kib", "rss_kib", "anon_kib")


def provider(folder, version):
    for name, size in zip(sorted(p.FILES_V2), SIZES, strict=True):
        tag = "synthetic " + version + " " + name
        raw = fixture.synthetic_elf(tag) if name in p.ELF_V2 else tag.encode()
        fixture.put(folder / name, raw.ljust(size, b"."), p.mode(name))
    image = p.assemble(folder, version, owner=os.geteuid(), schema=p.SCHEMA_V2)
    assert sum(map(len, image.files.values())) == 4195023
    assert len(image.manifest) == 4779
    fixture.put(folder / p.MANIFEST, image.manifest)
    elf = fixture.synthetic_elf(version + " adapter").ljust(ADAPTER_SIZE, b".")
    component = p.decode(fixture.adapter.component(elf, version="0.1.1"))
    component.update(source_commit="a"*40, cargo_lock_sha256="b"*64)
    descriptor = p.canonical(component)
    assert len(descriptor) == 638
    fixture.put(folder / p.NATIVE_BINARY, elf, 0o755)
    fixture.put(folder / p.NATIVE_MANIFEST, descriptor)
    return p.digest(image.manifest), p.digest(descriptor)


def stage(root, mode):
    fixture.fixture(root, capable=True, boot_schema=p.SCHEMA_V2, package_schema=p.SCHEMA_V2,
                    dispatch=True)
    boot = provider(root / rt.BOOT, "0.2.1+test.4")
    package = provider(root / rt.PACKAGE, "0.2.1+test.5")
    if mode == "boot":
        preference = fixture.update.request("boot", True)
    elif mode == "package":
        preference = fixture.standard(boot, package)
    elif mode == "native":
        preference = fixture.native(boot, package)
    else:
        assert mode == "fallback"
        preference = fixture.fallback(boot, package)
        fixture.put(root / rt.PACKAGE / p.SIM, fixture.synthetic_elf("altered"), 0o755)
    fixture.put(root / rt.PREFERENCE, preference, 0o600)
    return boot[0]


def once(cmd):
    # All results are small and bounded. Wait for the process to finish, then
    # read its canonical decision and the three numeric process-local counters.
    with tempfile.TemporaryFile() as output, tempfile.TemporaryFile() as metrics:
        start = time.monotonic_ns()
        child = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=output, stderr=metrics,
                                 env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"})
        pid, result, stats = os.wait4(child.pid, 0)
        elapsed = time.monotonic_ns() - start
        child.returncode = os.waitstatus_to_exitcode(result)
        output.seek(0)
        metrics.seek(0)
        assert pid == child.pid and child.returncode == 0, (cmd[0], child.returncode)
        raw = output.read(2049)
        assert 0 < len(raw) <= 2048 and p.canonical(p.decode(raw)) == raw
        high, rss, anon = map(int, metrics.read(128).split())
        cpu = round((stats.ru_utime + stats.ru_stime) * 1_000_000)
        assert high >= rss >= anon > 0 and cpu > 0
        return raw, dict(zip(FIELDS, (elapsed // 1000, cpu, high, rss, anon), strict=True))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--rounds", type=int, default=3, choices=range(1, 10))
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    architecture = os.uname().machine
    expected = {"aarch64": 183, "x86_64": 62}[architecture]
    assert int.from_bytes(binary.read_bytes()[18:20], "little") == expected
    programs = {"rust": [str(binary)], "python": [sys.executable, "-IB", str(HERE / "python_fixture.py")]}
    print(json.dumps(dict(system=architecture, rounds=args.rounds, core_bytes=sum(SIZES),
          adapter_bytes=ADAPTER_SIZE, executable_bytes=binary.stat().st_size,
          executable_sha256=p.digest(binary.read_bytes()), physical="NOT_RUN")), flush=True)
    for mode in ("boot", "package", "native", "fallback"):
        runs = {}
        decision = None
        for iteration in range(args.rounds):
            for name in (("rust", "python") if iteration % 2 == 0 else ("python", "rust")):
                with tempfile.TemporaryDirectory() as work:
                    root = Path(work) / "fixture"
                    pin = stage(root, mode)
                    for action in ("select", "verify"):
                        cmd = [*programs[name], "measure-" + action, str(root), pin]
                        data, stats = once(cmd)
                        if decision is None:
                            decision = data
                        assert data == decision
                        runs.setdefault((name, action), []).append(stats)
                    assert rt.verify_snapshot(root / rt.SELECTED, os.geteuid(),
                                              fixture.MEDIA, boot_pin=pin) == p.decode(decision)
        for (engine, action), samples in sorted(runs.items()):
            summary = {k: statistics.median(row[k] for row in samples) for k in FIELDS}
            print(json.dumps(dict(mode=mode, engine=engine, action=action, median=summary,
                                  samples=samples), sort_keys=True), flush=True)
    print("SYNTHETIC_MEASURE_OFFLINE_PASS", flush=True)


if __name__ == "__main__":
    main()
