#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Host tool: amr.tsv, payloads of RFC 4867 §4.3 and §4.4 as strings of bits."""
import hashlib
import pathlib

BITS = {
    "nb": [95, 103, 118, 134, 148, 159, 204, 244, 39],
    "wb": [132, 177, 253, 285, 317, 365, 397, 461, 477, 40],
}


def octets(bits):
    bits += "0" * (-len(bits) % 8)
    return bytes(int(bits[i : i + 8], 2) for i in range(0, len(bits), 8))


rows = []
for codec, table in BITS.items():
    sid = len(table) - 1
    lists = [[kind] for kind in range(sid + 1)]
    lists += [[sid, 15, 0], [1, 2], [sid - 1] * 3, [3, 15, 3, sid], list(range(8)), [0] * 12]
    for i, kinds in enumerate(lists):
        for aligned in (0, 1):
            request = 15 if i % 3 == 0 else i % sid
            toc, speech, stored = [], [], []
            for n, kind in enumerate(kinds):
                size = 0 if kind == 15 else table[kind]
                seed = hashlib.shake_256(b"%s %d %d" % (codec.encode(), i, n)).digest(64)
                bits = "".join(f"{b:08b}" for b in seed)[:size]
                good = n % 4 != 3
                toc.append(f"{n + 1 < len(kinds):b}{kind:04b}{good:b}")
                speech.append(bits)
                stored.append(octets(f"0{kind:04b}{good:b}00" + bits).hex())
            parts = [f"{request:04b}"] + toc + speech
            if aligned:
                payload = b"".join(octets(p) for p in parts)
            else:
                payload = octets("".join(parts))
            rows.append(
                "\t".join([codec, str(aligned), str(request), ",".join(stored), payload.hex()])
            )
(pathlib.Path(__file__).parent / "amr.tsv").write_text("\n".join(rows) + "\n")
