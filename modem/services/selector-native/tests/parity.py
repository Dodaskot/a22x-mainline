#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Python and Linux Rust selection parity, generated synthetic bytes only."""
from pathlib import Path
import argparse
import fcntl
import json
import os
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
from unittest.mock import patch

HERE = Path(__file__).resolve().parents[1]
PORTABLE = HERE.parent / "portable"
sys.path.insert(0, str(PORTABLE))
import payload as p
import runtime as rt
import runtime_update as update
import ofono_native_deb as adapter

OWNER = os.geteuid()
MEDIA = dict(zip(p.MEDIA, (b"synthetic first\n", b"synthetic second\n"), strict=True))
MARKER = ".a22x-selector-fixture"
GENERATION = b"synthetic opaque reader, never executed\n"


def put(file, raw, mode=0o644):
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_bytes(raw)
    file.chmod(mode)


def synthetic_elf(tag):
    data = bytearray(64)
    data[:7] = b"\x7fELF\x02\x01\x01"
    struct.pack_into("<HHIQ", data, 16, 3, 183, 1, 0x1000)
    return bytes(data) + tag.encode()


def provider(dest, version, schema):
    binaries = p.ELF_V2 if schema == p.SCHEMA_V2 else (p.BRIDGE, p.SIM)
    for key in p.inventory(schema):
        tag = f"synthetic {version} {key}\n"
        put(dest / key, synthetic_elf(tag) if key in binaries else tag.encode(), p.mode(key))
    runtime = p.assemble(dest, version, owner=OWNER, schema=schema)
    put(dest / p.MANIFEST, runtime.manifest)
    elf = synthetic_elf("synthetic adapter " + version)
    component = p.decode(adapter.component(elf))
    component.update(source_commit="a"*40, cargo_lock_sha256="b"*64)
    descriptor = p.canonical(component)
    put(dest / p.NATIVE_BINARY, elf, p.mode(p.NATIVE_BINARY))
    put(dest / p.NATIVE_MANIFEST, descriptor)
    return p.digest(runtime.manifest), p.digest(descriptor)


def fixture(root, *, capable, boot_schema=p.SCHEMA, package_schema=p.SCHEMA, dispatch=False,
            mm=False):
    marker = b"synthetic-selector-v1-reviewed-units\n" if capable else b"synthetic-selector-v1\n"
    if dispatch:
        marker = marker.replace(b"-v1", b"-v2")
        raw = (PORTABLE / "units" / Path(rt.KICK_UNIT).name).read_bytes()
        assert p.digest(raw) == rt.KICK_UNIT_SHA256
        put(root / rt.KICK_UNIT, raw)
    put(root / MARKER, marker, 0o600)
    if capable:
        put(root / rt.NATIVE_READY, (PORTABLE / "ofono_ready.py").read_bytes())
        for unit, pin in rt.NATIVE_UNITS.items():
            name = unit + ".in" if unit == rt.NATIVE_UNIT else unit
            raw = (PORTABLE / "units" / name).read_bytes()
            assert p.digest(raw) == pin
            put(root / "run/systemd/system" / unit, raw)
    base = provider(root / rt.BOOT, "0.1.0-fixture", boot_schema)
    package = provider(root / rt.PACKAGE, "0.1.1+fixture", package_schema)
    if mm:
        assert capable and dispatch
        put(root / MARKER, b"synthetic-selector-mm-v2\n", 0o600)
        put(root / rt.MM_UNIT, (PORTABLE / "profiles/mm-v2" / rt.DAEMON_UNIT).read_bytes())
        put(root / (rt.MM_UNIT + ".d") / rt.CONDITION,
            b"[Service]\nExecCondition=/bin/sh /run/a22x/libexec/a22x-layout %n\n")
        put(root / rt.MM_GENERATION, GENERATION)
        put(root / rt.MM_DISPATCH, (PORTABLE / "mm_dispatch.py").read_bytes())
        def extra(folder):
            raw = synthetic_elf("synthetic manager " + folder)
            descriptor = p.mm_descriptor(raw, "3"*40, "4"*64)
            put(root / folder / p.MM_BINARY, raw, 0o755)
            put(root / folder / p.MM_DESCRIPTOR, descriptor)
            return (p.digest(descriptor),)
        base += extra(rt.BOOT)
        package += extra(rt.PACKAGE)
    put(root / rt.DEFAULT, update.request("boot", True))
    return base, package


def tree(root):
    result = {}
    for entry in sorted(root.rglob("*")):
        relative = entry.relative_to(root).as_posix()
        mode = stat.S_IMODE(entry.lstat().st_mode)
        assert not entry.is_symlink()
        result[relative] = (mode, entry.read_bytes() if entry.is_file() else None)
    return result


def selection(root):
    return tree(root / rt.SELECTED), (root / rt.SELECTION_LOCK).read_bytes()


def invoke(command, action, root, boot, *, success):
    result = subprocess.run([*command, action, str(root), boot], capture_output=True, timeout=30)
    if success:
        assert result.returncode == 0 and not result.stderr, result.stderr
        return result.stdout
    assert result.returncode == 1 and not result.stdout and result.stderr.startswith(b"REFUSED "), result
    return result.stderr


@patch.object(rt, "MM_GENERATION_SHA256", p.digest(GENERATION))
def compare(command, root, *, capable=True, choice=None, change=None, refused=False, **profiles):
    base, package = fixture(root, capable=capable, **profiles)
    if choice is not None:
        put(root / rt.PREFERENCE, choice(base, package), 0o600)
    other = root.parent / "rust"
    shutil.copytree(root, other)
    if change:
        change(root)
        change(other)
    if refused:
        try:
            rt.snapshot(root, OWNER, base[0], MEDIA, rt.choice(root, OWNER))
        except (p.Refused, OSError):
            pass
        else:
            raise AssertionError("Python accepted an invalid fixture")
        invoke(command, "select", other, base[0], success=False)
        assert not (other / rt.SELECTED).exists()
        assert not list((other / "run").glob(".a22x-stage-*"))
        return
    decision = rt.snapshot(root, OWNER, base[0], MEDIA, rt.choice(root, OWNER))
    expected = p.canonical(decision)
    assert invoke(command, "select", other, base[0], success=True) == expected
    assert selection(root) == selection(other)
    assert rt.verify_snapshot(other / rt.SELECTED, OWNER, MEDIA, boot_pin=base[0]) == decision
    for target in (root, other):
        assert invoke(command, "verify", target, base[0], success=True) == expected
    before = selection(other)
    invoke(command, "select", other, base[0], success=False)
    assert selection(other) == before
    return other, base[0], decision


def standard(base, package):
    return update.request("package", True, pin=package[0], fallback="refuse")


def native(base, package):
    return update.request("package", True, pin=package[0], fallback="refuse",
                          ofono_native_sha256=package[1])


def fallback(base, package):
    return update.request("package", False, pin=package[0], fallback="boot")


def manager(base, package):
    return update.request("package", False, pin=package[0], fallback="refuse",
                          mm_native_sha256=package[2])


def pending(root):
    put(root / MARKER, b"synthetic-selector-mm-pending\n", 0o600)
    put(root / rt.MM_STATE / "pending.empty", b"", 0o600)
    (root / rt.MM_STATE).chmod(0o700)


MM_PROFILE = dict(mm=True, dispatch=True, boot_schema=p.SCHEMA_V2, package_schema=p.SCHEMA_V2)


def fallback_change(root, key, value):
    path = root / rt.PACKAGE / p.MANIFEST
    raw = p.canonical({**p.decode(path.read_bytes()), key: value})
    put(path, raw)
    put(root / rt.PREFERENCE, update.request("package", False, pin=p.digest(raw), fallback="boot"), 0o600)


def link(root, key, symbolic):
    item = root / key
    moved = item.rename(root / "retained")
    if symbolic:
        item.symlink_to(moved)
    else:
        os.link(moved, item)


def success_cases():
    yield "mm-boot", dict(**MM_PROFILE, choice=lambda b, k: update.request(
        "boot", False, mm_native_sha256=b[2]))
    yield "mm-package", dict(**MM_PROFILE, choice=manager)
    yield "mm-inactive", dict(**MM_PROFILE, choice=standard)
    yield "mm-ofono-only", dict(**MM_PROFILE, choice=native)
    yield "default", {}
    yield "package", dict(choice=standard)
    yield "legacy-package", dict(choice=standard, capable=False)
    yield "legacy-default", dict(capable=False)
    yield "package-native", dict(choice=native)
    for boot in (p.SCHEMA, p.SCHEMA_V2):
        for package in (p.SCHEMA, p.SCHEMA_V2):
            profile = dict(boot_schema=boot, package_schema=package, dispatch=True)
            for label, choice in (("default", None), ("standard", standard), ("native", native)):
                yield f"{label}-{boot[-1]}{package[-1]}", dict(**profile, choice=choice)
    yield "v2-no-ofono-unit", dict(package_schema=p.SCHEMA_V2, dispatch=True,
                                   choice=standard, capable=False)
    yield "v2-fallback-invalid-voice", dict(package_schema=p.SCHEMA_V2, dispatch=True,
        choice=fallback, change=lambda r: put(r / rt.PACKAGE / p.VOICE, b"wrong"))
    yield "boot-native-clean", dict(
        change=lambda r: (shutil.rmtree(r / rt.PACKAGE),
                          put(r / rt.DEFAULT, update.request("boot", True,
                              ofono_native_sha256=p.digest((r / rt.BOOT / p.NATIVE_MANIFEST).read_bytes())))))
    yield "boot-native-explicit", dict(choice=lambda b, k: update.request(
        "boot", True, ofono_native_sha256=b[1]))
    yield "boot-off", dict(choice=lambda b, k: update.request("boot", False))
    yield "package-off-fallback", dict(choice=fallback)
    yield "pretty", dict(choice=lambda b, k: json.dumps(p.decode(standard(b, k)), indent=2).encode())
    yield "escaped", dict(choice=lambda b, k: b'{"mode":"standalone","ofono":false,"sourc\\u0065":"boot"}')
    for title, change in (
        ("missing", lambda r: shutil.rmtree(r / rt.PACKAGE)),
        ("provider-link", lambda r: link(r, rt.PACKAGE, True)),
        ("ancestor-link", lambda r: link(r, "usr/lib", True)),
        ("provider-file", lambda r: (shutil.rmtree(r / rt.PACKAGE), put(r / rt.PACKAGE, b"wrong"))),
        ("provider-mode", lambda r: (r / rt.PACKAGE).chmod(0o777)),
        ("file-parent-link", lambda r: link(r, rt.PACKAGE + "/lib", True)),
        ("manifest-link", lambda r: link(r, rt.PACKAGE + "/" + p.MANIFEST, True)),
        ("digest", lambda r: put(r / rt.PACKAGE / p.MANIFEST, b"{}")),
        ("file", lambda r: (r / rt.PACKAGE / p.SIM).unlink()),
        ("bridge", lambda r: put(r / rt.PACKAGE / p.BRIDGE, b"wrong")),
        ("mode", lambda r: (r / rt.PACKAGE / p.DAEMON).chmod(0o666)),
        ("alias", lambda r: link(r, Path(rt.PACKAGE) / p.SIM, False)),
        ("empty", lambda r: put(r / rt.PACKAGE / p.SIM, b"")),
        ("mismatch", lambda r: put(r / rt.PACKAGE / p.SIM, b"changed")),
        ("schema", lambda r: fallback_change(r, "schema", "unexpected")),
        ("requires", lambda r: fallback_change(r, "requires", {})),
        ("version", lambda r: fallback_change(r, "version", "bad/version")),
    ):
        yield "fallback-" + title, dict(choice=fallback, change=change)


def negative_cases():
    for label, field in (
        ("mm-and-ofono", {"ofono": True}),
        ("mm-wrong-pin", {"mm_native_sha256": "f" * 64}),
        ("mm-upper-pin", {"mm_native_sha256": "D" * 64}),
        ("mm-fallback", {"fallback": "boot"}),
        ("mm-ofono-pin", {"ofono_native_sha256": "a" * 64}),
    ):
        yield label, dict(**MM_PROFILE, choice=lambda b, k, f=field:
                           p.canonical({**p.decode(manager(b, k)), **f}))
    yield "mm-v1", dict(**{**MM_PROFILE, "package_schema": p.SCHEMA}, choice=manager)
    yield "mm-old-dispatcher", dict(dispatch=True, package_schema=p.SCHEMA_V2,
        choice=lambda b, k: update.request("package", False, pin=k[0], fallback="refuse",
                                           mm_native_sha256="b" * 64))
    for label, change in (
        ("mm-pending-empty", pending),
        ("mm-extra", lambda r: put(r / rt.PACKAGE / Path(p.MM_BINARY).parent / "extra", b"x")),
        ("mm-bad-mode", lambda r: (r / rt.PACKAGE / p.MM_BINARY).chmod(0o644)),
        ("mm-bad-component", lambda r: put(r / rt.PACKAGE / p.MM_DESCRIPTOR, b"{}")),
        ("mm-bad-elf", lambda r: put(r / rt.PACKAGE / p.MM_BINARY, b"bad", 0o755)),
        ("mm-alias", lambda r: link(r, Path(rt.PACKAGE) / p.MM_BINARY, False)),
    ):
        yield label, dict(**MM_PROFILE, choice=manager, change=change)
    yield "mm-pending-python", dict(**MM_PROFILE, choice=standard, change=pending)
    yield "v2-missing-unit", dict(package_schema=p.SCHEMA_V2, choice=standard)
    yield "v2-boot-missing-unit", dict(boot_schema=p.SCHEMA_V2)
    for name in p.ELF_V2:
        yield "v2-invalid-" + Path(name).name, dict(package_schema=p.SCHEMA_V2,
            choice=standard, dispatch=True, change=lambda r, key=name: put(r / rt.PACKAGE / key, b"wrong"))
    for title, raw in (
        ("empty", b""),
        ("null", b"null"),
        ("empty-object", b"{}"),
        ("truncated", b'{"mode":"standalone"'),
        ("duplicate", b'{"mode":"standalone","source":"boot","ofono":true,"ofono":false}'),
        ("nul", update.request("boot", True) + b"\0"),
        ("trailing", update.request("boot", True) + b"{}"),
        ("oversize", update.request("boot", True) + b" "*1024),
        ("invalid-utf8", b"\xff"),
    ):
        yield "preference-" + title, dict(choice=lambda b, k, raw=raw: raw)
    for title, values in (
        ("mode", {"mode": "stock"}),
        ("source", {"source": "other"}),
        ("extra", {"unexpected": True}),
        ("numeric", {"ofono": 1}),
        ("native-flag", {"ofono": "native"}),
        ("disabled", {"ofono": False}),
        ("native-missing", {"ofono_native_sha256": None}),
        ("native-invalid", {"ofono_native_sha256": "short"}),
        ("native-unknown", {"ofono_native_sha256": "0"*64}),
        ("native-fallback", {"fallback": "boot"}),
        ("wrong-pin", {"manifest_sha256": "a"*64}),
        ("upper-pin", {"manifest_sha256": "F"*64}),
        ("missing-pin", {"manifest_sha256": None}),
        ("bad-policy", {"fallback": "other"}),
    ):
        yield title, dict(choice=lambda b, k, values=values: p.canonical({**p.decode(native(b, k)), **values}))
    yield "wrong-source", dict(choice=lambda b, k: update.request(
        "package", True, pin=k[0], fallback="refuse", ofono_native_sha256=b[1]))
    yield "old-wrapper", dict(capable=False, choice=native)
    for title, change in (
        ("bad-boot", lambda r: put(r / rt.BOOT / p.SIM, b"wrong")),
        ("boot-gone", lambda r: shutil.rmtree(r / rt.BOOT)),
        ("readonly-preference-link", lambda r: link(r, rt.PREFERENCE, True)),
        ("preference-hardlink", lambda r: link(r, rt.PREFERENCE, False)),
        ("provider-link", lambda r: link(r, rt.PACKAGE, True)),
        ("provider-mode", lambda r: (r / rt.PACKAGE).chmod(0o775)),
        ("selected-symlink", lambda r: (r / rt.SELECTED).symlink_to(r / "not-present")),
        ("lock-mode", lambda r: put(r / rt.SELECTION_LOCK, b"test", 0o644)),
        ("bad-elf", lambda r: put(r / rt.PACKAGE / p.NATIVE_BINARY, b"bad", 0o755)),
        ("bad-component", lambda r: put(r / rt.PACKAGE / p.NATIVE_MANIFEST, b"{}")),
        ("wrong-mode", lambda r: (r / rt.PACKAGE / p.NATIVE_BINARY).chmod(0o644)),
        ("extra-link", lambda r: link(r, Path(rt.PACKAGE) / p.NATIVE_BINARY, True)),
        ("manifest-link", lambda r: link(r, Path(rt.PACKAGE) / p.MANIFEST, True)),
        ("sim-link", lambda r: link(r, Path(rt.PACKAGE) / p.SIM, False)),
        ("oversize-file", lambda r: put(r / rt.PACKAGE / p.SIM, b"X"*(p.MAX_FILE + 1))),
    ):
        yield title, dict(choice=native, change=change)


def verify_tamper(command, root, schema, *, mm=False):
    profile = (dict(**MM_PROFILE, choice=manager) if mm else
               dict(choice=native, package_schema=schema, dispatch=True))
    selected, boot, decision = compare(command, root, **profile)
    assert selected is not None
    original = selection(selected)
    shutil.rmtree(selected / rt.PACKAGE)
    put(selected / rt.PREFERENCE, update.request("boot", False), 0o600)
    assert invoke(command, "verify", selected, boot, success=True) == p.canonical(decision)
    folder = selected / rt.SELECTED
    def both_reject():
        try:
            rt.verify_snapshot(folder, OWNER, MEDIA, boot_pin=boot)
        except (p.Refused, OSError):
            pass
        else:
            raise AssertionError("snapshot tamper accepted by Python")
        invoke(command, "verify", selected, boot, success=False)
    tested = 0
    for name in sorted(original[0]):
        path = folder / name
        if not path.is_file():
            continue
        raw = path.read_bytes()
        path.write_bytes(bytes([raw[0] ^ 1]) + raw[1:])
        both_reject()
        path.write_bytes(raw)
        tested += 1
    component = (p.MM_BINARY, p.MM_DESCRIPTOR, rt.MM_MARKER) if mm else (
        p.NATIVE_BINARY, p.NATIVE_MANIFEST, "ofono.native")
    for name in (p.SIM, *component, p.MEDIA[0]):
        path = folder / name
        mode = stat.S_IMODE(path.stat().st_mode)
        path.chmod(0o644 if mode != 0o644 else 0o755)
        both_reject()
        path.chmod(mode)
        tested += 1
    put(folder / "extra", b"x")
    both_reject()
    (folder / "extra").unlink()
    stamp = selected / rt.SELECTION_LOCK
    stamp.write_bytes(b"0"*64)
    both_reject()
    stamp.write_bytes(original[1])
    assert selection(selected) == original
    assert invoke(command, "verify", selected, boot, success=True) == p.canonical(decision)
    return tested + 2


def shared_lock(command, root):
    base, _ = fixture(root, capable=False)
    path = root / rt.SELECTION_LOCK
    put(path, b"", 0o600)
    with path.open("r+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert invoke(command, "select", root, base[0], success=False) == b"REFUSED selection-busy\n"
        assert not (root / rt.SELECTED).exists() and not path.read_bytes()
    actual = invoke(command, "select", root, base[0], success=True)
    assert p.decode(actual)["source"] == "boot"
    assert p.decode(actual) == rt.verify_snapshot(root / rt.SELECTED, OWNER, MEDIA, boot_pin=base[0])


def late_pending(command, root):
    base, package = fixture(root, capable=True, **MM_PROFILE)
    put(root / MARKER, b"synthetic-selector-mm-pending-late\n", 0o600)
    put(root / rt.PREFERENCE, manager(base, package), 0o600)
    assert invoke(command, "select", root, base[0], success=False) == b"REFUSED mm-transition-pending\n"
    assert not (root / rt.SELECTED).exists()
    assert not list((root / "run").glob(".a22x-stage-*"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--qemu", type=Path, help="Debian ARM64 sysroot for qemu-aarch64")
    args = parser.parse_args()
    if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
        raise SystemExit("use python3 -IB")
    assert (HERE / "src/inventory.txt").read_text().splitlines() == sorted(p.FILES)
    assert (HERE / "src/requires.json").read_bytes() == p.canonical(p.REQUIRES)
    assert (HERE / "src/inventory-v2.txt").read_text().splitlines() == sorted(p.FILES_V2)
    assert (HERE / "src/requires-v2.json").read_bytes() == p.canonical(p.REQUIRES_V2)
    assert (HERE / "src/elf-v2.txt").read_text().splitlines() == sorted(p.ELF_V2)
    cmd = ["qemu-aarch64", "-L", str(args.qemu)] if args.qemu else []
    cmd.append(str(args.binary.resolve(strict=True)))
    assert subprocess.check_output([*cmd, "--version"], timeout=30) == b"selector-fixture 0.1.0\n"
    totals = {}
    for kind, cases in (("accepted", success_cases()), ("refused", negative_cases())):
        labels = []
        for label, kwargs in cases:
            with tempfile.TemporaryDirectory() as work:
                try:
                    compare(cmd, Path(work) / "python", refused=kind == "refused", **kwargs)
                except BaseException:
                    print("FAILED", kind, label, flush=True)
                    raise
                labels.append(label)
        print(kind, len(labels), *labels, flush=True)
        totals[kind] = len(labels)
    for schema in (p.SCHEMA, p.SCHEMA_V2):
        with tempfile.TemporaryDirectory() as work:
            totals["tamper_" + schema[-2:]] = verify_tamper(cmd, Path(work) / "python", schema)
    with tempfile.TemporaryDirectory() as work:
        totals["tamper_mm"] = verify_tamper(cmd, Path(work) / "python", p.SCHEMA_V2, mm=True)
    with tempfile.TemporaryDirectory() as work:
        shared_lock(cmd, Path(work) / "rust")
    with tempfile.TemporaryDirectory() as work:
        late_pending(cmd, Path(work) / "rust")
    print(json.dumps(dict(**totals, result="OFFLINE_PASS", shared_lock=True, late_pending=True,
                          physical="NOT_RUN",
                          architecture="arm64" if args.qemu else "host", binary=p.digest(args.binary.read_bytes())),
                     sort_keys=True))


if __name__ == "__main__":
    main()
