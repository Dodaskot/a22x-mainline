#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Use the real CLI and inherited descriptors on generated userspace fixtures."""
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch
import argparse
import fcntl
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib

if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
    raise SystemExit("use python3 -IB")
sys.path.insert(0, str(Path(__file__).resolve().parent))
import exec_selector as handoff
import parity as fixture

p, rt, OWNER = fixture.p, fixture.rt, fixture.OWNER


def sha(raw):
    return hashlib.sha256(raw).digest()


def proof(fd, action, flags, boot, preference):
    return handoff.admission(fd, action, flags, bytes.fromhex(boot),
                             sha(preference) if action == "select" else None,
                             *(sha(fixture.MEDIA[k]) for k in p.MEDIA))


@contextmanager
def tree(*, capable=True, choice=None, change=None, refused=False, **profiles):
    with tempfile.TemporaryDirectory(prefix="selector-synthetic-") as temp:
        root = Path(temp)
        boot, package = fixture.fixture(root, capable=capable, **profiles)
        for key, raw in fixture.MEDIA.items():
            fixture.put(root / rt.BOOT / key, raw, 0o600)
        request = (root / rt.DEFAULT).read_bytes() if choice is None else choice(boot, package)
        if choice is not None:
            fixture.put(root / rt.PREFERENCE, request, 0o600)
        flags = int(capable) | (2 if profiles.get("dispatch") else 0) | (4 if profiles.get("mm") else 0)
        if change:
            change(root)
        if not refused:
            # Admit only the reviewed fixture units. No real platform checks or services.
            request = p.read(root, rt.PREFERENCE if (root / rt.PREFERENCE).exists() else rt.DEFAULT,
                             owner=OWNER, limit=1024)
            assert rt.native_layout(root, OWNER) == capable
            if flags & 2:
                rt.kick_layout(root, OWNER)
            if flags & 4:
                rt.mm_ready(root, OWNER)
        fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
        try:
            yield root, fd, proof(fd, "select", flags, boot[0], request), \
                proof(fd, "verify", flags, boot[0], None), boot[0]
        finally:
            os.close(fd)


def invoke(command, action, root_fd, record, *, fail=False, error=None, **options):
    fd = handoff.readonly_record(record, **options)
    try:
        result = subprocess.run([*command, action, str(root_fd), str(fd)], capture_output=True,
                                pass_fds=(root_fd, fd), timeout=30)
    finally:
        os.close(fd)
    if fail:
        assert result.returncode == 73 and not result.stdout, (action, result.returncode)
        assert result.stderr.startswith(b"REFUSED ") and result.stderr.count(b"\n") == 1
        if error is not None:
            assert result.stderr == b"REFUSED " + error + b"\n", result.stderr
        return
    assert result.returncode == 0 and not result.stderr, result.stderr
    return result.stdout


def clean(root):
    assert not (root / rt.SELECTED).exists() and not list((root / "run").glob(".a22x-stage-*"))


def compare(command, *, smoke=False):
    accepted = rejected = 0
    for label, kwargs in fixture.success_cases():
        # Generate both trees. A generic copy would silently break hard links.
        with tree(**kwargs) as (root, fd, select, verify, boot), tree(**kwargs) as reference:
            other = reference[0]
            assert boot == reference[4]
            decision = rt.snapshot(other, OWNER, boot, fixture.MEDIA, rt.choice(other, OWNER))
            expected = p.canonical(decision)
            assert invoke(command, "select", fd, select) == expected, label
            assert fixture.selection(root) == fixture.selection(other), label
            assert rt.verify_snapshot(root / rt.SELECTED, OWNER, fixture.MEDIA, boot_pin=boot) == decision
            assert invoke(command, "verify", fd, verify) == expected
            invoke(command, "select", fd, select, fail=True, error=b"already-selected")
            assert fixture.selection(root) == fixture.selection(other)
            if label in ("mm-package", "package-native", "package"):
                shutil.rmtree(root / rt.PACKAGE)
                fixture.put(root / rt.PREFERENCE, b"changed-next-boot", 0o600)
                assert invoke(command, "verify", fd, verify) == expected
                assert fixture.selection(root) == fixture.selection(other)
                fixture.put(root / rt.SELECTED / "extra", b"unreviewed")
                invoke(command, "verify", fd, verify, fail=True, error=b"snapshot-extra")
            accepted += 1
            if smoke:
                return accepted, rejected
    for label, kwargs in fixture.negative_cases():
        with tree(refused=True, **kwargs) as (root, fd, select, _, _):
            invoke(command, "select", fd, select, fail=True)
            clean(root)
            rejected += 1
    return accepted, rejected


def mutate(raw, index):
    return raw[:index] + bytes((raw[index] ^ 128,)) + raw[index + 1:]


def rejects(command):
    count = 0
    with tree(**fixture.MM_PROFILE, choice=fixture.manager) as (root, fd, select, verify, _):
        def denied(row=select, *, reason=None, **options):
            nonlocal count
            invoke(command, "select", fd, row, fail=True, error=reason, **options)
            clean(root)
            count += 1

        for i in (0, 8, 9, 10, 15, 16, 24, 32, 64, 96, 128):
            denied(mutate(select, i))
        denied(verify)
        denied(select[:-1])
        denied(select + b"\0")
        denied(mode=0o600, reason=b"admission-file")
        denied(writable=True, reason=b"descriptor-access")
        for seal in (fcntl.F_SEAL_WRITE, fcntl.F_SEAL_GROW, fcntl.F_SEAL_SHRINK, fcntl.F_SEAL_SEAL):
            denied(seals=handoff.SEALS ^ seal, reason=b"unsealed-admission")
        for flag, why in ((2, b"wrong-sim2-unit"), (4, b"native-mm-unavailable")):
            denied(select[:9] + bytes((select[9] ^ flag,)) + select[10:], reason=why)
        path = root / rt.PREFERENCE
        before = path.read_bytes()
        fixture.put(path, fixture.update.request("boot", False), 0o600)
        denied(reason=b"choice-changed")
        path.unlink()
        denied(reason=b"choice-changed")
        fixture.put(path, before, 0o600)
        for key in p.MEDIA:
            profile = root / rt.BOOT / key
            fixture.put(profile, b"changed\n", 0o600)
            denied(reason=b"profile-admission")
            fixture.put(profile, fixture.MEDIA[key], 0o644)
            denied()
            profile.chmod(0o600)
        for name in rt.NATIVE_LOCKS:
            path = root / name
            fixture.put(path, b"", 0o600)
            denied(reason=b"ofono-transition-pending")
            path.unlink()
        journal = root / rt.MM_STATE
        journal.mkdir(parents=True, mode=0o700)
        (journal / "pending.").symlink_to("missing")
        denied(reason=b"mm-transition-pending")
        (journal / "pending.").unlink()
        journal.chmod(0o755)
        denied(reason=b"mm-state-mode")
        journal.rmdir()
        journal.symlink_to("missing")
        denied()
        journal.unlink()
        fixture.put(root / rt.SELECTION_LOCK, b"", 0o600)
        with (root / rt.SELECTION_LOCK).open("rb") as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            denied(reason=b"selection-busy")
        result = invoke(command, "select", fd, select)
        assert invoke(command, "verify", fd, verify) == result
        invoke(command, "verify", fd, select, fail=True, error=b"admission-format")
        for flag, why in ((2, b"wrong-sim2-unit"), (4, b"native-mm-unavailable")):
            missing = verify[:9] + bytes((verify[9] ^ flag,)) + verify[10:]
            invoke(command, "verify", fd, missing, fail=True, error=why)
        count += 3
    with tree(**fixture.MM_PROFILE, choice=fixture.native) as (root, fd, select, _, _):
        invoke(command, "select", fd, select[:9] + b"\6" + select[10:], fail=True,
               error=b"native-ofono-unavailable")
        clean(root)
        count += 1
    for args in ((), ("select",), ("verify", "3", "3"), ("select", "0", "4"),
                 ("select", "+3", "4"), ("verify", "03", "4"), ("status", "3", "4"),
                 ("select", "3", "4", "extra"), ("select", "3", "4")):
        result = subprocess.run([*command, *args], capture_output=True, timeout=30)
        assert result.returncode == 73 and not result.stdout and result.stderr.startswith(b"REFUSED ")
        count += 1
    return count


def direct_exec(binary):
    # Fork only in this test to observe the child. The handoff itself calls execve.
    with tree(**fixture.MM_PROFILE, choice=fixture.manager) as (root, fd, select, verify, _):
        image = root / "selector.elf"
        shutil.copyfile(binary, image)
        image.chmod(0o755)
        pin = sha(image.read_bytes())
        try:
            handoff.exec_checked(image, bytes(32), "select", fd, select)
        except ValueError as exc:
            assert str(exc) == "wrong-elf"
        else:
            raise AssertionError("executable admitted with wrong pin")
        clean(root)
        for action, row in (("select", select), ("verify", verify)):
            with tempfile.TemporaryFile() as output:
                pid = os.fork()
                if not pid:
                    try:
                        os.dup2(output.fileno(), 1)
                        handoff.exec_checked(image, pin, action, fd, row)
                    finally:
                        os._exit(120)
                assert os.waitpid(pid, 0) == (pid, 0)
                output.seek(0)
                assert output.read() == (root / rt.SELECTED / "selection.json").read_bytes()


def lost_receipt(command):
    with tree(**fixture.MM_PROFILE, choice=fixture.standard) as (root, fd, select, verify, _):
        record = handoff.readonly_record(select)
        read_end, write_end = os.pipe()
        os.close(read_end)
        try:
            result = subprocess.run([*command, "select", str(fd), str(record)], stdout=write_end,
                                    stderr=subprocess.PIPE, pass_fds=(fd, record), timeout=30)
        finally:
            os.close(write_end)
            os.close(record)
        assert result.returncode == 74 and not result.stderr
        # Publication succeeded before stdout failed. No second select.
        original = fixture.selection(root)
        expected = (root / rt.SELECTED / "selection.json").read_bytes()
        assert invoke(command, "verify", fd, verify) == expected
        assert fixture.selection(root) == original


@patch.object(rt, "MM_GENERATION_SHA256", p.digest(fixture.GENERATION))
def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--sysroot", type=Path, help="QEMU user-mode ARM64")
    parser.add_argument("--smoke", action="store_true")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    command = (["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []) + [str(binary)]
    project = Path(__file__).resolve().parents[1]
    package = tomllib.loads((project / "Cargo.toml").read_text())["package"]
    locked = tomllib.loads((project / "Cargo.lock").read_text())["package"]
    assert package["name"] == "a22x-selector"
    assert [row["version"] for row in locked if row["name"] == package["name"]] == [package["version"]]
    expected = f"a22x-selector {package['version']}\n".encode("ascii")
    assert subprocess.check_output([*command, "--version"], timeout=30) == expected
    assert b"ROOT_FD ADMISSION_FD" in subprocess.check_output([*command, "--help"], timeout=30)
    accepted, refused = compare(command, smoke=args.smoke)
    additional = 0 if args.smoke else rejects(command)
    if not args.smoke:
        lost_receipt(command)
    if not args.sysroot:
        direct_exec(binary)
    print(json.dumps({"result": "OFFLINE_PASS", "synthetic": True,
                      "elf": p.digest(binary.read_bytes()), "admitted": accepted, "refused": refused,
                      "handoff_refused": additional, "direct_exec": not args.sysroot,
                      "smoke": args.smoke, "lost_receipt_verified": not args.smoke,
                      "physical": "NOT_RUN"}, sort_keys=True))


if __name__ == "__main__":
    main()
