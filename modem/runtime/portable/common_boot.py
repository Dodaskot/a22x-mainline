#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Compose the hardware-independent userspace layer for the A22x 16609 board.

A carrier is a build intermediate. Without an admitted platform it publishes
no service or selected runtime. The private laboratory BOOT is never an input.
"""
import argparse
import gzip
import json
import lzma
import os
from pathlib import Path, PurePosixPath
import stat
import struct
import subprocess
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import payload as p
from bootformat import Boot, Entry, LIMIT, align, pack_newc, unpack_newc

BOARD_IMAGE = "f43d1382029f3ddac0271ca0d79da24a562af34c35eee19829e4f994d0162a09"
BOARD_KERNEL = "0aa7eddf2cb682ee82f02a7b8765bf20641a275d17f6cb479e52cad17432e822"
BOARD_DTB = "9963332daa268218ed6f006b19b1cc48cbd767bd9865dc9448a98198c60376c3"
HFP = "ddf9f3e4f692ada2616157c7929f1bb1e12e53892c29560b4fcab6f30f869a1e"
SIM = "bin/a22x-sim"
SIM_011 = "f42c38edad608c39d0194b9ead057320102a426dcd49629a830a3ee3ac8c6ff1"
# These are public *userspace* digests. A caller cannot admit an arbitrary
# version string, script revision or ARM64 program by self-signing its input.
PROFILES = {
    "0.2.1+rust.4": ("7b438e48c7d84b6949ccb8b7a0bf26f21a6423a9b50dfdbb76f2f20f1be2da1b", SIM_011),
    "0.2.1+rust.5": ("6cc7333dc7ac41376621e467b47ade9d941286dcbf85017fdeac90f927a2788f", SIM_011),
    "0.2.1+rust.6": ("4b09dc5ed76b0314b863d9e2b493c25de9678f8902249a30facf1b0f29c7bfc0", SIM_011),
    "0.2.1+rust.7": ("cb6e5f27d4ac9e25e76b43fd1ae3869a91ec406a929173334f6b6def1dfbb358", SIM_011),
}
ROOT = "run/a22x"
ARCHIVE = "a22x-common.cpio.xz"
ANCHOR = b"\t\t\tfor m in dev proc sys; do mount --move /$m /newroot/$m; done\n"
ORIGINALS = frozenset((
    "init", "bin/busybox", "bin/reboot-download", "bin/a22x-charger", "bin/memtool",
    "lib/firmware/Himax_firmware_fw_jdi.bin", "lib/firmware/Himax_firmware_fw_txd.bin",
    "lib/firmware/novatek_ts_fw.bin",
))


def board(raw):
    # Authenticate the whole partition capture before interpreting its offsets.
    # Preserve the board's header, kernel and DTB but never its trailing padding
    # or AVB descriptor, which would describe a different ramdisk.
    p.need(len(raw) == LIMIT and p.digest(raw) == BOARD_IMAGE, "unqualified-board")
    size = 2048 + sum(align(struct.unpack_from("<I", raw, i)[0], 2048)
                      for i in (8, 16, 1648))
    base = Boot.parse(raw[:size])
    p.need(p.digest(base.kernel) == BOARD_KERNEL and p.digest(base.dtb) == BOARD_DTB,
           "wrong-board-parts")
    # This pinned 16609 image has two concatenated newc archives. The first
    # starts with '.' and the second adds two firmware files in lib/firmware.
    # Remove just the '.' record and intermediate trailer, retaining the strict
    # shared decoder for all entries, including the second archive's parents.
    rd = gzip.decompress(base.ramdisk)
    p.need(len(rd) == 2983936 and rd[110:112] == b".\0"
           and rd[2712864:2712870] == rd[2713088:2713094] == b"070701"
           and rd[2712974:2712985] == b"TRAILER!!!\0"
           and not any(rd[2712985:2713088]), "unexpected-board-archive")
    tree = unpack_newc(rd[112:2712864] + rd[2713088:])
    p.need(len(tree) == 20 and {k for k, e in tree.items() if not stat.S_ISDIR(e.mode)}
           == ORIGINALS and all(stat.S_ISREG(tree[k].mode) for k in ORIGINALS)
           and tree["init"].data.count(ANCHOR) == 1, "unexpected-board-files")
    return base, tree


def validate_runtime(image, expected_manifest, sim_digest, source):
    """Match all scripts against source and all programs against the approved inventory."""
    inventory = p.inventory(image.schema)
    executables = p.ELF_V2 if image.schema == p.SCHEMA_V2 else (SIM, p.BRIDGE)
    p.need(p.sha(expected_manifest) and p.digest(image.manifest) == expected_manifest
           and set(image.files) == set(inventory), "unqualified-userspace")
    expected = p.canonical({
        "schema": image.schema, "version": image.version, "requires": p.requirements(image.schema),
        "files": {name: p.record(blob) for name, blob in image.files.items()},
    })
    p.need(p.valid_version(image.version) and image.manifest == expected, "wrong-userspace")
    p.need(PROFILES.get(image.version) == (expected_manifest, sim_digest),
           "unqualified-profile")
    p.need(p.sha(sim_digest) and p.digest(image.files[SIM]) == sim_digest
           and p.digest(image.files[p.BRIDGE]) == HFP, "wrong-elf-digest")
    for name in executables:
        p.check_arm64(image.files[name], "wrong-bridge-elf" if name == p.BRIDGE else "wrong-userspace-elf")
    # The common CLI must not carry a proof specific to a historical card.
    p.need(b"physical-sim1.json" not in image.files[SIM], "personal-sim-proof")
    for name, data in image.files.items():
        p.need(b"/home/" not in data and b"device-binding" not in data,
               "local-reference")
        if name in executables:
            continue
        p.need(b"\0" not in data and data == p.read(source, name, owner=os.geteuid()),
               "unreviewed-script")
    return image


def common_tree(image):
    tree = {}
    for rel, data in {**image.files, p.MANIFEST: image.manifest}.items():
        name = f"{ROOT}/{rel}"
        for parent in PurePosixPath(name).parents:
            if parent.name:
                tree.setdefault(str(parent), Entry(stat.S_IFDIR | 0o755))
        mode = 0o644 if rel == p.MANIFEST else p.mode(rel)
        tree[name] = Entry(stat.S_IFREG | mode, data)
    return tree


def encode(tree):
    raw = pack_newc(tree)
    p.need(unpack_newc(raw) == tree, "common-newc")
    packed = lzma.compress(raw, format=lzma.FORMAT_XZ, check=lzma.CHECK_CRC32, preset=9)
    p.need(lzma.decompress(packed) == raw, "common-xz")
    return packed, len(raw)


def hook(original, pin):
    p.need(p.sha(pin) and original.count(ANCHOR) == 1, "bad-hook")
    # Publish in a separate, inactive directory. No units, /etc or persistent
    # paths are touched. This stage cannot select a development-rootfs modem.
    script = """\t\t\t# A22x board carrier. No approved target platform is present.
\t\t\tif [ -d /newroot/run ] && [ ! -L /newroot/run ] &&
\t\t\t   echo "@PIN@  /@ARCHIVE@" | sha256sum -c - >/dev/null &&
\t\t\t   mount -t tmpfs -o mode=0755,nosuid,nodev tmpfs /newroot/run; then
\t\t\t\t( set -o pipefail
\t\t\t\t  cd /newroot/run && mkdir -m 0700 .a22x-common &&
\t\t\t\t  cd .a22x-common && { xzcat /@ARCHIVE@ | cpio -idmu; } &&
\t\t\t\t  test -s run/a22x/runtime.json &&
\t\t\t\t  echo missing-qualified-platform >run/a22x/platform-status &&
\t\t\t\t  mv run/a22x ../a22x-common
\t\t\t\t) || msg "A22x common stage rejected"
\t\t\tfi
""".replace("@PIN@", pin).replace("@ARCHIVE@", ARCHIVE).encode("ascii")
    result = original.replace(ANCHOR, script + ANCHOR)
    subprocess.run(["/bin/sh", "-n"], input=result, check=True)
    return result


def compose(raw, image, expected_manifest, sim_digest, *, limit=LIMIT):
    p.need(type(limit) is int and 0 < limit <= LIMIT, "invalid-partition")
    base, rd = board(raw)
    source = HERE.parent / "modem-userspace/root-usr/lib/a22x"
    validate_runtime(image, expected_manifest, sim_digest, source)
    common = common_tree(image)
    packed, unpacked = encode(common)
    rd[ARCHIVE] = Entry(stat.S_IFREG | 0o600, packed)
    rd["init"] = Entry(stat.S_IFREG | 0o755, hook(rd["init"].data, p.digest(packed)))
    data = base.replace_ramdisk(rd, limit)
    candidate = Boot.parse(data)
    back = unpack_newc(gzip.decompress(candidate.ramdisk))
    p.need(back == rd and candidate.kernel == base.kernel and candidate.dtb == base.dtb
           and unpack_newc(lzma.decompress(back[ARCHIVE].data)) == common,
           "carrier-roundtrip")
    report = {
        "schema": "a22x-common-carrier-v1", "result": "OFFLINE_PASS",
        "physical": "NOT_RUN", "release": False, "flashable": False,
        "platform_status": "missing-qualified-platform", "modem_start": False,
        "board": p.BOARD, "kernel": BOARD_KERNEL, "dtb": BOARD_DTB,
        "source_sha256": BOARD_IMAGE, "manifest_sha256": expected_manifest,
        "version": image.version, "uapi": p.ABI, "sim": p.record(image.files[SIM]),
        "files": len(image.files), "userspace_bytes": sum(map(len, image.files.values())),
        "userspace_cpio": unpacked, "userspace_xz": p.record(packed),
        "partition_bytes": limit, "remaining_bytes": limit - len(data),
        "image": p.record(data),
    }
    return data, report


def write_once(path, data):
    p.need(path.is_absolute() and not path.resolve().is_relative_to(HERE.parents[2]),
           "output-must-be-outside-repository")
    with path.open("xb") as file:
        os.fchmod(file.fileno(), 0o600)
        p.need(file.write(data) == len(data), "short-write")
        file.flush()
        os.fsync(file.fileno())
    p.need(path.read_bytes() == data, "readback")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--board", type=Path, required=True)
    parser.add_argument("--userspace", type=Path, required=True)
    parser.add_argument("--manifest-sha256", required=True)
    parser.add_argument("--sim-sha256", required=True)
    parser.add_argument("--carrier-output", type=Path)
    args = parser.parse_args()
    base = p.read(args.board.parent, args.board.name, owner=os.geteuid(), limit=LIMIT)
    image = p.verify(args.userspace, args.manifest_sha256, owner=os.geteuid())
    data, report = compose(base, image, args.manifest_sha256, args.sim_sha256)
    if args.carrier_output:
        write_once(args.carrier_output, data)
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (p.Refused, OSError, subprocess.SubprocessError) as error:
        print("REFUSED", str(error) if isinstance(error, p.Refused) else type(error).__name__,
              file=sys.stderr)
        raise SystemExit(2)
