# SPDX-License-Identifier: GPL-2.0-or-later
"""Synthetic schema transitions. No service, manager, helper or radio is run."""
from contextlib import contextmanager
from pathlib import Path
import stat
import struct
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import next_boot as nb
from test_debian_update import (OWNER, deb, enrollment, lifecycle, p, put, record, rt, update)
from test_integrated_deb import add_component, provide_units
from test_debian_update import package_directories

MEDIA = {name: b"synthetic" for name in p.MEDIA}
VERSION = "0.3.0+synthetic"
UNIT = HERE.parent / "units/a22x-sim2-kick.service"


def elf(name):
    return b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + struct.pack(
        "<HHIQ", 3, 183, 1, 987) + bytes(32) + name.encode()


def make(folder, schema, version=VERSION):
    for name in p.inventory(schema):
        raw = elf(name) if name in p.ELF_V2 and (schema == p.SCHEMA_V2 or name == p.BRIDGE) else (
            "# synthetic " + name).encode()
        put(folder / name, raw, p.mode(name))
    image = p.assemble(folder, version, owner=OWNER, lint=True, schema=schema)
    put(folder / p.MANIFEST, image.manifest)
    return p.digest(image.manifest)


def deploy(root):
    put(root / rt.KICK_UNIT, UNIT.read_bytes())
    put(root / rt.BOOT / "libexec/a22x-runtime.py", Path(rt.__file__).read_bytes())
    put(root / rt.BOOT / "libexec/payload.py", Path(p.__file__).read_bytes())


@contextmanager
def pair(*, boot=p.SCHEMA, package=p.SCHEMA_V2, units=True):
    with lifecycle() as (root, fd):
        first = make(root / rt.BOOT, boot, "0.2.1")
        second = make(root / rt.PACKAGE, package)
        put(root / rt.DEFAULT, update.request("boot", True))
        if units:
            deploy(root)
        for name in ("lock-frontend", "lock"):
            put(root / "var/lib/dpkg" / name, b"", 0o640)
        put(root / "var/lib/dpkg/status",
            f"Package: {deb.NAME}\nStatus: install ok installed\nArchitecture: arm64\n"
            f"Version: {deb.version(VERSION, 'debian13')}\n\n".encode())
        yield root, fd, first, second


class Schemas(unittest.TestCase):
    def test_runtime_libc_minimum(self):
        for value in ("glibc 2.39", "glibc 2.41", "glibc 2.100", "glibc 3.0"):
            p.validate_libc(value)
        for value in ("glibc 2.38", "glibc 2.4", "musl 2.41", "glibc 2.39+", None, 2.39):
            with self.subTest(libc=value), self.assertRaisesRegex(p.Refused, "wrong-glibc"):
                p.validate_libc(value)
        self.assertNotIn("glibc_min", p.REQUIRES)
        self.assertEqual(p.REQUIRES_V2["glibc_min"], "2.39")
        self.assertIn("libc6 (>= 2.39)", deb.V2_DEPENDENCIES)

    def test_inventory(self):
        self.assertEqual(len(set(p.FILES)), 35)
        self.assertEqual(len(set(p.FILES_V2)), 34)
        self.assertEqual(set(p.FILES) - set(p.FILES_V2),
                         {*p.V2_REPLACEMENTS, "lib/a22x-modem/d16_route.py"})
        self.assertEqual(set(p.FILES_V2) - set(p.FILES), set(p.V2_REPLACEMENTS.values()))
        self.assertEqual(len(p.ELF_V2), 7)
        for path in p.ELF_V2:
            self.assertIn(path, p.FILES_V2)
            self.assertEqual(p.mode(path), 0o755)
        for name in ("", None, [], {}, "v2", "a22x-userspace-v3"):
            with self.subTest(schema=name), self.assertRaises(p.Refused):
                p.inventory(name)

    def test_manifest_and_all_elf_entries(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            pin = make(folder, p.SCHEMA_V2)
            self.assertEqual(p.verify(folder, pin, owner=OWNER).schema, p.SCHEMA_V2)
            for name in p.ELF_V2:
                target = folder / name
                old = target.read_bytes()
                put(target, b"#!/usr/bin/python3\n", 0o755)
                with self.subTest(name=name), self.assertRaises(p.Refused):
                    p.assemble(folder, VERSION, owner=OWNER, schema=p.SCHEMA_V2)
                put(target, old, 0o755)
            manifest = p.decode((folder / p.MANIFEST).read_bytes())
            for delta in ({"schema": p.SCHEMA}, {"requires": p.REQUIRES},
                          {"files": {**manifest["files"], "extra": p.record(b"test")}}):
                raw = p.canonical({**manifest, **delta})
                put(folder / p.MANIFEST, raw)
                with self.assertRaises(p.Refused):
                    p.verify(folder, p.digest(raw), owner=OWNER)

    def test_immutable_entrypoint_cross_product(self):
        for first in (p.SCHEMA, p.SCHEMA_V2):
            for second in (p.SCHEMA, p.SCHEMA_V2):
                for source in ("boot", "package"):
                    with self.subTest(boot=first, package=second, source=source), pair(
                            boot=first, package=second) as (root, _, base, pin):
                        opts = rt.Choice(source, False, pin if source == "package" else None)
                        chosen = first if source == "boot" else second
                        checked = []
                        result = rt.snapshot(root, OWNER, base, MEDIA, opts, check_v2=checked.append)
                        self.assertEqual(rt.verify_snapshot(root / rt.SELECTED, OWNER, MEDIA,
                                                           boot_pin=base), result)
                        self.assertEqual(result.get("userspace_schema", p.SCHEMA), chosen)
                        self.assertEqual("userspace_schema" in result, chosen == p.SCHEMA_V2)
                        self.assertEqual(checked, [root] if chosen == p.SCHEMA_V2 else [])
                        script = "/" + rt.SELECTED + "/" + p.KICK
                        argv = [script] if chosen == p.SCHEMA_V2 else ["/usr/bin/python3", "-IB",
                                                                    script + ".py"]
                        self.assertEqual(rt.sim2_command(root, OWNER), argv)
                        put(root / rt.PACKAGE / p.KICK, b"next version", 0o755)
                        put(root / rt.PREFERENCE, update.request("boot", True), 0o600)
                        self.assertEqual(rt.sim2_command(root, OWNER), argv)

    def test_unit_required_for_v2_before_publish(self):
        for wrong in (False, True):
            with pair(units=False) as (root, _, base, pin):
                if wrong:
                    put(root / rt.KICK_UNIT, b"unreviewed unit")
                with self.assertRaises(p.Refused):
                    rt.snapshot(root, OWNER, base, MEDIA, rt.Choice("package", False, pin))
                self.assertFalse((root / rt.SELECTED).exists())

    def test_never_dispatch_mutated_helper_or_alternate_path(self):
        for schema in (p.SCHEMA, p.SCHEMA_V2):
            for issue in ("receipt", "unit", "manifest", "helper", "both", "mode", "schema"):
                with self.subTest(schema=schema, issue=issue), pair(package=schema) as env:
                    root, _, base, pin = env
                    rt.snapshot(root, OWNER, base, MEDIA, rt.Choice("package", False, pin))
                    selected = root / rt.SELECTED
                    expected = selected / (p.KICK if schema == p.SCHEMA_V2 else p.KICK + ".py")
                    alternate = selected / (p.KICK + ".py" if schema == p.SCHEMA_V2 else p.KICK)
                    if issue == "mode":
                        expected.chmod(0o600)
                    elif issue == "schema":
                        status = p.decode((selected / "selection.json").read_bytes())
                        status["userspace_schema"] = p.SCHEMA
                        raw = p.canonical(status)
                        put(selected / "selection.json", raw)
                        put(root / rt.SELECTION_LOCK, p.digest(raw).encode(), 0o600)
                        with self.assertRaises(p.Refused):
                            rt.verify_snapshot(selected, OWNER, MEDIA, boot_pin=base)
                    else:
                        target = {"receipt": selected / "selection.json", "manifest": selected / p.MANIFEST,
                                  "unit": root / rt.KICK_UNIT, "helper": expected, "both": alternate}[issue]
                        put(target, b"changed", 0o755)
                    before = record(root)
                    with self.assertRaises(p.Refused):
                        rt.sim2_command(root, OWNER)
                    self.assertEqual(before, record(root))

    def test_explicit_native_keeps_same_origin(self):
        with pair() as (root, _, base, pin):
            provide_units(root)
            native = add_component(root / rt.PACKAGE, elf("adapter"))
            chosen = rt.Choice("package", True, pin, False, native)
            status = rt.snapshot(root, OWNER, base, MEDIA, chosen)
            self.assertEqual(status["userspace_schema"], p.SCHEMA_V2)
            self.assertEqual(status["ofono_native_sha256"], native)
            self.assertEqual(rt.verify_snapshot(root / rt.SELECTED, OWNER, MEDIA), status)

    def test_no_inactive_v2_without_capability(self):
        with lifecycle() as (root, fd):
            pin = make(root / rt.PACKAGE, p.SCHEMA_V2)
            preference = update.request("package", True, pin=pin, fallback="refuse")
            with self.assertRaisesRegex(p.Refused, "v2-needs-selector"):
                enrollment.set_next_boot(fd, preference, previous_sha256=None, owner=OWNER)
            self.assertFalse((root / rt.PREFERENCE).exists())

    def test_running_installation_with_backout(self):
        with pair() as (root, _, base, pin):
            rt.snapshot(root, OWNER, base, MEDIA, rt.choice(root, OWNER))
            preference = update.request("package", True, pin=pin, fallback="refuse")
            before = record(root)
            plan = p.canonical(nb.execute(root, OWNER, base, "package", request=preference,
                                         version=VERSION))
            self.assertEqual(before, record(root))
            for path in (rt.KICK_UNIT, rt.BOOT + "/libexec/a22x-runtime.py", rt.BOOT + "/libexec/payload.py"):
                target = root / path
                raw = target.read_bytes()
                put(target, b"other selector")
                with self.subTest(path=path), self.assertRaises(p.Refused):
                    nb.execute(root, OWNER, base, "apply", input_bytes=plan, digest=p.digest(plan))
                self.assertFalse((root / rt.PREFERENCE).exists())
                put(target, raw)
            before = record(root)
            nb.execute(root, OWNER, base, "apply", input_bytes=plan, digest=p.digest(plan))
            self.assertEqual((root / rt.PREFERENCE).read_bytes(), preference)
            undo = p.canonical(nb.execute(root, OWNER, base, "restore", input_bytes=plan,
                                         digest=p.digest(plan)))
            nb.execute(root, OWNER, base, "apply", input_bytes=undo, digest=p.digest(undo))
            self.assertEqual(before, record(root))

    def test_debian_v2_exact_passive_layout(self):
        for sidecar in (True, False):
            with tempfile.TemporaryDirectory() as work:
                root = Path(work)
                pin = make(root / deb.PREFIX, p.SCHEMA_V2)
                native = add_component(root / deb.PREFIX, elf("adapter")) if sidecar else None
                for name in deb.NATIVE_DOCUMENTS:
                    put(root / deb.DOCS / name, b"synthetic")
                package_directories(root)
                def verify(create=False):
                    return deb.check(root, pin, "debian13", owner=OWNER, create=create,
                                     ofono_native_sha256=native)
                self.assertEqual(verify(create=True), verify())
                modes = deb.data_modes(deb.NATIVE_DOCUMENTS, native=sidecar, schema=p.SCHEMA_V2)
                self.assertEqual(len(modes), 42 if sidecar else 40)
                self.assertEqual({f.relative_to(root) for f in (root / "usr").rglob("*") if f.is_file()},
                                 set(modes))
                for path, mode in modes.items():
                    self.assertEqual(stat.S_IMODE((root / path).stat().st_mode), mode)
                for dependency in deb.V2_DEPENDENCIES:
                    self.assertIn(dependency, (root / "DEBIAN/control").read_text())
                put(root / deb.PREFIX / (p.KICK + ".py"), b"removed legacy entry")
                with self.assertRaisesRegex(p.Refused, "non-passive-debian-package"):
                    verify()


if __name__ == "__main__":
    unittest.main()
