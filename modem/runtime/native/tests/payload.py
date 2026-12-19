"""Measure non-installable, reproducible newc/xz sizes for ARM64 candidates.

No kernel, modules, system services, subscriber data or unrelated files are
included. Build artifacts live only in a temporary directory.
"""
import argparse
import hashlib
import json
import lzma
import os
from pathlib import Path
import re
import subprocess
import tempfile

from runner import SYSROOT, executable


def closure(program):
    if not SYSROOT:
        raise SystemExit("Set A22X_REPLAY_QEMU_SYSROOT to the ARM64 sysroot")
    root = Path(SYSROOT).resolve(strict=True)
    libdir = root / "usr/lib/aarch64-linux-gnu"
    files = {program.name: program}
    pending = [program]
    while pending:
        path = pending.pop()
        output = subprocess.run(["readelf", "-dhWl", path], env=dict(os.environ, LC_ALL="C"),
                                capture_output=True, check=True, text=True).stdout
        if not re.search(r"Machine:\s+AArch64",output):
            raise ValueError(f"{path.name} is not AArch64")
        deps = re.findall(r"Shared library: \[([^]]+)\]",output)
        if path == program:
            interpreter, = re.findall(r"Requesting program interpreter: ([^]]+)\]",output)
            deps.append(Path(interpreter).name)
        for soname in deps:
            if not re.fullmatch(r"[a-zA-Z0-9._+-]+",soname):
                raise ValueError("unexpected dependency")
            if soname in files:
                continue
            resolved = (libdir/soname).resolve(strict=True)
            if not resolved.is_relative_to(root):
                raise ValueError("dependency outside sysroot")
            files[soname] = resolved
            pending.append(resolved)
    return files


def measure(files):
    with tempfile.TemporaryDirectory() as work:
        stage = Path(work)
        for name, source in files.items():
            dest = stage / "run/a22x" / ("bin" if name.startswith("a22x-") else "lib") / name
            dest.parent.mkdir(parents=True,exist_ok=True)
            dest.write_bytes(source.read_bytes())
            dest.chmod(0o755)
        names = []
        for child in sorted(stage.rglob("*")):
            if child.is_dir():
                child.chmod(0o755)
            os.utime(child, (0,0))
            names.append(child.relative_to(stage).as_posix())
        cpio = subprocess.run(["cpio","--reproducible","-o","-H","newc","--quiet","-R","0:0"],
                              input=("\n".join(names)+"\n").encode(),cwd=stage,
                              stdout=subprocess.PIPE,check=True).stdout
        payload = lzma.compress(cpio, preset=9, check=lzma.CHECK_CRC32)
        if lzma.decompress(payload) != cpio:
            raise RuntimeError("archive verification failed")
        return {"files":sorted(files),"file_bytes":sum(p.stat().st_size for p in files.values()),
                "newc_bytes":len(cpio),"xz9_crc32_bytes":len(payload),
                "xz9_crc32_sha256":hashlib.sha256(payload).hexdigest()}


def main():
    parser = argparse.ArgumentParser()
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--sim",action="store_true",help="measure the native SIM collector")
    group.add_argument("--observe",action="store_true",help="measure the standalone passive reader")
    group.add_argument("--ofono-view",action="store_true",help="measure the read-only oFono adapter")
    group.add_argument("--ofono-owner",action="store_true",help="measure the generation-bound oFono owner")
    group.add_argument("--mm-check",action="store_true",help="measure the read-only MM contract checker")
    options = parser.parse_args()
    if options.sim or options.observe or options.ofono_view or options.ofono_owner or options.mm_check:
        program = executable("a22x-sim" if options.sim else
                             "a22x-mm-check" if options.mm_check else
                             "a22x-observe" if options.observe else
                             "a22x-ofono-owner" if options.ofono_owner else "a22x-ofono-view")
        print(json.dumps(dict(program=measure({program.name:program}),
                              linked=measure(closure(program)),boot="NOT_RUN"),indent=2))
        return
    bus = executable("a22x-replay-bus")
    replay = executable("a22x-replay")
    shared = closure(bus)
    pair = {**shared,**closure(replay)}
    print(json.dumps({"profile":"ARM64 private replay, no kernel or IMS",
                      "sha256":{k:hashlib.sha256(p.read_bytes()).hexdigest() for k,p in pair.items()},
                      "bus_only":measure({bus.name:bus}),
                      "bus_with_linked_libraries":measure(shared),
                      "both_with_linked_libraries":measure(pair),
                      "boot":"NOT_RUN"},indent=2,sort_keys=True))


if __name__ == "__main__":
    main()
