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
MASKED = "0.2.1+rust.3"
UPDATED_MM = "0.2.1+rust.4"
BASE_MM = "4f9692b7b82f8d37c052e4bb384d42da0459b2aa169d6184693903bbf7731b0a"
NEXT_MM = "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"
# One profile per immutable release. The v1 manifest does not cover the
# optional native adapter or documentation, so authenticate both separately.
PROFILES = {VERSION: ("0.1.0", BASE_MM), MASKED: ("0.1.1", BASE_MM),
            UPDATED_MM: ("0.1.1", NEXT_MM)}
DOCUMENTS = {
    "README": "2b71cb1efe75a12a1fe80cd8ba192531fbb4b6b9239553e118a6658d1ffd306a",
    "API.uk.md": "e6c3bcd8d7f0a41501782d85ede00356dc36e5cce1d3d617ee9e6b1d269263aa",
    "ModemAuthority1.uk.md": "47f105d78f3c91422f030a234184cbf5d6e23e5506c234075263f41e7744202c",
    "examples/mm_lines.py": "9570398866b8e885f6d790515fe01011bba212d2c136370b2d052a9ebc9ac387",
}


def write(root, path, raw, mode):
    dest = root / path
    dest.parent.mkdir(parents=True, exist_ok=True)
    with dest.open("xb") as file:
        file.write(raw)
        os.fchmod(file.fileno(), mode)


def stage(base, sim, sim_sha256, component, dest, *, owner, version=VERSION, manager=None):
    """Keep all unmodified v1 entries. Bind oFono independently for either source."""
    p.need(type(version) is str and version in PROFILES, "unknown-userspace-profile")
    adapter_version, daemon_pin = PROFILES[version]
    replace_manager = daemon_pin != BASE_MM
    p.need((manager is not None) == replace_manager, "unexpected-manager-input")
    p.need(p.sha(sim_sha256), "unqualified-sim-digest")
    deb.check(base, BASE, "debian13", owner=owner)
    old = p.verify(base / deb.PREFIX, BASE, owner=owner)
    p.need(old.version == "0.2.1", "wrong-version")
    docs = {name: p.read(base, str(deb.DOCS / name), owner=owner, limit=1 << 20)
            for name in deb.AUTHORITY_DOCUMENTS}
    p.need({name: p.digest(raw) for name, raw in docs.items()} == DOCUMENTS,
           "wrong-document-input")
    daemon = (p.read(manager.parent, manager.name, owner=owner) if replace_manager
              else old.files[p.DAEMON])
    p.need(p.digest(daemon) == daemon_pin, "wrong-manager-input")
    binary = p.read(sim.parent, sim.name, owner=owner)
    p.need(p.digest(binary) == sim_sha256, "wrong-sim-digest")
    collector.check_binary(binary)
    data = adapter.inputs(component, owner, version=adapter_version)
    root = adapter.ROOT.parent / adapter_version
    extra = {p.NATIVE_BINARY: data[root / adapter.BINARY],
             p.NATIVE_MANIFEST: data[root / adapter.MANIFEST.name]}
    ofono_pin = p.digest(extra[p.NATIVE_MANIFEST])
    docs["copyright"] = data[adapter.DOC / "copyright"]
    # A private, new directory is required. Never overwrite another candidate.
    dest.mkdir(mode=0o755)
    runtime = dest / deb.PREFIX
    for name, content in {**old.files, p.SIM: binary, p.DAEMON: daemon, **extra}.items():
        write(runtime, name, content, p.mode(name))
    for name, content in docs.items():
        write(dest / deb.DOCS, name, content, 0o644)
    for directory in dest.rglob("*"):
        if directory.is_dir():
            directory.chmod(0o755)
    image = p.assemble(runtime, version, owner=owner, lint=True)
    expected = {p.SIM, p.DAEMON} if replace_manager else {p.SIM}
    p.need({name for name in p.FILES if old.files[name] != image.files[name]} == expected,
           "wrong-v1-delta")
    write(runtime, p.MANIFEST, image.manifest, 0o644)
    pin = p.digest(image.manifest)
    package = deb.check(dest, pin, "debian13", owner=owner, create=True,
                        ofono_native_sha256=ofono_pin)
    return {"package": package, "version": version, "base_manifest_sha256": BASE,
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
    parser.add_argument("--version", choices=tuple(PROFILES), default=VERSION,
                        help="select one reviewed userspace profile, default %(default)s")
    parser.add_argument("--manager", type=Path, help="exact replacement daemon for rust.4 only")
    args = parser.parse_args()
    try:
        result = stage(args.base, args.sim, args.sim_sha256, args.component, args.dest,
                       owner=os.geteuid(), version=args.version, manager=args.manager)
    except (OSError, p.Refused) as exc:
        reason = str(exc) if isinstance(exc, p.Refused) else "integrated-package-io"
        print("REFUSED", reason, file=sys.stderr)
        raise SystemExit(1)
    sys.stdout.buffer.write(p.canonical(result))
