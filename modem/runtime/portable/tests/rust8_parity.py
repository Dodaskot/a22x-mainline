#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Compare adjacent packages byte-for-byte, never start selected service binaries."""
from contextlib import contextmanager
from itertools import product
from pathlib import Path
import argparse
import json
import os
import sys

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parents[1] / "selector-native/tests")]
import standalone as cli
from test_userspace_rust8 import (PROFILES, PINS, MEDIA, p, deb, release, newer, rt, OWNER, put,
                                   laboratory, cold, assert_selection, request, record)


@contextmanager
def admitted(archives, writer, boot, package, raw):
    with laboratory(archives, writer, boot, package) as root:
        assert MEDIA == cli.fixture.MEDIA
        # The approved disposable test suite supplies an injected reader and
        # inactive store check. There is deliberately no system-bus access.
        put(root / rt.PREFERENCE, raw, 0o600)
        fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
        try:
            yield root, fd, cli.proof(fd, "select", 15, PINS[boot], raw), \
                cli.proof(fd, "verify", 15, PINS[boot], None)
        finally:
            os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archives", type=Path, nargs=2, required=True)
    parser.add_argument("--first", type=int, choices=(7, 8), default=7)
    parser.add_argument("--previous-selector", action="store_true",
                        help="Require safe refusal of .9 MM on the original .8 selector")
    parser.add_argument("--writer", type=Path, required=True)
    parser.add_argument("--selector", type=Path, required=True)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--sysroot", type=Path)
    args = parser.parse_args()
    if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
        raise SystemExit("use python3 -IB")
    assert not args.selector.is_symlink() and args.selector.name == "a22x-selector"
    assert p.digest(args.selector.read_bytes()) == args.sha256
    command = (["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []) + [str(args.selector)]
    archives = dict(zip((args.first, args.first + 1), args.archives, strict=True))
    if args.previous_selector:
        assert args.first == 8
        assert args.sha256 == "822d9cb40d483ef5cdc08db652f8b38848a4f0c4fe4e5e0b085a6cce46b01c12"
    if 7 in archives:
        deb.check(archives[7], PINS[7], "debian13", owner=OWNER, ofono_native_sha256=release.COMPONENT)
    if 9 in archives:
        newer.verify(archives[9], owner=OWNER)
    release.verify(archives[8], owner=OWNER)
    accepted, refused = [], []
    for boot, package, source, profile in product(archives, archives, ("boot", "package"), PROFILES):
        index = boot if source == "boot" else package
        raw = request(source, profile, index)
        label = f"{boot}/{package}/{source}/{profile}"
        with admitted(archives, args.writer, boot, package, raw) as (root, fd, select, verify):
            if profile == "mm" and (index == 7 or (index == 9 and args.previous_selector)):
                cli.invoke(command, "select", fd, select, fail=True)
                cli.clean(root)
                refused.append(label)
                continue
            with admitted(archives, args.writer, boot, package, raw) as (other, *_):
                expected = p.canonical(cold(other, boot))
                assert cli.invoke(command, "select", fd, select) == expected
                assert cli.fixture.selection(root) == cli.fixture.selection(other)
            receipt = rt.verify_snapshot(root / rt.SELECTED, OWNER, MEDIA, boot_pin=PINS[boot])
            assert p.canonical(receipt) == expected
            assert_selection(root, receipt, source, index, profile)
            before = record(root / "run")
            (root / rt.PACKAGE).rename(root.parent / "removed-package")
            put(root / rt.PREFERENCE, request("boot", "python", boot), 0o600)
            assert cli.invoke(command, "verify", fd, verify) == expected
            assert record(root / "run") == before
            accepted.append(label)
    expected_refusals = 4 if args.first == 7 or args.previous_selector else 0
    assert len(accepted) == 32 - expected_refusals and len(refused) == expected_refusals
    print(json.dumps(dict(result="OFFLINE_PASS", selector=args.sha256, accepted=accepted,
                          refused=refused, physical="NOT_RUN", production_mm_executed=False),
                     sort_keys=True))


if __name__ == "__main__":
    main()
