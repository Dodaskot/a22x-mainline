# SPDX-License-Identifier: GPL-2.0-or-later
"""Review extracted .5 and independent MM package bytes. Never execute selected files."""
from pathlib import Path
import shutil
import sys
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import mm_native_deb as manager
import next_boot as nb
from test_debian_update import (OWNER, deb, lifecycle, p, put, record, rt, update)
from test_integrated_deb import provide_units
from test_mm_dispatch import install_layout, READER, PYTHON, RUST, dispatch
from test_userspace_v2 import deploy, MEDIA
from test_userspace_v2_deb import MANIFEST, release

ARCHIVES = None


class IntegratedRelease(unittest.TestCase):
    def setUp(self):
        if ARCHIVES is None:
            self.skipTest("pass --archives USERSPACE INPUTS MANAGER to verify extracted archives")
        self.base, inputs, self.component = ARCHIVES
        self.row = manager.package(inputs, self.component, owner=OWNER)
        self.pin = self.row["component_sha256"]
        self.assertEqual(self.row["version"], "0.1.0-2~debian13")
        self.assertEqual(self.pin, "ef770e6197b8b4d2c8e0a7283b55dc258ce53a532566c5123ba10489a3d0ecab")
        self.assertEqual(self.row["automatic_activation"], False)
        deb.check(self.base, MANIFEST, "debian13", owner=OWNER, ofono_native_sha256=release.NATIVE)

    def test_disjoint_inventory(self):
        self.assertFalse(set(record(self.base / "usr")) & set(record(self.component / "usr")))
        self.assertEqual(set(record(self.component)) - {"DEBIAN/control"}, {str(f) for f in manager.FILES})
        self.assertEqual(set(record(self.component / deb.PREFIX)), set(p.MM_FILES))
        self.assertFalse((self.component / "etc").exists())

    def stage(self, root):
        for destination in (rt.BOOT, rt.PACKAGE):
            shutil.copytree(self.base / deb.PREFIX, root / destination)
        deploy(root)
        provide_units(root)
        install_layout(root)
        put(root / rt.DEFAULT, update.request("boot", True))
        for name in ("lock-frontend", "lock"):
            put(root / "var/lib/dpkg" / name, b"", 0o640)
        put(root / "var/lib/dpkg/status",
            f"Package: {deb.NAME}\nStatus: install ok installed\nArchitecture: arm64\n"
            f"Version: {deb.version(release.VERSION, 'debian13')}\n\n".encode())

    def copy_component(self, root, source):
        folder = Path(p.MM_BINARY).parent
        shutil.copytree(self.component / deb.PREFIX / folder, root / source / folder)
        self.assertEqual(p.digest(p.native_mm(root / source, self.pin, owner=OWNER)[p.MM_BINARY]),
                         self.row["binary_sha256"])
        self.assertEqual(p.verify(root / source, MANIFEST, owner=OWNER).version, release.VERSION)

    def select(self, root):
        state = rt.snapshot(root, OWNER, MANIFEST, MEDIA, rt.choice(root, OWNER))
        self.assertEqual(rt.verify_snapshot(root / rt.SELECTED, OWNER, MEDIA, boot_pin=MANIFEST), state)
        return state

    def change(self, root, action, old=None, request=None):
        args = {}
        if request:
            args = dict(previous=p.digest(old), request=request, version=release.VERSION)
        else:
            args = dict(input_bytes=old, digest=p.digest(old))
        return nb.execute(root, OWNER, MANIFEST, action, **args)

    def retire_snapshot(self, root, title):
        # A new empty selection area in this temporary tree. Preserve the old one.
        archive = root.parent / title
        archive.mkdir(mode=0o700)
        for rel in rt.SELECTED, rt.SELECTION_LOCK:
            (root / rel).rename(archive / Path(rel).name)

    def test_older_ofono_rollback_with_exact_plan_and_unchanged_state(self):
        with lifecycle() as (root, _), patch.object(rt, "MM_GENERATION_SHA256", p.digest(READER)):
            self.stage(root)
            previous = update.request("package", True, pin=MANIFEST, fallback="refuse",
                                      ofono_native_sha256=release.NATIVE)
            put(root / rt.PREFERENCE, previous, 0o600)
            state = record(root / "var/lib/a22x-modem")
            first = self.select(root)
            self.assertEqual(dispatch.command(rt, root, OWNER), PYTHON)
            running = record(root / "run")
            self.copy_component(root, rt.PACKAGE)
            target = update.request("package", False, pin=MANIFEST, fallback="refuse",
                                    mm_native_sha256=self.pin)
            with self.assertRaisesRegex(p.Refused, "package-not-installed"):
                self.change(root, "package", previous, target)
            status = root / "var/lib/dpkg/status"
            put(status, status.read_bytes() + (
                f"Package: {p.MM_PACKAGE}\nStatus: install ok installed\nArchitecture: arm64\n"
                f"Version: {self.row['version']}\n\n").encode())
            plan = p.canonical(self.change(root, "package", previous, target))
            self.assertEqual(self.change(root, "apply", plan)["pending"]["mm_native_sha256"], self.pin)
            self.assertEqual(record(root / "run"), running)
            self.retire_snapshot(root, "first")
            active = self.select(root)
            self.assertEqual(active["mm_native_sha256"], self.pin)
            self.assertEqual(dispatch.command(rt, root, OWNER), RUST)
            self.assertFalse((root / rt.SELECTED / "ofono.enabled").exists())
            running = record(root / "run")
            with patch.object(nb, "mm_stopped") as stopped:
                undo = p.canonical(self.change(root, "restore", plan))
                self.change(root, "apply", undo)
                self.assertEqual(stopped.call_count, 2)
            self.assertEqual(record(root / "run"), running)
            self.assertEqual((root / rt.PREFERENCE).read_bytes(), previous)
            self.retire_snapshot(root, "second")
            self.assertEqual(self.select(root), first)
            self.assertEqual(dispatch.command(rt, root, OWNER), PYTHON)
            self.assertEqual(record(root / "var/lib/a22x-modem"), state)

    def test_explicit_boot_with_no_distro_component(self):
        with lifecycle() as (root, _), patch.object(rt, "MM_GENERATION_SHA256", p.digest(READER)):
            self.stage(root)
            self.copy_component(root, rt.BOOT)
            put(root / rt.PREFERENCE, update.request("boot", False, mm_native_sha256=self.pin), 0o600)
            active = self.select(root)
            self.assertEqual(active["origin"], "/run/a22x")
            self.assertFalse((root / rt.PACKAGE / p.MM_DESCRIPTOR).exists())
            self.assertEqual(dispatch.command(rt, root, OWNER), RUST)


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "--archives":
        if len(sys.argv) != 5:
            raise SystemExit("use --archives USERSPACE INPUTS MANAGER")
        ARCHIVES = tuple(map(Path, sys.argv[2:]))
        sys.argv[1:] = []
    unittest.main()
