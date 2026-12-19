# SPDX-License-Identifier: GPL-2.0-or-later
"""Only synthetic RTBL v3 records, with no identities or captured requests."""
from pathlib import Path
import struct
import sys
import unittest

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import payload
import table_shapes as shape


def words(*values):
    return struct.pack(f"<{len(values)}I", *values)


def row(*, drive="X", name="EXAMPLE", offset=0, size=34, count=17, index=0, ident=17, flags=0,
        reserved_mask=False, bad_reply=False):
    key = (drive + ":\\" + name + "\0").encode("utf-16le")
    padded = key + bytes(-len(key) % 4)
    params = words(31, 0, 0, 0x700, 0, offset, 1, 0, count, 0)
    query = words(0, 72+len(padded), 14, 0, 0x1022, 2, len(key)) + padded + words(40) + params
    mask = bytearray(len(query))
    mask[0 if reserved_mask else len(mask)-4] = 1
    data = b"fixture".ljust(count,b"x")[:count] + bytes(-count % 4)
    reply = words(0,56+len(data),15,0,0xffff1022,4,8,31,1 if bad_reply else 0,
                  4,size,4,count,count) + data
    return words(ident, flags, index, len(query), len(reply)) + query + mask + reply


def table(*rows):
    data = b"".join(rows)
    return words(0x4c425452, 3, 32+len(data), len(rows), shape.checksum(data), 0, 0, 0) + data


class Shapes(unittest.TestCase):
    def test_synthetic_projection_only(self):
        rows = shape.decode(table(row(),row(index=1,ident=18,offset=17,flags=1)))
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0].filename(), rows[1].filename())
        self.assertNotIn("EXAMPLE", rows[0].filename())
        self.assertNotIn(b"fixture", rows[0].contents())
        self.assertEqual((rows[0].offset, rows[1].offset), (0, 17))
        self.assertEqual(rows[0].path_bytes, 2*(len(rows[0].filename())+4))
        self.assertEqual(len(rows[0].contents()), 34)

    def test_reject_unsafe_dimensions(self):
        good = table(row())
        cases = (b"", good[:-1], good[:-1]+b"z", table(), table(row(ident=0)),
                 table(row(flags=2)), table(row(index=1)), table(row(),row(index=1)),
                 table(row(drive="S")),table(row(reserved_mask=True)),table(row(bad_reply=True)),
                 table(row(size=0)),table(row(offset=24)),table(row(size=3 << 20)),
                 table(row(count=16385,size=16385)))
        for number, bad in enumerate(cases):
            with self.subTest(case=number), self.assertRaises(payload.Refused):
                shape.decode(bad)


if __name__ == "__main__":
    unittest.main()
