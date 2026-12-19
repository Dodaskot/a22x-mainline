"""Run production command lines in a scratch directory with a private /sys.

Both children have the ordinary caller's host identity. Only synthetic SIM
labels, a fresh procfs with a synthetic boot ID and disposable output
directories appear under the product paths in a user namespace.
"""
import json
import os
from pathlib import Path
import subprocess
import sys

from runner import SYSROOT, executable
from sim_fixture import PROGRAM, source, tree


def sandbox(test):
    assert os.getuid() != 0 and test.root.is_relative_to(Path("/tmp"))
    assert test.root.resolve(strict=True) == test.root and test.root.name.startswith("a22x-sim-lab-")
    for item in (test.driver, test.boot, test.rust[0].parent, test.rust[1].parent):
        assert item.resolve(strict=True) == item and item.is_relative_to(test.root)
    reference = test.root / "source.py"
    reference.write_bytes(source())
    args = ["bwrap", "--unshare-all", "--unshare-user", "--uid", "0", "--gid", "0",
            "--disable-userns", "--die-with-parent", "--new-session", "--clearenv",
            "--setenv", "PATH", "/usr/bin", "--setenv", "LC_ALL", "C.UTF-8",
            "--ro-bind", "/usr/lib", "/usr/lib", "--symlink", "usr/lib", "/lib64",
            "--symlink", "usr/lib", "/lib", "--ro-bind", sys.executable, "/usr/bin/python3",
            "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
            "--ro-bind", str(test.boot), "/proc/sys/kernel/random/boot_id",
            "--ro-bind", str(test.driver), "/sys/kernel/debug/a22x_ccci_runtime_probe",
            "--bind", str(test.rust[0].parent), "/run/a22x-sim",
            "--bind", str(test.rust[1].parent), "/var/lib/a22x-sim",
            "--ro-bind", str(PROGRAM), "/lab/a22x-sim",
            "--ro-bind", str(reference), "/lab/legacy.py"]
    if SYSROOT:
        root = Path(SYSROOT).resolve(strict=True)
        args.extend(["--ro-bind", "/usr/bin/qemu-aarch64", "/usr/bin/qemu-aarch64",
                     "--ro-bind", str(root / "usr/lib/aarch64-linux-gnu"), "/arm/lib"])
    return args + ["--"]


def binary():
    return (["/usr/bin/qemu-aarch64", "-L", "/arm"] if SYSROOT else []) + ["/lab/a22x-sim"]


def worker(mode, samples):
    harness = Path(__file__).with_name("sim_worker.py").resolve(strict=True)
    with tree() as test:
        args = sandbox(test)[:-1] + ["--ro-bind", str(harness), "/lab/measure.py",
                                    "--", "/usr/bin/python3", "-IB", "/lab/measure.py",
                                    mode, str(samples), *binary()]
        job = subprocess.run(args, capture_output=True, timeout=30, text=True)
        assert job.returncode == 0 and not job.stderr, job.stderr
        return json.loads(job.stdout)


def main():
    import hashlib
    import statistics
    from sim_fixture import SHA

    if not __debug__ or os.getuid() == 0:
        raise SystemExit("ordinary account and assertions required")
    report = dict(result="OFFLINE_PASS", program=hashlib.sha256(PROGRAM.read_bytes()).hexdigest(),
                  reference=SHA, qemu=bool(SYSROOT), handover=worker("handover", 0), hardware="NOT_RUN")
    if not SYSROOT:
        samples = 50
        results = {"python": [], "rust": []}
        for iteration in range(3):
            for key in list(results)[::1 if iteration % 2 == 0 else -1]:
                results[key].append(worker(key, samples))
        median = {key: {k: round(statistics.median(r[k] for r in rows), 3) for k in rows[0]}
                  for key, rows in results.items()}
        for field in ("syscr", "rchar", "syscw", "wchar"):
            assert median["python"][field] == median["rust"][field], (field, median)
        report.update(medians=median, rows=results, polls=samples, timing="real 100 ms",
                      fixture="five synthetic n084 labels")
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main()
