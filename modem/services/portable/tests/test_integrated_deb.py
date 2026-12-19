# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify passive dual-source Rust selection with synthetic files only."""
from contextlib import contextmanager
from pathlib import Path
import shutil
import sys
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import next_boot as nb
import ofono_native_deb as adapter
from test_debian_update import (OWNER, deb, make, p, rt, put, install_image, lifecycle, package_directories,
                                record, update)

MEDIA = {name: b"synthetic" for name in p.MEDIA}
PYTHON = "lib/a22x-modem/a22x-ofono.py"


def provide_units(root):
    put(root / rt.NATIVE_READY, (HERE.parent / "ofono_ready.py").read_bytes())
    dest = root / "run/systemd/system"
    for name in rt.NATIVE_UNITS:
        filename = name + ".in" if name == rt.NATIVE_UNIT else name
        put(dest / name, (HERE.parent / "units" / filename).read_bytes())


def add_component(folder, elf):
    raw = adapter.component(elf)
    put(folder / p.NATIVE_BINARY, elf, 0o755)
    put(folder / p.NATIVE_MANIFEST, raw)
    return p.digest(raw)


@contextmanager
def providers(*, units=True):
    with lifecycle() as (root, image_fd):
        boot = "0.2.1"
        package = "0.2.1+rust.1"
        pins = {}
        extras = {}
        for origin, target, version in (("boot", rt.BOOT, boot), ("package", rt.PACKAGE, package)):
            staging = root.parent / origin
            pin = make(staging, version)
            image = p.verify(staging / deb.PREFIX, pin, owner=OWNER)
            install_image(root / target, image)
            pins[origin] = pin
            extras[origin] = add_component(root / target, image.files[p.BRIDGE] + origin.encode())
        put(root / rt.DEFAULT, update.request("boot", True))
        if units:
            provide_units(root)
        for name in ("lock-frontend", "lock"):
            put(root / "var/lib/dpkg" / name, b"", 0o640)
        put(root / "var/lib/dpkg/status",
            f"Package: {deb.NAME}\nStatus: install ok installed\nArchitecture: arm64\n"
            f"Version: {deb.version(package, 'debian13')}\n\n".encode())
        yield root, image_fd, pins, extras


def request(source, pins, extras=None):
    if source == "boot":
        return update.request(source, True, ofono_native_sha256=extras and extras[source])
    return update.request(source, True, pin=pins[source], fallback="refuse",
                          ofono_native_sha256=extras and extras[source])


class Integrated(unittest.TestCase):
    def test_native_fragment_and_no_overrides(self):
        def records(names, *fields):
            self.assertIn(rt.NATIVE_UNIT, names)
            self.assertEqual(fields, ("Id", "LoadState", "FragmentPath", "DropInPaths"))
            for name in names:
                row = [name, "loaded", "/run/systemd/system/" + name, rt.expected_dropins(name)]
                if name == rt.NATIVE_UNIT and change:
                    row[change[0]] = change[1]
                yield row

        with patch.object(rt, "unit_records", records):
            change = None
            rt.check_layout(native=True)
            for change in ((1, "masked"), (2, "/etc/systemd/system/" + rt.NATIVE_UNIT),
                           (3, "/run/systemd/system/" + rt.NATIVE_UNIT + ".d/change.conf")):
                with self.subTest(change=change), self.assertRaises(p.Refused):
                    rt.check_layout(native=True)

    def test_strict_options(self):
        valid = p.decode(update.request("package", True, pin="1"*64, fallback="refuse",
                                        ofono_native_sha256="2"*64))
        for values in ({"ofono_native_sha256": None}, {"ofono_native_sha256": "1"},
                       {"ofono": False}, {"ofono": "native"}, {"fallback": "boot"},
                       {"source": "boot"}, {"component": {"version": 1}}):
            with self.subTest(values=values), self.assertRaises(p.Refused):
                rt.preference(p.canonical({**valid, **values}))

    def test_selection_for_each_source(self):
        for source in ("boot", "package"):
            for native in (False, True):
                with self.subTest(source=source, native=native), providers() as env:
                    root, _, pins, extras = env
                    opt = rt.preference(request(source, pins, extras if native else None))
                    snap = rt.snapshot(root, OWNER, pins["boot"], MEDIA, opt)
                    selected = root / rt.SELECTED
                    self.assertEqual(snap["source"], source)
                    self.assertEqual(snap["manifest_sha256"], pins[source])
                    self.assertEqual(snap["ofono_component"], p.NATIVE_SCHEMA)
                    self.assertEqual((selected / "ofono.enabled").read_bytes(), b"1\n")
                    self.assertTrue((selected / PYTHON).exists())
                    for name in (*p.NATIVE_FILES, "ofono.native"):
                        self.assertEqual((selected / name).exists(), native)
                    if native:
                        self.assertEqual(snap["ofono_native_sha256"], extras[source])
                        self.assertTrue((selected / p.NATIVE_BINARY).read_bytes().endswith(
                            source.encode()))
                        self.assertEqual((selected / "ofono.native").read_bytes(), b"1\n")
                    else:
                        self.assertNotIn("ofono_native_sha256", snap)
                    self.assertEqual(rt.verify_snapshot(selected, OWNER, MEDIA,
                                                        boot_pin=pins["boot"]), snap)
                    # The immutable copy stays valid after a staged package replacement.
                    put(root / rt.PACKAGE / p.NATIVE_BINARY, b"changed", 0o755)
                    self.assertEqual(rt.verify_snapshot(selected, OWNER, MEDIA,
                                                        boot_pin=pins["boot"]), snap)

    def test_clean_default_requires_matching_sidecar(self):
        with providers() as (root, _, pins, extras):
            put(root / rt.DEFAULT, request("boot", pins, extras))
            shutil.rmtree(root / rt.PACKAGE)
            result = rt.snapshot(root, OWNER, pins["boot"], MEDIA, rt.choice(root, OWNER))
            self.assertEqual(result["source"], "boot")
            self.assertEqual(result["ofono_native_sha256"], extras["boot"])
            self.assertFalse((root / rt.PREFERENCE).exists())

    def test_refuse_wrong_source_and_unit(self):
        for issue in ("wrong-origin", "wrong-elf", "wrong-mode", "unavailable",
                      "damaged-unit", "python-without-guard"):
            with self.subTest(issue=issue), providers(units=issue != "unavailable") as env:
                root, _, pins, extras = env
                if issue == "wrong-origin":
                    extras["package"] = extras["boot"]
                if issue == "wrong-elf":
                    put(root / rt.PACKAGE / p.NATIVE_BINARY, b"bad", 0o755)
                if issue == "wrong-mode":
                    (root / rt.PACKAGE / p.NATIVE_BINARY).chmod(0o644)
                if issue == "damaged-unit":
                    put(root / "run/systemd/system" / rt.NATIVE_UNIT, b"bad")
                if issue == "python-without-guard":
                    put(root / "run/systemd/system/a22x-ofono.service", b"legacy")
                options = rt.preference(request("package", pins, extras))
                with self.assertRaises(p.Refused):
                    rt.snapshot(root, OWNER, pins["boot"], MEDIA, options)
                self.assertFalse((root / rt.SELECTED).exists())

    def test_verified_snapshot_checks_every_native_entry(self):
        for item in (*p.NATIVE_FILES, "ofono.native"):
            with self.subTest(item=item), providers() as (root, _, pins, extras):
                options = rt.preference(request("package", pins, extras))
                rt.snapshot(root, OWNER, pins["boot"], MEDIA, options)
                selected = root / rt.SELECTED
                (selected / item).write_bytes(b"changed")
                with self.assertRaises(p.Refused):
                    rt.verify_snapshot(selected, OWNER, MEDIA, boot_pin=pins["boot"])

    def test_legacy_and_inactive_cannot_opt_in(self):
        with providers(units=False) as (root, _, pins, extras), lifecycle() as (inactive, fd):
            shutil.copytree(root / rt.PACKAGE, inactive / rt.PACKAGE)
            saved = record(inactive)
            rt.snapshot(root, OWNER, pins["boot"], MEDIA, rt.choice(root, OWNER))
            provide_units(root)
            before = record(root)
            for source, version in (("package", "0.2.1+rust.1"), ("boot", None)):
                raw = request(source, pins, extras)
                with self.assertRaisesRegex(p.Refused, "native-ofono-needs-selector"):
                    nb.execute(root, OWNER, pins["boot"], source, request=raw, version=version)
                with self.assertRaisesRegex(p.Refused, "native-ofono-needs-selector"):
                    update.select(fd, raw, None, version=version, owner=OWNER)
            self.assertEqual(before, record(root))
            self.assertEqual(saved, record(inactive))

    def test_active_plan_explicit_switch_and_exact_undo(self):
        for source, version in (("package", "0.2.1+rust.1"), ("boot", None)):
            with self.subTest(source=source), providers() as (root, _, pins, extras):
                rt.snapshot(root, OWNER, pins["boot"], MEDIA, rt.choice(root, OWNER))
                before = record(root)
                def operation(name, **kwargs):
                    return nb.execute(root, OWNER, pins["boot"], name, **kwargs)
                plan = p.canonical(operation(source, request=request(source, pins, extras),
                                             version=version))
                self.assertEqual(before, record(root))
                result = operation("apply", input_bytes=plan, digest=p.digest(plan))
                self.assertEqual(result["pending"]["ofono_native_sha256"], extras[source])
                self.assertNotIn("ofono_native_sha256", result["running"])
                undo = p.canonical(operation("restore", input_bytes=plan, digest=p.digest(plan)))
                operation("apply", input_bytes=undo, digest=p.digest(undo))
                self.assertEqual(before, record(root))

    def test_unsettled_or_changed_component_blocks_apply(self):
        for item in (*rt.NATIVE_LOCKS, rt.PACKAGE + "/" + p.NATIVE_BINARY):
            with self.subTest(item=item), providers() as (root, _, pins, extras):
                rt.snapshot(root, OWNER, pins["boot"], MEDIA, rt.choice(root, OWNER))
                plan = p.canonical(nb.execute(root, OWNER, pins["boot"], "package",
                                             request=request("package", pins, extras),
                                             version="0.2.1+rust.1"))
                put(root / item, b"changed", 0o600)
                before = record(root)
                with self.assertRaises(p.Refused):
                    nb.execute(root, OWNER, pins["boot"], "apply",
                               input_bytes=plan, digest=p.digest(plan))
                self.assertEqual(before, record(root))

    def test_reject_relocated_native_locks(self):
        for item in rt.NATIVE_LOCKS:
            with self.subTest(item=item), providers() as (root, _, pins, extras):
                rt.snapshot(root, OWNER, pins["boot"], MEDIA, rt.choice(root, OWNER))
                (root / item).parent.symlink_to(root / "absent")
                with self.assertRaisesRegex(p.Refused, "untrusted-directory"):
                    nb.execute(root, OWNER, pins["boot"], "package",
                               request=request("package", pins, extras),
                               version="0.2.1+rust.1")
                self.assertFalse((root / rt.PREFERENCE).exists())

    def test_strict_debian_inventory_and_dependencies(self):
        with providers() as (root, _, pins, extras):
            stage = root.parent / "data"
            shutil.copytree(root / rt.PACKAGE, stage / deb.PREFIX)
            elf = (stage / deb.PREFIX / p.BRIDGE).read_bytes()
            put(stage / deb.PREFIX / p.SIM, elf, 0o755)
            raw = p.assemble(stage / deb.PREFIX, "0.2.1+rust.1", owner=OWNER).manifest
            put(stage / deb.PREFIX / p.MANIFEST, raw)
            for name in deb.NATIVE_DOCUMENTS:
                put(stage / deb.DOCS / name, b"test")
            package_directories(stage)
            def check(**kwargs):
                return deb.check(stage, p.digest(raw), "debian13", owner=OWNER, **kwargs)
            with self.assertRaisesRegex(p.Refused, "non-passive-debian-package"):
                check(create=True)
            with self.assertRaisesRegex(p.Refused, "ofono-component-digest"):
                check(create=True, ofono_native_sha256=extras["boot"])
            name = check(create=True, ofono_native_sha256=extras["package"])
            self.assertEqual(name, check(ofono_native_sha256=extras["package"]))
            contents = (stage / "DEBIAN/control").read_text()
            for dependency in deb.NATIVE_DEPENDENCIES:
                self.assertIn(dependency, contents)
            put(stage / "DEBIAN/postinst", b"extra")
            with self.assertRaisesRegex(p.Refused, "non-passive-debian-package"):
                check(ofono_native_sha256=extras["package"])


if __name__ == "__main__":
    unittest.main()
