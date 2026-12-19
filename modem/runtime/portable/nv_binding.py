# SPDX-License-Identifier: GPL-2.0-or-later
"""Read-only qualification library for an isolated, trusted A22x mount owner.

No CLI, discovery of candidate partitions, mount, reformat, shell, radio
operation or service management. Only the coordinator can supply pre-opened
descriptors for an independently approved target. Never approve a contract
using a snapshot, worker, binding or id copied from another phone.
"""
from dataclasses import dataclass
import fcntl
import hashlib
import os
from pathlib import Path
import re
import stat

import nv_snapshot as nv
import payload as p
import runtime as rt

LABELS = {
    "nvdata": {"nvdata"},
    "protect_f": {"protect1", "protect_f"},
    "protect_s": {"protect2", "protect_s"},
    "md1img": {"md1img"},
}


@dataclass(frozen=True, repr=False)
class Binding:
    # Private, independently approved per-device input. Do not serialize it.
    boot_id: str
    cid_sha256: str
    firmware_sha256: str
    firmware_bytes: int
    worker_sha256: str
    # Recovery must explicitly qualify which layout is present on this unit.
    partitions: tuple[tuple[str, str], ...]


def _contract(binding):
    p.need(type(binding) is Binding and type(binding.boot_id) is str
           and re.fullmatch(r"[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}", binding.boot_id)
           and p.sha(binding.cid_sha256) and p.sha(binding.firmware_sha256)
           and p.sha(binding.worker_sha256) and type(binding.firmware_bytes) is int
           and 0 < binding.firmware_bytes < 1 << 32, "invalid-local-binding")
    parts = binding.partitions
    p.need(type(parts) is tuple and len(parts) == len(LABELS) and
           all(type(t) is tuple and len(t) == 2 and all(type(v) is str for v in t)
               for t in parts), "invalid-layout")
    by_role = dict(parts)
    p.need(by_role.keys() == LABELS.keys() and
           all(name in LABELS[role] for role, name in parts), "invalid-partition-role")
    p.need((by_role["protect_f"], by_role["protect_s"]) in
           (("protect1", "protect2"), ("protect_f", "protect_s")), "mixed-layout")
    return by_role


def _bytes(path, size):
    with path.open("rb") as f:
        data = f.read(size+1)
    p.need(0 < len(data) <= size, "kernel-attribute")
    return data


def _partition(event, device, label):
    fields = {}
    for line in event.splitlines():
        key, sep, value = line.partition(b"=")
        p.need(key and sep and key not in fields, "invalid-uevent")
        fields[key] = value
    p.need(fields.get(b"DEVTYPE") == b"partition"
           and fields.get(b"PARTNAME") == label.encode("ascii")
           and fields.get(b"MAJOR") == str(os.major(device)).encode("ascii")
           and fields.get(b"MINOR") == str(os.minor(device)).encode("ascii")
           and re.fullmatch(rb"mmcblk0p[1-9][0-9]*", fields.get(b"DEVNAME", b""))
           and fields.get(b"PARTN") == fields[b"DEVNAME"].removeprefix(b"mmcblk0p"),
           "wrong-partition")


def _storage(device, label):
    node = Path("/sys/dev/block") / f"{os.major(device)}:{os.minor(device)}"
    partition = node.resolve(strict=True)
    p.need(partition.parent == Path("/sys/block/mmcblk0").resolve(strict=True)
           and re.fullmatch("mmcblk0p[1-9][0-9]*", partition.name), "other-storage")
    _partition(_bytes(partition / "uevent", 4096), device, label)


def _mount(info, identity):
    # A read-only bind of a writable superblock is insufficient. Require the
    # complete root of an existing, privately mounted, read-only ext4 volume.
    device = f"{os.major(identity.device)}:{os.minor(identity.device)}".encode("ascii")
    found = 0
    for line in info.splitlines():
        left, sep, right = line.partition(b" - ")
        fields = left.split(b" ")
        p.need(sep and len(fields) >= 6, "mountinfo")
        if fields[2] != device:
            continue
        detail = right.split(b" ")
        p.need(len(detail) == 3 and detail[0] == b"ext4", "volume-format")
        for flags in (fields[5].split(b","), detail[2].split(b",")):
            p.need(b"ro" in flags and b"rw" not in flags, "writable-volume")
        if fields[0] == str(identity.mount_id).encode("ascii"):
            p.need(fields[3] == b"/" and identity.inode == 2, "subdirectory-volume")
            found += 1
    p.need(found == 1, "unknown-volume")


def _firmware(fd, binding, occupied):
    p.need(type(fd) is int and fd >= 0, "missing-firmware")
    st = os.fstat(fd)
    flags = fcntl.fcntl(fd, fcntl.F_GETFL)
    p.need(stat.S_ISBLK(st.st_mode) and not flags & (os.O_PATH | os.O_ACCMODE)
           and st.st_rdev not in occupied, "unqualified-firmware-fd")
    _storage(st.st_rdev, "md1img")
    h = hashlib.sha256()
    offset = 0
    while offset < binding.firmware_bytes:
        n = min(binding.firmware_bytes-offset, 1 << 20)
        block = os.pread(fd, n, offset)
        p.need(len(block) == n, "firmware-short-read")
        h.update(block)
        offset += n
    p.need(os.path.samestat(st, os.fstat(fd)) and h.hexdigest() == binding.firmware_sha256,
           "firmware-mismatch")
    return h.hexdigest()


def _board(binding):
    kernel = os.uname()
    p.need(kernel.machine == "aarch64" and
           (kernel.release, kernel.version) == (rt.COMPATIBLE, rt.BUILD), "wrong-kernel")
    tree = Path("/sys/firmware/devicetree/base")
    dt = _bytes(tree / "compatible", 1024).split(b"\0")
    tags = _bytes(tree / "chosen/atag,boot", 4096)
    p.need(dt[:2] == [b"samsung,a22x", b"mediatek,mt6833"] and tags[8:12] == bytes(4),
           "board-or-boot-mode")
    notes = _bytes(Path("/sys/kernel/notes"), 84)
    boot = _bytes(Path("/proc/sys/kernel/random/boot_id"), 37)
    cid = _bytes(Path("/sys/block/mmcblk0/device/cid"), 33)
    p.need(len(notes) == 84 and p.digest(notes) == nv.NOTES
           and boot == binding.boot_id.encode("ascii") + b"\n"
           and re.fullmatch(rb"[0-9A-Fa-f]{32}\n", cid)
           and p.digest(cid) == binding.cid_sha256, "identity-mismatch")


def qualify(binding, firmware_fd, sources):
    """Confirm current normal BOOT, firmware and all raw source volumes.

    The caller must mount originals read-only without journal replay before
    entry and keep them isolated from writers. This code never mounts them.
    """
    try:
        labels = _contract(binding)
        _board(binding)
        p.need(type(sources) is dict and sources.keys() == LABELS.keys() - {"md1img"},
               "volume-coverage")
        mounts = tuple((name, nv.identify(fd)) for name, fd in sorted(sources.items()))
        occupied = {m.device for _, m in mounts}
        p.need(len(occupied) == len(mounts), "duplicate-volume")
        info = _bytes(Path("/proc/self/mountinfo"), 4 << 20)
        for role, identity in mounts:
            _storage(identity.device, labels[role])
            _mount(info, identity)
        actual = _firmware(firmware_fd, binding, occupied)
        _board(binding)
        target = nv.Target(("samsung,a22x", "mediatek,mt6833"), 0, binding.boot_id,
                           (rt.COMPATIBLE, rt.BUILD), nv.NOTES, binding.cid_sha256,
                           actual, binding.firmware_bytes)
        authority = nv.Authority(target, nv.REQUIRED, mounts, binding.worker_sha256)
        nv._validate(authority, target, sources)
        return authority
    except OSError:
        raise p.Refused("target-qualification") from None


def inspect_target(binding, firmware_fd, sources):
    """Return local evidence for independent review. This does not enroll."""
    authority = qualify(binding, firmware_fd, sources)
    generation = nv.inspect(authority, authority.target, sources)
    p.need(qualify(binding, firmware_fd, sources) == authority, "target-changed")
    return generation


def provision_target(binding, firmware_fd, sources, approved, output_fd):
    """Publish only a freshly approved generation on separate private storage."""
    def recheck():
        return qualify(binding, firmware_fd, sources)
    authority = recheck()
    p.need(type(approved) is nv.Generation and approved.authority == authority,
           "target-changed")
    nv.provision(approved, authority.target, sources, output_fd, recheck=recheck)
