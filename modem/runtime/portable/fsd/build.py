#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Build a test-only A22x file worker from verified source, never install."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
REVISION = "6b066c3a623eaa9692ac433a542d6d38ac182cf2"
SOURCE = {
    "COPYING": "77dc7854b1bdc02d96ab5e531e1023482c94dc4a24d28637e2d3d26554b33346",
    "worker.c": "beaef40fa7bd80c9e4d219e47267e9715e4a7e7f305249427657391a455703d7",
    "layers.c": "ce711d33f9bbd30cda7ac390a36846972b87336545bf48e0e3a7be314e73d72a",
    "upstream/crc.c": "cabc61c263c269d016bd01e0c4557b76a5af24b433e518558afa82261bef146a",
    "upstream/fsd.h": "b39ad2773fef1852a65d77a3b131fe749c088c760ee7c712995ce739aa5b58a2",
    "upstream/ops.c": "32171e29907c597d4db57b846ccd8276889ed237de62d96bd5656e18363d3d2d",
    "upstream/proto.c": "ef81ca425dd155fe3ec196ab37ce54cf208b0ad84b53ad15a251f743b91574f7",
    "upstream/sandbox.c": "a0c3764ac1fd2d8574d3f3b3471da81d5866ed4a9b4002b742001598bb22b075",
}
UNITS = {
    "worker.c": ["-Dmain=a22x_worker_main", "-Dfsd_dispatch_base=a22x_dispatch"],
    "layers.c": ["-Da22x_sources=a22x_source_map"],
    "upstream/ops.c": ["-Dfsd_dispatch=fsd_dispatch_base"],
    "upstream/proto.c": [], "upstream/crc.c": [], "n084.c": [],
}


def digest(b):
    return hashlib.sha256(b).hexdigest()


def build(src, target, out):
    out.mkdir(parents=True, exist_ok=False)
    compiler = {"native":"cc", "arm64":"aarch64-linux-gnu-gcc", "sanitize":"clang"}[target]
    common = ["-O2", "-std=c11", "-D_GNU_SOURCE", "-Wall", "-Wextra", "-Wshadow",
              "-Wformat=2", "-Werror", "-fstack-protector-strong", "-D_FORTIFY_SOURCE=2",
              "-ffunction-sections", "-fdata-sections"]
    if target == "sanitize":
        common += ["-fsanitize=address,undefined", "-fno-omit-frame-pointer"]
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        for name, pin in SOURCE.items():
            raw = (src / name).read_bytes()
            if digest(raw) != pin:
                raise ValueError("unverified file worker source")
            dst = root / name
            dst.parent.mkdir(parents=True, exist_ok=True)
            dst.write_bytes(raw)
        local = (HERE / "n084.c").read_bytes()
        (root / "n084.c").write_bytes(local)
        objects = []
        for name, flags in UNITS.items():
            obj = Path(name).stem + ".o"
            subprocess.run([compiler, *common, *flags, "-c", name, "-o", obj], cwd=root, check=True)
            objects.append(obj)
        link = ["-static", "-s"] if target != "sanitize" else []
        subprocess.run([compiler, *common, *objects, *link, "-Wl,--gc-sections", "-o", "worker"],
                       cwd=root, check=True)
        elf = (root / "worker").read_bytes()
        if elf[:7] != b"\x7fELF\x02\x01\x01" or (target == "arm64" and
                struct.unpack_from("<H", elf, 18)[0] != 183):
            raise ValueError("wrong file worker architecture")
        (out / "COPYING").write_bytes((root / "COPYING").read_bytes())
    program = out / "a22x-fsd"
    program.write_bytes(elf)
    program.chmod(0o755)
    receipt = {"target":target, "source":REVISION, "available_drives":"XYZ",
               "bytes":len(elf), "sha256":digest(elf), "adapter_sha256":digest(local),
               "physical":"NOT_RUN", "release":False}
    raw = json.dumps(receipt, sort_keys=True) + "\n"
    (out / "manifest.json").write_text(raw)
    print(raw, end="")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("target", choices=("native", "arm64", "sanitize"))
    args = parser.parse_args()
    build(args.source, args.target, args.out)
