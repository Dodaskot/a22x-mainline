# SPDX-License-Identifier: GPL-2.0-or-later
"""Deterministic, regular-file-only BOOT v2 / newc codec for the A22x 16609 input."""
from dataclasses import dataclass
import gzip
import hashlib
from pathlib import PurePosixPath
import stat
import struct
import zlib

from payload import need

LIMIT = 33554432
EPOCH = 1797326359


@dataclass(frozen=True)
class Entry:
    mode: int
    data: bytes = b""


def align(n, page=4):
    return (n + page - 1) // page * page


def valid_path(s):
    return s and not s.startswith("/") and not {"", ".", ".."}.intersection(s.split("/")) and "\0" not in s


def unpack_newc(data):
    entries = {}
    pos = 0
    while True:
        need(len(entries) <= 1024 and data[pos:pos+6] == b"070701"
             and pos + 110 <= len(data), "cpio-header")
        fields = [int(data[i:i+8], 16) for i in range(pos+6, pos+110, 8)]
        _, mode, uid, gid, nlink, _, size, _, _, major, minor, n, chk = fields
        pos += 110
        need(uid == gid == major == minor == chk == 0 and 1 < n <= 1024
             and pos + n <= len(data) and data[pos+n-1] == 0, "cpio-metadata")
        name = data[pos:pos+n-1].decode("ascii")
        pos = align(pos+n)
        if name == "TRAILER!!!":
            need(size == 0 and not any(data[pos:]), "cpio-trailer")
            return entries
        need(valid_path(name) and name not in entries and len(data) >= pos + size, "cpio-path")
        need((stat.S_ISDIR(mode) and not size) or (nlink == 1 and
             (stat.S_ISREG(mode) or stat.S_ISLNK(mode))), "cpio-type")
        parent = str(PurePosixPath(name).parent)
        need(parent == "." or (parent in entries and stat.S_ISDIR(entries[parent].mode)),
             "cpio-ancestor")
        entries[name] = Entry(mode, data[pos:pos+size])
        pos = align(pos+size)


def pack_newc(entries):
    data = bytearray()
    for ino, name in enumerate([*sorted(entries), "TRAILER!!!"], start=1):
        need(valid_path(name), "bad-output-path")
        entry = entries.get(name, Entry(0))
        encoded = name.encode("ascii") + b"\0"
        fields = (ino, entry.mode, 0, 0, 2 if stat.S_ISDIR(entry.mode) else 1, EPOCH,
                  len(entry.data), 0, 0, 0, 0, len(encoded), 0)
        data += b"070701" + b"".join(b"%08X" % i for i in fields) + encoded
        data += b"\0" * (-len(data) % 4)
        data += entry.data
        data += b"\0" * (-len(data) % 4)
    data += b"\0" * (-len(data) % 512)
    return bytes(data)


def boot_id(kernel, ramdisk, dtb):
    h = hashlib.sha1()
    for part in (kernel, ramdisk, b"", b"", dtb):
        h.update(part)
        h.update(struct.pack("<I", len(part)))
    return h.digest().ljust(32, b"\0")


@dataclass(frozen=True)
class Boot:
    header: bytes
    kernel: bytes
    ramdisk: bytes
    dtb: bytes

    @classmethod
    def parse(cls, raw):
        need(2048 <= len(raw) <= LIMIT and raw[:8] == b"ANDROID!", "boot-header")
        ks, _, rs, _, ss, _, _, page, version = struct.unpack_from("<9I", raw, 8)
        recovery, offset, size, ds = struct.unpack_from("<IQII", raw, 1632)
        need((page, version, ss, recovery, offset, size) == (2048, 2, 0, 0, 0, 1660)
             and min(ks, rs, ds) > 0 and not any(raw[size:page]), "unsupported-boot")
        ro = page + align(ks, page)
        do = ro + align(rs, page)
        need(do + align(ds, page) == len(raw) and not any(raw[page+ks:ro])
             and not any(raw[ro+rs:do]) and not any(raw[do+ds:]), "boot-size")
        b = cls(raw[:page], raw[page:page+ks], raw[ro:ro+rs], raw[do:do+ds])
        need(b.header[576:608] == boot_id(b.kernel, b.ramdisk, b.dtb), "boot-id")
        return b

    def replace_ramdisk(self, entries, limit):
        need(0 < limit <= LIMIT, "invalid-partition")
        raw = pack_newc(entries)
        need(unpack_newc(raw) == entries, "cpio-roundtrip")
        # A fixed OS tag and mtime make the gzip header independent of the host.
        compressed = bytearray(gzip.compress(raw, 9, mtime=0))
        compressed[9] = 255
        data = bytes(compressed)
        h = bytearray(self.header)
        struct.pack_into("<I", h, 16, len(data))
        h[576:608] = boot_id(self.kernel, data, self.dtb)
        page = len(h)
        image = bytes(h) + b"".join(x.ljust(align(len(x), page), b"\0")
                                    for x in (self.kernel, data, self.dtb))
        need(len(image) <= limit, f"boot-does-not-fit-{len(image)}-bytes")
        check = Boot.parse(image)
        need(check.kernel == self.kernel and check.dtb == self.dtb and
             zlib.decompress(check.ramdisk, wbits=31) == raw, "boot-roundtrip")
        return image
