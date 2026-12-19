#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Stage a pinned Debian 13 ARM64 v2 release. No services or package installation."""
import argparse
import os
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import debian_package as deb
import integrated_deb as previous
import ofono_native_deb as adapter
import payload as p

VERSION = "0.2.1+rust.5"
BASE = "7b438e48c7d84b6949ccb8b7a0bf26f21a6423a9b50dfdbb76f2f20f1be2da1b"
BASE_NATIVE = "0d6aa7f47f51050026cb916578818b253099c1afac76c0bcd35a0256e5f2019f"
NATIVE = "7b62193ecb847bbc8c1ee5eede40205c1362e4ba91341dfe3a861145b6df5d20"
BASE_DOCUMENTS = {**previous.DOCUMENTS,
                  "copyright": "ba16b8914f8f224370ba329dbc9943ca76f04754b5192176d1420bbcacfe8bb6"}
MANAGER = "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9"
MANAGER_SOURCE = "531e662164fd7114e0396fe2d0826f52965fed99"

# Both earlier files are taken from the verified v1 package. All six remaining
# executables are frozen independently, including the reproducible oFono build.
RETAINED = {
    p.SIM: "f42c38edad608c39d0194b9ead057320102a426dcd49629a830a3ee3ac8c6ff1",
    p.BRIDGE: "ddf9f3e4f692ada2616157c7929f1bb1e12e53892c29560b4fcab6f30f869a1e",
}
NEW = {
    p.CALLAUDIO: "88428ceb4f731310ade41e8f17b50014f2174b82c2c7387f35902f09963dfb3b",
    p.VOICE: "cc4e67738ec69cee6fdadc6547e018004eee7fdd236897a2ce8e050fee476106",
    p.HFP_SELECT: "bb27fb5cf838b73e383403738dc5d48073a5b79be4b82c86e3b605ee26748b5c",
    p.NOTIFY: "e914dbf84d1d0cfdf75ccff742c90fa8a4d0e8d7116eda099a70b1449de71672",
    p.KICK: "3d42cece6ebb3fe62e95acf3a5be4c67b943d7f1db2c3c865876b555dc952a30",
    p.NATIVE_BINARY: "3263e1a1ca31b3296daabf517c66947a689fb83c5c89d28ff28fec0d2d24cf0d",
}
SOURCES = {
    p.CALLAUDIO: "50ebae7f81bd99b6522f8b1137fa17e4ad6f6d88",
    p.VOICE: "2819e6ca974b7f7c36d6a7fb4f0a04827ad8a0e5",
    p.HFP_SELECT: "e749aced05000f17f861ec7eb30cf458946ca227",
    p.NOTIFY: "2bcd9d4df580ab1b0eecf2d4200b7103c2e1d427",
    p.KICK: "27cf0924ebd900725741d65ed3f6cb799207e5d1",
    p.NATIVE_BINARY: "ea4ed116ee0206e2d65f0d325e7cf4f0b575821a",
}
RECORDS = {
    "native.Cargo.lock": "2bf7d316c4aeddfeccd543014da888e3740678dbce02f33f96bc7dea65cf5dbe",
    "voice.Cargo.lock": "8e8e147b5622a50c477962bcf27861305659227df87a639bf766b14214e7d2c1",
    "hfp-select.Cargo.lock": "1adffa6cc6c9e98f1a065b39f28deace955a183275bc41d34e7d862359db4cdc",
    "notify.Cargo.lock": "404f77faef2cdeab0b474bb6725b55db4519e991f873a593fd9585d7c39f9506",
    "sim-watchdog.Cargo.lock": "7a63cbf5162cee278065626c344e90b40b7d52cc8bda44631a64aa55c1096ed9",
    "COPYING": "aaf135472f81c5b4a0dca9367e5bb5e9750032b5bebe5442b36e4c0a47430df3",
    "THIRD_PARTY": "0861196529d9f17f40f7395e2343851f774942a03e82ef2d60263a7c0fa9f5cc",
}
PRIVATE = re.compile(rb"/(?:home|root|Users|tmp|var/tmp|mnt|media|workspace|workspaces)/"
                     rb"|(?:mcp-work|a22x-work|target/aarch64-unknown-linux-gnu)")


def verify_binary(raw, digest):
    p.check_arm64(raw, "wrong-userspace-elf")
    p.need(not PRIVATE.search(raw), "private-build-path")
    p.need(p.digest(raw) == digest, "wrong-elf-digest")


def read_pinned(root, pins, owner):
    data = {}
    for name, digest in pins.items():
        raw = p.read(root, name, owner=owner, limit=1 << 20)
        p.need(p.digest(raw) == digest, "wrong-source-record")
        data[name] = raw
    return data


def prepare(base, inputs, owner):
    deb.check(base, BASE, "debian13", owner=owner, ofono_native_sha256=BASE_NATIVE)
    prior = p.verify(base / deb.PREFIX, BASE, owner=owner)
    p.need(prior.schema == p.SCHEMA and prior.version == previous.UPDATED_MM, "wrong-release-base")
    docs = read_pinned(base / deb.DOCS, BASE_DOCUMENTS, owner)
    records = read_pinned(inputs, RECORDS, owner)
    p.need(p.sha(MANAGER) and isinstance(MANAGER_SOURCE, str)
           and re.fullmatch(r"[a-f0-9]{40}", MANAGER_SOURCE), "unqualified-manager")
    daemon = p.read(inputs, "a22x-modemd.py", owner=owner)
    p.need(p.digest(daemon) == MANAGER, "wrong-manager-input")
    # No recursive directory copy. Unlisted inputs can never enter the package.
    selected = {name: raw for name, raw in prior.files.items() if name in p.FILES_V2}
    selected[p.DAEMON] = daemon
    for name, pin in RETAINED.items():
        verify_binary(selected[name], pin)
    for name, pin in NEW.items():
        raw = p.read(inputs, Path(name).name, owner=owner)
        verify_binary(raw, pin)
        selected[name] = raw
    selected[p.NATIVE_MANIFEST] = adapter.component(selected[p.NATIVE_BINARY], version="0.1.1")
    p.need(p.digest(selected[p.NATIVE_MANIFEST]) == NATIVE, "wrong-adapter-manifest")
    p.need(set(selected) == set(p.FILES_V2) | set(p.NATIVE_FILES), "wrong-v2-inventory")
    p.need(set(NEW) | set(RETAINED) == set(p.ELF_V2) | {p.NATIVE_BINARY}, "wrong-v2-programs")
    p.need({name for name in prior.files.keys() & selected.keys() if prior.files[name] != selected[name]}
           == {p.VOICE, p.CALLAUDIO, p.DAEMON}, "wrong-v2-delta")
    docs["copyright"] += (
        b"\n\nA22x voice and SIM2 watchdog (GPL-2.0-or-later)\n\n" + records["COPYING"] +
        b"\n\nA22x voice, HFP selection, notifications, call audio, SIM collection, "
        b"SIM2 watchdog and oFono adapter. Project and dependency notices follow.\n\n" +
        records["THIRD_PARTY"])
    return selected, docs


def stage(base, inputs, dest, *, owner):
    selected, docs = prepare(base, inputs, owner)
    dest.mkdir(mode=0o755)
    runtime = dest / deb.PREFIX
    for name, raw in selected.items():
        previous.write(runtime, name, raw, p.mode(name))
    for name, raw in docs.items():
        previous.write(dest / deb.DOCS, name, raw, 0o644)
    for path in dest.rglob("*"):
        if path.is_dir():
            path.chmod(0o755)
    image = p.assemble(runtime, VERSION, owner=owner, lint=True, schema=p.SCHEMA_V2)
    previous.write(runtime, p.MANIFEST, image.manifest, 0o644)
    pin = p.digest(image.manifest)
    package = deb.check(dest, pin, "debian13", owner=owner, create=True, ofono_native_sha256=NATIVE)
    return dict(package=package, version=VERSION, schema=image.schema, base_manifest_sha256=BASE,
                manifest_sha256=pin, ofono_native_sha256=NATIVE, manager_sha256=MANAGER,
                manager_source=MANAGER_SOURCE, elf_sha256={**RETAINED, **NEW},
                source_commits=SOURCES, v2_files=len(image.files), opt_in_files=len(p.NATIVE_FILES),
                automatic_activation=False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path, help="reviewed rust.4 dpkg-deb --raw-extract tree")
    parser.add_argument("inputs", type=Path, help="pinned ARM64 binaries, manager, lock files and licenses")
    parser.add_argument("dest", type=Path, help="new staging directory")
    args = parser.parse_args()
    try:
        result = stage(args.base, args.inputs, args.dest, owner=os.geteuid())
    except (OSError, p.Refused) as exc:
        print("REFUSED", str(exc) if isinstance(exc, p.Refused) else "debian-staging-io", file=sys.stderr)
        raise SystemExit(1)
    sys.stdout.buffer.write(p.canonical(result))
