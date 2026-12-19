#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Compare the standalone CLI and Python on three independent MM versions."""
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch
import argparse
import json
import os
import sys
import tempfile

if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
    raise SystemExit("use python3 -IB")
sys.path.insert(0, str(Path(__file__).resolve().parent))
import standalone as cli

f = cli.fixture
p, rt, OWNER = f.p, f.rt, f.OWNER
WRITER = f.synthetic_elf("inert legacy helper")


@contextmanager
def trial(version=p.MM_INBOX, *, source="package", explicit=True, profile=True, value=True,
          data=False, data_value=True, withdrawn=False):
    with tempfile.TemporaryDirectory(prefix="inbox-exec-") as temp:
        root = Path(temp)
        boot, package = f.fixture(root, capable=True, **f.MM_PROFILE)
        for key, raw in f.MEDIA.items():
            f.put(root / rt.BOOT / key, raw, 0o600)
        if profile:
            for name in (rt.MM_UNIT, rt.STORE_PATH):
                src = f.PORTABLE / "profiles/mm-inbox-v2" / Path(name).name
                f.put(root / name, src.read_bytes())
            f.put(root / rt.WRITER_PATH, WRITER, 0o755)
        rt.mm_ready(root, OWNER, inbox=profile)
        location = root / (rt.PACKAGE if source == "package" else rt.BOOT)
        descriptor = p.mm_descriptor((location / p.MM_BINARY).read_bytes(),
                                     "3"*40, "4"*64, version=version)
        if withdrawn:
            descriptor = p.canonical({**p.decode(descriptor), "source_commit": p.REVOKED_DATA_SOURCE})
        f.put(location / p.MM_DESCRIPTOR, descriptor)
        extra = {} if source == "boot" else {"pin": package[0], "fallback": "refuse"}
        request = p.decode(f.update.request(source, False, mm_native_sha256=p.digest(descriptor), **extra))
        if explicit:
            request["mm_inbox_native"] = value
        if data:
            request["mm_data_native"] = data_value
        raw = p.canonical(request)
        f.put(root / rt.PREFERENCE, raw, 0o600)
        flags = 15 if profile else 7
        fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
        try:
            yield (root, fd, cli.proof(fd, "select", flags, boot[0], raw),
                   cli.proof(fd, "verify", flags, boot[0], None), boot[0])
        finally:
            os.close(fd)


def python(root, pin):
    return rt.snapshot(root, OWNER, pin, f.MEDIA, rt.choice(root, OWNER), check_store=lambda: None)


def refuse(command, spec, change=lambda root: None):
    with trial(**spec) as (root, fd, select, _, pin):
        change(root)
        try:
            python(root, pin)
        except p.Refused:
            pass
        else:
            raise AssertionError("Python accepted an invalid provider")
        cli.invoke(command, "select", fd, select, fail=True)
        cli.clean(root)


@patch.object(rt, "MM_GENERATION_SHA256", p.digest(f.GENERATION))
@patch.object(rt, "WRITER_SHA256", p.digest(WRITER))
def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--sysroot", type=Path)
    args = parser.parse_args()
    command = (["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []) + [str(args.binary)]
    accepted = wrong = tampered = 0
    for version in (p.MM_VERSION, p.MM_AUDIO, p.MM_INBOX):
        for source in ("boot", "package"):
            for explicit in (False, True):
                for profile in (False, True):
                    spec = dict(version=version, source=source, explicit=explicit, profile=profile)
                    if (version == p.MM_INBOX) != explicit or explicit != profile:
                        refuse(command, spec)
                        wrong += 1
                        continue
                    with trial(**spec) as (root, fd, select, verify, pin), trial(**spec) as other:
                        expected = p.canonical(python(other[0], pin))
                        assert cli.invoke(command, "select", fd, select) == expected
                        assert cli.invoke(command, "verify", fd, verify) == expected
                        assert f.selection(root) == f.selection(other[0])
                        decision = rt.verify_snapshot(root / rt.SELECTED, OWNER, f.MEDIA, boot_pin=pin)
                        assert p.canonical(decision) == expected
                        accepted += 1
                        if explicit:
                            marker = root / rt.SELECTED / rt.INBOX_MARKER
                            assert marker.read_bytes() == b"1\n"
                            for raw, mode in ((b"1", 0o644), (b"1\n", 0o600), (b"0\n", 0o644)):
                                f.put(marker, raw, mode)
                                cli.invoke(command, "verify", fd, verify, fail=True)
                                tampered += 1
                            marker.unlink()
                            cli.invoke(command, "verify", fd, verify, fail=True)
                            tampered += 1
                        else:
                            f.put(root / rt.SELECTED / rt.INBOX_MARKER, b"1\n")
                            cli.invoke(command, "verify", fd, verify, fail=True)
                            tampered += 1
    for value in (False, 1, None, "true"):
        refuse(command, dict(value=value))
        wrong += 1
    for item in (*rt.STORE_LOCKS, rt.MM_STATE + "/inbox.v1/pending.inbox",
                 rt.MM_STATE + "/inbox.v1/unknown"):
        for symbolic in (False, True):
            def blocked(root):
                target = root / item
                target.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
                if item.startswith(rt.MM_STATE):
                    (root / rt.MM_STATE).chmod(0o700)
                if symbolic:
                    target.symlink_to("absent")
                else:
                    f.put(target, b"", 0o000)
            refuse(command, {}, blocked)
            wrong += 1
    print(json.dumps(dict(result="OFFLINE_PASS", elf=p.digest(args.binary.read_bytes()),
                          admitted=accepted, refused=wrong, tampered=tampered,
                          synthetic=True, physical="NOT_RUN"), sort_keys=True))


if __name__ == "__main__":
    main()
