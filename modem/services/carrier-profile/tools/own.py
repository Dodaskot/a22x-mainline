#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Make a carrier table from the rows which this project has tried itself.

  own.py DEFAULTS ROWS OUTPUT

DEFAULTS is `carrier-table defaults`. ROWS has a line for each profile, its
name and the fields in which it differs from the default, and below it an
indented line for each network code.
"""
import sys

from convert import write


def main(defaults, source, output):
    with open(defaults, encoding="ascii") as f:
        head, *rest = f.read().splitlines()
    default = dict(line.split("=", 1) for line in rest)
    chosen, rows, name = {}, [], None
    with open(source, encoding="ascii") as f:
        for line in f:
            words = line.split("#")[0].split()
            if not words:
                continue
            if line[0].isspace():
                rows.append((words[0], "", "", "", "", name))
                continue
            name, *fields = words
            wrong = [w for w in fields if default.get(w.split("=")[0], w) == w]
            if wrong or name in chosen:
                sys.exit(f"own.py: {name}: {wrong or 'twice'}")
            chosen[name] = set(fields)
    write(output, head, chosen, rows)


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    main(*sys.argv[1:])
