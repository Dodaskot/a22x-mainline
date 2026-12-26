#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Host tool: modp.tsv and primes.tsv, from the formulas in RFC 2409 §6 and RFC 3526."""
import hashlib
import pathlib

here = pathlib.Path(__file__).parent


def pi_floor(bits):
    """[2^bits pi] by Machin's formula, so no copied constant is involved."""
    guard = 64
    one = 1 << (bits + guard)

    def arctan(n):
        term, total, k = one // n, 0, 1
        while term:
            total += term // k if k % 4 == 1 else -(term // k)
            term //= n * n
            k += 2
        return total

    return 4 * (4 * arctan(5) - arctan(239)) >> guard


GROUPS = {
    2: (1024, 129093),
    5: (1536, 741804),
    14: (2048, 124476),
    15: (3072, 1690314),
    16: (4096, 240904),
}
rows, primes = [], []
for group, (bits, end) in GROUPS.items():
    p = 2**bits - 2 ** (bits - 64) - 1 + 2**64 * (pi_floor(bits - 130) + end)
    size, last = bits // 8, None
    primes.append(f"{group}\t{p.to_bytes(size).hex()}\n")
    for i in range(6 if group == 14 else 3):
        x = hashlib.shake_256(b"a22x swu %d" % i).digest(40)
        if i == 4:
            x = bytes(39) + b"\x01"
        if i == 5:
            x = b"\xff" * 40
        n = int.from_bytes(x)
        y = pow(2, n, p)
        shared = pow(last, n, p) if last else 0
        numbers = [x, y.to_bytes(size), shared.to_bytes(size)]
        rows.append("\t".join([str(group)] + [n.hex() for n in numbers]))
        last = y
(here / "modp.tsv").write_text("\n".join(rows) + "\n")
(here / "primes.tsv").write_text("".join(primes))
