# SPDX-License-Identifier: GPL-2.0-or-later
"""Reduce a locally verified n084 table to anonymous test dimensions in RAM.

No serialized path table, data bytes, masked fields or request payloads leave
this decoder. The caller retains its inputs and approves their provenance.
"""
from dataclasses import dataclass
import hashlib
import struct

from payload import need


@dataclass(frozen=True, repr=False)
class Shape:
    letter: str
    synthetic_id: int
    path_bytes: int
    total: int
    offset: int
    count: int

    def filename(self):
        # Only the length, a fixed drive letter and a test sequence number.
        label = f"{self.synthetic_id:03x}"
        width = self.path_bytes // 2 - 4
        need(width >= len(label), "short-fixture")
        return label.rjust(width, "N")

    def contents(self):
        token = f"synthetic-{self.synthetic_id}".encode("ascii")
        return hashlib.shake_256(token).digest(self.total)


def _u(data, at):
    return struct.unpack_from("<I", data, at)[0]


def checksum(data):
    h = 2166136261
    for b in data:
        h = (h ^ b) * 16777619 & 0xffffffff
    return h


def decode(table):
    need(32 <= len(table) <= 8 << 20, "table-length")
    magic, version, size, number, check, *reserved = struct.unpack_from("<8I", table)
    need(magic == 0x4c425452 and version == 3 and size == len(table)
         and 0 < number <= 1536 and not any(reserved)
         and checksum(table[32:]) == check, "table-header")
    ids, files, records = set(), {}, []
    pos = 32
    for row in range(number):
        need(pos+20 <= size, "row-length")
        ident, flags, index, qn, ln = struct.unpack_from("<5I", table, pos)
        pos += 20
        need(ident and ident not in ids and flags in (0, 1) and index == row
             and 76 <= qn <= 512 and 56 <= ln <= 56+16384 and pos+2*qn+ln <= size,
             "row-header")
        ids.add(ident)
        q = table[pos:pos+qn]
        mask = table[pos+qn:pos+2*qn]
        a = table[pos+2*qn:pos+2*qn+ln]
        pos += 2*qn+ln
        need(struct.unpack_from("<6I", q) == (0, qn, 14, 0, 0x1022, 2), "table-op")
        pn = _u(q, 24)
        base = 28+((pn+3) & ~3)
        need(14 <= pn <= 256 and not pn % 2 and base+44 == qn and _u(q, base) == 40,
             "table-path-length")
        name = q[28:28+pn]
        need(name[0] in b"XYZ" and name[1:6] == b"\0:\0\\\0" and name[-2:] == b"\0\0",
             "table-path")
        start = base+4
        need(_u(q, start) == 31 and _u(q, start+12) == 0x700 and _u(q, start+24) == 1,
             "table-flags")
        for i, value in enumerate(mask):
            unused = i >= start and (i-start)//4 in (1, 2, 4, 7, 9)
            need(value == 0 or value == 1 and (unused or 28+pn <= i < base), "table-mask")
        offset, count, total = _u(q, start+20), _u(q, start+32), _u(a, 40)
        need(0 < count <= 16384 and offset+count <= total <= 2 << 20
             and ln == 56 + ((count+3) & ~3), "table-span")
        need(struct.unpack_from("<14I", a) ==
             (0, ln, 15, 0, 0xffff1022, 4, 8, 31, 0, 4, total, 4, count, count)
             and not any(a[56+count:]), "table-response")
        idx = files.setdefault((name, total), len(files))
        records.append(Shape(chr(name[0]), idx, pn, total, offset, count))
    need(pos == size and sum(total for _, total in files) <= 64 << 20, "table-budget")
    return records
