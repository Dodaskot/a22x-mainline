#!/usr/bin/env python3
"""Verify the supported GNOME Calls 48.2 pair without running either binary."""
import argparse
import hashlib
from pathlib import Path
import re
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).absolute().parent))
import ui_pair


def inventory(path, pin):
    if path.is_symlink() or hashlib.sha256(path.read_bytes()).hexdigest() != pin:
        raise RuntimeError('Unexpected file content')
    def elf(flag):
        return subprocess.check_output(['readelf', '-W', flag, str(path.absolute())],
                                       text=True, env={'PATH':'/usr/bin:/bin', 'LC_ALL':'C'})
    header = elf('-h')
    if 'AArch64' not in header or 'ELF64' not in header:
        raise RuntimeError('Expected an ARM64 ELF')
    needed = re.findall(r'\(NEEDED\).*?\[(.*?)\]', elf('-d'))
    symbols = set()
    for line in elf('--dyn-syms').splitlines():
        p = line.split()
        if len(p) >= 8 and p[4] in ('GLOBAL','WEAK') and p[6] != 'UND':
            symbols.add((p[7],p[3],p[4],p[5]))
    if not needed or not symbols:
        raise RuntimeError('Incomplete ELF inventory')
    return needed, symbols


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--reference', type=Path, required=True, help='extracted original Debian package root')
    parser.add_argument('--build', type=Path, required=True, help='rebuilt ARM64 binary directory')
    args = parser.parse_args()
    for original, pin in ((ui_pair.d.BIN, ui_pair.d.BINARY), (ui_pair.d.PLUGIN, ui_pair.d.STOCK)):
        initial = inventory(args.reference / str(original).lstrip('/'), pin)
        candidate = inventory(args.build / original.name, ui_pair.PINS[original.name])
        if initial != candidate:
            raise RuntimeError('Dependencies or symbols differ')
        print(original.name, 'AArch64', len(initial[0]), 'dependencies,', len(initial[1]), 'exports')


if __name__ == '__main__':
    main()
