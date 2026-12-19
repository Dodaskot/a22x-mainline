# SPDX-License-Identifier: GPL-2.0-or-later
"""Fixture-only exec handoff. No root discovery or system service operations."""
import fcntl
import hashlib
import os
import stat
import struct


HEADER = struct.Struct("<8sBB6xQQ32s32s32s32s")
SEALS = fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL
ACTIONS = {"select": 1, "verify": 2}


def admission(root_fd, action, flags, boot, preference, first, second):
    """Supply hashes of the independently admitted bytes in their fixed order."""
    root = os.fstat(root_fd)
    if not stat.S_ISDIR(root.st_mode) or root.st_uid != os.geteuid() or root.st_mode & 0o6022:
        raise ValueError("fixture-root")
    if (preference is None) != (action == "verify") or flags & ~15:
        raise ValueError("fixture-action")
    pins = (boot, bytes(32) if preference is None else preference, first, second)
    if any(len(pin) != 32 for pin in pins):
        raise ValueError("pin-size")
    return HEADER.pack(b"A22XSL1\0", ACTIONS[action], flags, root.st_dev, root.st_ino, *pins)


def readonly_record(record, *, seals=SEALS, mode=0o400, writable=False):
    """The parameters other than record exist only for rejection tests."""
    fd = os.memfd_create("selector-admission", os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
    try:
        if os.write(fd, record) != len(record):
            raise OSError("short-admission")
        os.fchmod(fd, mode)
        fcntl.fcntl(fd, fcntl.F_ADD_SEALS, seals)
        return os.dup(fd) if writable else os.open(f"/proc/self/fd/{fd}", os.O_RDONLY | os.O_CLOEXEC)
    finally:
        os.close(fd)


def exec_checked(binary, binary_pin, action, root_fd, record):
    """Replace this process. No Python service, subprocess, RPC or reply pipe."""
    marker = os.open(".a22x-selector-fixture", os.O_NOFOLLOW | os.O_CLOEXEC | os.O_RDONLY |
                     os.O_NONBLOCK, dir_fd=root_fd)
    try:
        meta = os.fstat(marker)
        if not (stat.S_ISREG(meta.st_mode) and meta.st_uid == os.geteuid() and meta.st_nlink == 1
                and stat.S_IMODE(meta.st_mode) == 0o600
                and os.read(marker, 96) == b"synthetic-selector-mm-v2\n"):
            raise ValueError("fixture-required")
    finally:
        os.close(marker)
    if action not in ACTIONS or root_fd < 3 or len(record) != HEADER.size:
        raise ValueError("fixture-input")
    elf = os.open(binary, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        meta = os.fstat(elf)
        if not (stat.S_ISREG(meta.st_mode) and meta.st_uid == os.geteuid() and meta.st_nlink == 1
                and stat.S_IMODE(meta.st_mode) == 0o755 and 64 < meta.st_size <= 4 << 20):
            raise ValueError("untrusted-elf")
        with os.fdopen(os.dup(elf), "rb") as stream:
            if hashlib.file_digest(stream, "sha256").digest() != binary_pin:
                raise ValueError("wrong-elf")
        before = os.get_inheritable(root_fd)
        receipt = readonly_record(record)
        try:
            os.set_inheritable(root_fd, True)
            os.set_inheritable(receipt, True)
            os.execve(elf, ["a22x-selector", action, str(root_fd), str(receipt)],
                      {"LC_ALL": "C", "PATH": "/usr/bin:/bin"})
        finally:
            os.set_inheritable(root_fd, before)
            os.close(receipt)
    finally:
        os.close(elf)
