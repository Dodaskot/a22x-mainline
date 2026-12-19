#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Compare admission and marker paths for data-capable versions using inert files."""
import argparse
from itertools import product
import json
from pathlib import Path
import sys
from unittest.mock import patch

if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
    raise SystemExit("use python3 -IB")
sys.path.insert(0, str(Path(__file__).resolve().parent))
from inbox import cli, f, p, rt, OWNER, WRITER, python, trial, refuse


@patch.object(rt, "MM_GENERATION_SHA256", p.digest(f.GENERATION))
@patch.object(rt, "WRITER_SHA256", p.digest(WRITER))
def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--sysroot", type=Path)
    args = parser.parse_args()
    command = (["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []) + [str(args.binary)]
    accepted = wrong = tampered = 0
    for version, source, explicit, data, profile in product(
            p.MM_RELEASES, ("boot", "package"), (False, True), (False, True), (False, True)):
        if version not in p.MM_DATA_VERSIONS and not data:
            continue  # These combinations have their own coverage in inbox.py.
        spec = dict(version=version, source=source, explicit=explicit, data=data, profile=profile)
        if version not in p.MM_DATA_VERSIONS or not all((explicit, data, profile)):
            refuse(command, spec)
            wrong += 1
            continue
        with trial(**spec) as (root, fd, select, verify, pin), trial(**spec) as other:
            expected = p.canonical(python(other[0], pin))
            assert cli.invoke(command, "select", fd, select) == expected
            assert cli.invoke(command, "verify", fd, verify) == expected
            assert f.selection(root) == f.selection(other[0])
            receipt = rt.verify_snapshot(root / rt.SELECTED, OWNER, f.MEDIA, boot_pin=pin)
            assert receipt["mm_inbox_native"] is True and receipt["mm_data_native"] is True
            assert receipt["ofono"] is False
            if version == p.MM_08:
                for key, name in (("mm_cs_multi", "mm.cs.multi"), ("mm_mode_read", "mm.mode.read")):
                    marker = root / rt.SELECTED / name
                    assert key not in receipt and not marker.exists()
                    f.put(marker, b"1\n", 0o644)
                    cli.invoke(command, "verify", fd, verify, fail=True)
                    marker.unlink()
                    tampered += 1
            accepted += 1
            for name in (rt.DATA_MARKER, rt.INBOX_MARKER, rt.MM_MARKER):
                marker = root / rt.SELECTED / name
                assert marker.read_bytes() == b"1\n"
                for raw, mode in ((b"1", 0o644), (b"1\n", 0o600), (b"0\n", 0o644)):
                    f.put(marker, raw, mode)
                    cli.invoke(command, "verify", fd, verify, fail=True)
                    tampered += 1
                marker.unlink()
                cli.invoke(command, "verify", fd, verify, fail=True)
                tampered += 1
                f.put(marker, b"1\n", 0o644)
            assert cli.invoke(command, "verify", fd, verify) == expected
    for version in p.MM_DATA_VERSIONS:
        for bad in (False, 1, None, "true", [], {}):
            refuse(command, dict(version=version, data=True, data_value=bad))
            wrong += 1
        refuse(command, dict(version=version, data=True, withdrawn=True))
        wrong += 1
    assert (accepted, wrong, tampered) == (8, 108, 100)
    print(json.dumps(dict(result="OFFLINE_PASS", elf=p.digest(args.binary.read_bytes()),
                          admitted=accepted, refused=wrong, tampered=tampered,
                          synthetic=True, physical="NOT_RUN"), sort_keys=True))


if __name__ == "__main__":
    main()
