#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Repackage an authenticated public 0.2.1 extraction with two reviewed ARM64 programs.

Offline staging only. No package manager, installation, service or hardware.
"""
import argparse
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import debian_package as deb
import ofono_native_deb as adapter
import payload as p
import sim_native_deb as collector

BASE = "e548e7e0e251d84cad515b03dd2706f5e9d2784886d6002bb7e1c14900d7337a"
VERSION = "0.2.1+rust.2"


def write(root, path, raw, mode):
    dest = root / path
    dest.parent.mkdir(parents=True, exist_ok=True)
    with dest.open("xb") as file:
        file.write(raw)
        os.fchmod(file.fileno(), mode)


def stage(base, sim, sim_sha256, component, dest, *, owner):
    """Keep 34 unchanged v1 entries. Bind oFono independently for either source."""
    p.need(p.sha(sim_sha256), "unqualified-sim-digest")
    deb.check(base, BASE, "debian13", owner=owner)
    old = p.verify(base / deb.PREFIX, BASE, owner=owner)
    p.need(old.version == "0.2.1", "wrong-version")
    docs = {name: p.read(base, str(deb.DOCS / name), owner=owner, limit=1 << 20)
            for name in deb.AUTHORITY_DOCUMENTS}
    binary = p.read(sim.parent, sim.name, owner=owner)
    p.need(p.digest(binary) == sim_sha256, "wrong-sim-digest")
    collector.check_binary(binary)
    data = adapter.inputs(component, owner)
    extra = {p.NATIVE_BINARY: data[adapter.ROOT / adapter.BINARY],
             p.NATIVE_MANIFEST: data[adapter.MANIFEST]}
    ofono_pin = p.digest(extra[p.NATIVE_MANIFEST])
    docs["copyright"] = data[adapter.DOC / "copyright"]
    # A private, new directory is required. Never overwrite another candidate.
    dest.mkdir(mode=0o755)
    runtime = dest / deb.PREFIX
    for name, content in {**old.files, p.SIM: binary, **extra}.items():
        write(runtime, name, content, p.mode(name))
    for name, content in docs.items():
        write(dest / deb.DOCS, name, content, 0o644)
    for directory in dest.rglob("*"):
        if directory.is_dir():
            directory.chmod(0o755)
    image = p.assemble(runtime, VERSION, owner=owner, lint=True)
    p.need({name for name in p.FILES if old.files[name] != image.files[name]} == {p.SIM},
           "wrong-v1-delta")
    write(runtime, p.MANIFEST, image.manifest, 0o644)
    pin = p.digest(image.manifest)
    package = deb.check(dest, pin, "debian13", owner=owner, create=True,
                        ofono_native_sha256=ofono_pin)
    return {"package": package, "version": VERSION, "base_manifest_sha256": BASE,
            "manifest_sha256": pin, "sim_sha256": sim_sha256,
            "ofono_native_sha256": ofono_pin,
            "ofono_binary_sha256": p.digest(extra[p.NATIVE_BINARY]),
            "v1_files": len(p.FILES), "opt_in_files": len(extra), "automatic_activation": False}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path, help="reviewed 0.2.1 dpkg-deb --raw-extract tree")
    parser.add_argument("sim", type=Path)
    parser.add_argument("sim_sha256")
    parser.add_argument("component", type=Path, help="reviewed inputs for ofono_native_deb.py")
    parser.add_argument("dest", type=Path)
    args = parser.parse_args()
    try:
        result = stage(args.base, args.sim, args.sim_sha256, args.component, args.dest,
                       owner=os.geteuid())
    except (OSError, p.Refused) as exc:
        reason = str(exc) if isinstance(exc, p.Refused) else "integrated-package-io"
        print("REFUSED", reason, file=sys.stderr)
        raise SystemExit(1)
    sys.stdout.buffer.write(p.canonical(result))
