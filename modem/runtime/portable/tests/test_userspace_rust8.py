# SPDX-License-Identifier: GPL-2.0-or-later
"""Review extracted, public .7/.8 packages in temporary trees without starting either MM."""
from contextlib import contextmanager
from itertools import product
from pathlib import Path
import argparse
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
PORTABLE = HERE.parent
sys.path[:0] = [str(HERE), str(PORTABLE)]
import userspace_rust8 as release
import userspace_rust9 as newer
from test_debian_update import OWNER, deb, lifecycle, p, put, record, rt, update
from test_integrated_deb import provide_units
from test_mm_dispatch import install_layout, dispatch, nb, READER, PYTHON, RUST
from test_userspace_v2 import deploy

SEVEN, EIGHT = 7, 8
ARCHIVES = None
WRITER = None
PINS = {SEVEN: release.BASE_PIN, EIGHT: release.PIN, 9: newer.PIN}
VERSIONS = {SEVEN: release.BASE, EIGHT: release.VERSION, 9: newer.VERSION}
COMPONENTS = {SEVEN: release, EIGHT: release, 9: newer}
PROFILES = ("python", "ofono", "off", "mm")
MEDIA = dict(zip(p.MEDIA, (b"synthetic first\n", b"synthetic second\n"), strict=True))


def request(source, profile, index):
    item = COMPONENTS[index]
    extra = dict(pin=PINS[index], fallback="refuse") if source == "package" else {}
    if profile == "ofono":
        extra["ofono_native_sha256"] = item.COMPONENT
    elif profile == "mm":
        extra.update(mm_native_sha256=item.MANAGER, mm_inbox_native=True, mm_data_native=True)
    else:
        assert profile in ("python", "off")
    return update.request(source, profile in ("python", "ofono"), **extra)


def register(root, index, *, conflict=False, version=None):
    if version is None:
        version = deb.version(VERSIONS[index], "debian13")
    status = (f"Package: {deb.NAME}\nStatus: install ok installed\nArchitecture: arm64\n"
              f"Version: {version}\n\n")
    if conflict:
        status += (f"Package: {p.MM_PACKAGE}\nStatus: install ok installed\nArchitecture: arm64\n"
                   f"Version: {p.MM_RELEASES[p.MM_USSD if index == 9 else p.MM_RADIO]}\n\n")
    put(root / "var/lib/dpkg/status", status.encode())


@contextmanager
def laboratory(archives, writer, boot, package):
    """Fixed test double for the external admission reader in a new private root only."""
    with lifecycle() as (root, _), patch.object(rt, "MM_GENERATION_SHA256", p.digest(READER)):
        for destination, index in ((rt.BOOT, boot), (rt.PACKAGE, package)):
            shutil.copytree(archives[index] / deb.PREFIX, root / destination)
        deploy(root)
        provide_units(root)
        install_layout(root)
        for key in (rt.MM_UNIT, rt.STORE_PATH):
            put(root / key, (PORTABLE / "profiles/mm-inbox-v2" / Path(key).name).read_bytes())
        assert p.digest(writer.read_bytes()) == rt.WRITER_SHA256
        put(root / rt.WRITER_PATH, writer.read_bytes(), 0o755)
        for key, raw in MEDIA.items():
            put(root / rt.BOOT / key, raw, 0o600)
        for name in ("lock-frontend", "lock"):
            put(root / "var/lib/dpkg" / name, b"", 0o640)
        put(root / rt.DEFAULT, request("boot", "python", boot))
        register(root, package)
        rt.mm_ready(root, OWNER, inbox=True)
        assert rt.native_layout(root, OWNER)
        rt.kick_layout(root, OWNER)
        yield root


def cold(root, boot):
    checks = []
    actual = rt.snapshot(root, OWNER, PINS[boot], MEDIA, rt.choice(root, OWNER),
                         check_store=lambda: checks.append("inactive"))
    assert rt.verify_snapshot(root / rt.SELECTED, OWNER, MEDIA, boot_pin=PINS[boot]) == actual
    native = "mm_native_sha256" in actual
    assert checks == (["inactive", "inactive"] if native else [])
    return actual


def archive(root, name):
    dest = root.parent / name
    dest.mkdir(mode=0o700)
    for rel in (rt.SELECTED, rt.SELECTION_LOCK):
        (root / rel).rename(dest / Path(rel).name)


def assert_selection(root, receipt, source, index, profile):
    item = COMPONENTS[index]
    assert receipt["version"] == VERSIONS[index] and receipt["source"] == source
    assert receipt["manifest_sha256"] == PINS[index]
    folder = root / rt.SELECTED
    enabled = profile in ("python", "ofono")
    native = profile == "mm"
    assert receipt["ofono"] is enabled
    assert (folder / "ofono.enabled").exists() is enabled
    assert (folder / "ofono.native").exists() is (profile == "ofono")
    assert receipt.get("ofono_native_sha256") == (item.COMPONENT if profile == "ofono" else None)
    assert receipt.get("mm_native_sha256") == (item.MANAGER if native else None)
    assert p.digest((folder / p.ENTRY).read_bytes()) == item.PYTHON
    for name in p.NATIVE_FILES:
        assert (folder / name).is_file() is (profile == "ofono")
    for name in (*p.MM_FILES, rt.MM_MARKER, rt.INBOX_MARKER, rt.DATA_MARKER):
        assert (folder / name).is_file() is native
    if native:
        assert receipt["mm_inbox_native"] is True and receipt["mm_data_native"] is True
        assert p.digest((folder / p.MM_BINARY).read_bytes()) == item.NATIVE
    if profile == "ofono":
        assert p.digest((folder / p.NATIVE_BINARY).read_bytes()) == item.ADAPTER
    argv = dispatch.command(rt, root, OWNER, store_check=lambda: None)
    assert argv == (RUST if native else PYTHON)


class Bundle(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if ARCHIVES is None or WRITER is None:
            raise unittest.SkipTest("use --archives SEVEN EIGHT --writer WRITER to supply checked files")
        deb.check(ARCHIVES[7], release.BASE_PIN, "debian13", owner=OWNER, ofono_native_sha256=release.COMPONENT)
        release.verify(ARCHIVES[8], owner=OWNER)

    def test_inventory_and_conflict(self):
        old = p.verify(ARCHIVES[7] / deb.PREFIX, PINS[7], owner=OWNER)
        new = p.verify(ARCHIVES[8] / deb.PREFIX, PINS[8], owner=OWNER)
        self.assertEqual(len(new.files), 34)
        self.assertEqual(new.files, old.files)
        self.assertEqual(p.decode(new.manifest), {**p.decode(old.manifest), "version": release.VERSION})
        modes = deb.data_modes(deb.BUNDLE_DOCUMENTS, native=True, schema=p.SCHEMA_V2, bundle=True)
        self.assertEqual(len(modes), 45)
        for name in p.NATIVE_FILES:
            self.assertEqual((ARCHIVES[7] / deb.PREFIX / name).read_bytes(),
                             (ARCHIVES[8] / deb.PREFIX / name).read_bytes())
        control = (ARCHIVES[8] / "DEBIAN/control").read_bytes()
        self.assertEqual(control.count(b"Conflicts: a22x-modemd-native\n"), 1)
        self.assertNotIn(b"Replaces:", control)
        self.assertNotIn(b"Provides:", control)
        with self.assertRaisesRegex(p.Refused, "wrong-bundle-pins"):
            deb.check(ARCHIVES[8], PINS[8], "debian13", owner=OWNER, ofono_native_sha256=release.COMPONENT)
        with self.assertRaisesRegex(p.Refused, "unexpected-bundled-manager"):
            deb.check(ARCHIVES[7], PINS[7], "debian13", owner=OWNER,
                      ofono_native_sha256=release.COMPONENT, mm_native_sha256=release.MANAGER)

    def test_exact_package_files_and_no_maintainer_script(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work) / "bundle"
            shutil.copytree(ARCHIVES[8], folder)
            for name in (*p.MM_FILES, *p.NATIVE_FILES, p.MANIFEST):
                path = folder / deb.PREFIX / name
                original = path.read_bytes()
                path.write_bytes(original + b"bad")
                with self.subTest(name=name), self.assertRaises(p.Refused):
                    release.verify(folder, owner=OWNER)
                path.write_bytes(original)
            put(folder / "DEBIAN/postinst", b"unexpected", 0o755)
            with self.assertRaisesRegex(p.Refused, "non-passive-debian-package"):
                release.verify(folder, owner=OWNER)

    def test_no_implicit_owner_or_automatic_recovery_from_bad_mm(self):
        with laboratory(ARCHIVES, WRITER, 8, 8) as root:
            assert_selection(root, cold(root, 8), "boot", 8, "python")
            archive(root, "safe")
            raw = request("package", "mm", 8)
            put(root / rt.PREFERENCE, raw, 0o600)
            put(root / rt.PACKAGE / p.MM_BINARY, b"wrong", 0o755)
            with self.assertRaises(p.Refused):
                cold(root, 8)
            self.assertFalse((root / rt.SELECTED).exists())
            for override in ({"ofono": True}, {"ofono_native_sha256": release.COMPONENT},
                             {"fallback": "boot"}, {"mm_inbox_native": False},
                             {"mm_data_native": False}):
                with self.subTest(change=override), self.assertRaises(p.Refused):
                    rt.preference(p.canonical({**p.decode(raw), **override}))

    def test_exact_dpkg_owner_and_reviewed_pins(self):
        with laboratory(ARCHIVES, WRITER, 8, 8) as root:
            cold(root, 8)
            def plan(requested):
                return nb.execute(root, OWNER, PINS[8], "package", previous=None,
                                  request=requested, version=VERSIONS[8])
            native = request("package", "mm", 8)
            register(root, 8, conflict=True)
            with self.assertRaisesRegex(p.Refused, "ambiguous-mm-package"):
                plan(native)
            register(root, 8, version=VERSIONS[8]+"-3~debian13")
            with self.assertRaisesRegex(p.Refused, "wrong-debian-version"):
                plan(native)
            register(root, 8)
            for profile, key in (("mm", "mm_native_sha256"), ("ofono", "ofono_native_sha256")):
                raw = request("package", profile, 8)
                with self.subTest(profile=profile), self.assertRaisesRegex(p.Refused, "wrong-bundle-pins"):
                    plan(p.canonical({**p.decode(raw), key: "f"*64}))
            self.assertEqual(plan(native)["next"]["mm_native_sha256"], release.MANAGER)
            self.assertFalse((root / rt.PREFERENCE).exists())

    def test_cold_package_and_boot_choices(self):
        for boot, package, source, profile in product((7, 8), (7, 8), ("boot", "package"), PROFILES):
            index = boot if source == "boot" else package
            with self.subTest(boot=boot, package=package, source=source, profile=profile), \
                    laboratory(ARCHIVES, WRITER, boot, package) as root:
                put(root / rt.PREFERENCE, request(source, profile, index), 0o600)
                if profile == "mm" and index == 7:
                    with self.assertRaises((p.Refused, OSError)):
                        cold(root, boot)
                    self.assertFalse((root / rt.SELECTED).exists())
                else:
                    assert_selection(root, cold(root, boot), source, index, profile)

    def test_safe_cold_roundtrips(self):
        roundtrips(self, ARCHIVES, WRITER, 7, 8)


def roundtrips(self, archives, writer, prior, candidate):
    """Revalidate both directions without ever replacing the running snapshot."""
    for boot, profile in product((prior, candidate), PROFILES):
        before_mode = "python" if prior == 7 and profile == "mm" else profile
        with self.subTest(boot=boot, profile=profile):
            with laboratory(archives, writer, boot, prior) as root:
                def action(name, **kwargs):
                    return nb.execute(root, OWNER, PINS[boot], name, **kwargs)

                def review(name, plan):
                    return action(name, input_bytes=plan, digest=p.digest(plan))

                def plan(old, new, index=None):
                    original = record(root)
                    result = p.canonical(action("package" if index else "boot", previous=p.digest(old),
                                                request=new, version=VERSIONS[index] if index else None))
                    self.assertEqual(record(root), original)
                    return result

                def publish(old, new, index=None):
                    running = record(root / "run")
                    approved = plan(old, new, index)
                    review("apply", approved)
                    self.assertEqual(record(root / "run"), running)
                    self.assertEqual((root / rt.PREFERENCE).read_bytes(), new)
                    return approved

                def restore(approved, requested):
                    running = record(root / "run")
                    inverse = p.canonical(review("restore", approved))
                    review("apply", inverse)
                    self.assertEqual(record(root / "run"), running)
                    self.assertEqual((root / rt.PREFERENCE).read_bytes(), requested)

                previous = request("package", before_mode, prior)
                updated = request("package", profile, candidate)
                safe = request("boot", "python", boot)
                put(root / rt.PREFERENCE, previous, 0o600)
                saved = record(root / "var/lib/a22x-modem")
                first = cold(root, boot)
                assert_selection(root, first, "package", prior, before_mode)
                if before_mode == "mm":
                    with patch.object(nb, "mm_stopped", side_effect=p.Refused("mm-still-running")):
                        with self.assertRaisesRegex(p.Refused, "mm-still-running"):
                            plan(previous, safe)
                with patch.object(nb, "mm_stopped") as retired:
                    to_safe = publish(previous, safe)
                    self.assertEqual(retired.call_count, 2 if before_mode == "mm" else 0)
                archive(root, "old-snapshot")
                assert_selection(root, cold(root, boot), "boot", boot, "python")
                (root / rt.PACKAGE).rename(root.parent / "old-package")
                shutil.copytree(archives[candidate] / deb.PREFIX, root / rt.PACKAGE)
                with self.assertRaisesRegex(p.Refused, "wrong-debian-version"):
                    plan(safe, updated, candidate)
                register(root, candidate)
                with self.assertRaisesRegex(p.Refused, "manifest-digest"):
                    review("restore", to_safe)
                forward = publish(safe, updated, candidate)
                archive(root, "first-safe")
                assert_selection(root, cold(root, boot), "package", candidate, profile)
                if profile == "mm":
                    with patch.object(nb, "mm_stopped", side_effect=p.Refused("mm-still-running")):
                        with self.assertRaisesRegex(p.Refused, "mm-still-running"):
                            review("restore", forward)
                with patch.object(nb, "mm_stopped") as retired:
                    restore(forward, safe)
                    self.assertEqual(retired.call_count, 2 if profile == "mm" else 0)
                archive(root, "new-snapshot")
                assert_selection(root, cold(root, boot), "boot", boot, "python")
                (root / rt.PACKAGE).rename(root.parent / "new-package")
                (root.parent / "old-package").rename(root / rt.PACKAGE)
                register(root, prior)
                restore(to_safe, previous)
                archive(root, "second-safe")
                self.assertEqual(cold(root, boot), first)
                self.assertEqual(record(root / "var/lib/a22x-modem"), saved)


if __name__ == "__main__":
    if "--archives" in sys.argv:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--archives", nargs=2, type=Path, required=True)
        parser.add_argument("--writer", type=Path, required=True)
        args, sys.argv[1:] = parser.parse_known_args()
        ARCHIVES, WRITER = dict(zip((7, 8), args.archives, strict=True)), args.writer
    unittest.main()
