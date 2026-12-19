# SPDX-License-Identifier: GPL-2.0-or-later
"""Review extracted userspace and independent MM package bytes without executing them."""
import argparse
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

# Keep the fixture independent of any one distribution's build script. The MM
# extension does not alter any of these pairs or replace their chosen oFono.
BASES = {
    "0.2.1+rust.5": ("6cc7333dc7ac41376621e467b47ade9d941286dcbf85017fdeac90f927a2788f",
                     "7b62193ecb847bbc8c1ee5eede40205c1362e4ba91341dfe3a861145b6df5d20"),
    "0.2.1+rust.6": ("4b09dc5ed76b0314b863d9e2b493c25de9678f8902249a30facf1b0f29c7bfc0",
                     "f09d69e786128cc84f3cb953f185bbd5bb31856f392f474d1e3a2f67d209edd9"),
    "0.2.1+rust.7": ("cb6e5f27d4ac9e25e76b43fd1ae3869a91ec406a929173334f6b6def1dfbb358",
                     "f09d69e786128cc84f3cb953f185bbd5bb31856f392f474d1e3a2f67d209edd9"),
}
BASE_VERSION = "0.2.1+rust.5"
MANIFEST, NATIVE = BASES[BASE_VERSION]
ARCHIVES = None
PREVIOUS = None
VERSION = p.MM_VERSION
WRITER = None
COMPONENTS = {
    p.MM_VERSION: "ef770e6197b8b4d2c8e0a7283b55dc258ce53a532566c5123ba10489a3d0ecab",
    p.MM_AUDIO: "64e92558ab7413ed44ca87636042398d78808d98a22a437cbd89fb9b7e4307e3",
    p.MM_INBOX: "593b2e1db4ccb380dd899a4fd75ce4ae4f8ed05e5ccc2e7d5150ddcf7fadd0b9",
    p.MM_DATA: "a2396f5600219548c5edff34a7ae8a3f9c42e896ca47592449def512994e3219",
    p.MM_RADIO: "42a8485d9d3f41e5f32f40aafabe266c38fd77419ae08f91cb97c749ef09b6b8",
    p.MM_USSD: "f7086491399272b921eb63f68a28082bccc91613a09a122d3260290e0eda1c09",
    p.MM_08: "aa34a9ecf837e91299d80c670769dd960ef8c52ca3c497a7c7650e42155df360",
}
PREDECESSOR = {p.MM_RADIO: p.MM_DATA, p.MM_USSD: p.MM_RADIO, p.MM_08: p.MM_USSD}


class IntegratedRelease(unittest.TestCase):
    def setUp(self):
        if ARCHIVES is None:
            self.skipTest("pass --archives USERSPACE INPUTS MANAGER to verify extracted archives")
        self.base, inputs, self.component = ARCHIVES
        self.row = manager.package(inputs, self.component, owner=OWNER, version=VERSION)
        self.data = VERSION in p.MM_DATA_VERSIONS
        self.inbox = VERSION in p.MM_INBOX_VERSIONS
        self.pin = self.row["component_sha256"]
        self.assertEqual(self.row["version"], p.MM_RELEASES[VERSION])
        self.assertEqual(self.pin, COMPONENTS[VERSION])
        self.assertEqual(self.row["automatic_activation"], False)
        deb.check(self.base, MANIFEST, "debian13", owner=OWNER, ofono_native_sha256=NATIVE)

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
        if self.inbox:
            for name in (rt.MM_UNIT, rt.STORE_PATH):
                source = HERE.parent / "profiles/mm-inbox-v2" / Path(name).name
                put(root / name, source.read_bytes())
            self.assertEqual(p.digest(WRITER.read_bytes()), rt.WRITER_SHA256)
            put(root / rt.WRITER_PATH, WRITER.read_bytes(), 0o755)
        rt.mm_ready(root, OWNER, inbox=self.inbox)
        put(root / rt.DEFAULT, update.request("boot", True))
        for name in ("lock-frontend", "lock"):
            put(root / "var/lib/dpkg" / name, b"", 0o640)
        put(root / "var/lib/dpkg/status",
            f"Package: {deb.NAME}\nStatus: install ok installed\nArchitecture: arm64\n"
            f"Version: {deb.version(BASE_VERSION, 'debian13')}\n\n".encode())

    def copy_component(self, root, source):
        folder = Path(p.MM_BINARY).parent
        shutil.copytree(self.component / deb.PREFIX / folder, root / source / folder)
        selected = p.native_mm(root / source, self.pin, owner=OWNER, inbox=self.inbox, data=self.data)
        self.assertEqual(p.digest(selected[p.MM_BINARY]), self.row["binary_sha256"])
        self.assertEqual(p.verify(root / source, MANIFEST, owner=OWNER).version, BASE_VERSION)

    def select(self, root):
        checks = []
        state = rt.snapshot(root, OWNER, MANIFEST, MEDIA, rt.choice(root, OWNER),
                            check_store=lambda: checks.append("inactive"))
        enabled = state.get("mm_inbox_native", False)
        self.assertEqual(checks, ["inactive"] * (2 if enabled else 0))
        self.assertEqual(enabled, self.inbox and state["schema"] == p.MM_RECEIPT)
        self.assertEqual((root / rt.SELECTED / rt.INBOX_MARKER).exists(), enabled)
        self.assertEqual((root / rt.SELECTED / rt.DATA_MARKER).exists(), enabled and self.data)
        self.assertEqual(state.get("mm_data_native", False), enabled and self.data)
        self.assertEqual(rt.verify_snapshot(root / rt.SELECTED, OWNER, MEDIA, boot_pin=MANIFEST), state)
        return state

    def selected_manager(self, root):
        checks = []
        argv = dispatch.command(rt, root, OWNER, store_check=lambda: checks.append("skipped"))
        self.assertEqual(checks, ["skipped"] if self.inbox else [])
        self.assertEqual(argv, RUST)

    def change(self, root, action, old=None, request=None):
        args = {}
        if request:
            args = dict(previous=p.digest(old), request=request, version=BASE_VERSION)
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
                                      ofono_native_sha256=NATIVE)
            put(root / rt.PREFERENCE, previous, 0o600)
            state = record(root / "var/lib/a22x-modem")
            first = self.select(root)
            self.assertEqual(dispatch.command(rt, root, OWNER), PYTHON)
            running = record(root / "run")
            self.copy_component(root, rt.PACKAGE)
            target = update.request("package", False, pin=MANIFEST, fallback="refuse",
                                    mm_native_sha256=self.pin, mm_inbox_native=self.inbox or None,
                                    mm_data_native=self.data or None)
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
            self.selected_manager(root)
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
            put(root / rt.PREFERENCE, update.request("boot", False, mm_native_sha256=self.pin,
                                                     mm_inbox_native=self.inbox or None,
                                                     mm_data_native=self.data or None), 0o600)
            active = self.select(root)
            self.assertEqual(active["origin"], "/run/a22x")
            self.assertFalse((root / rt.PACKAGE / p.MM_DESCRIPTOR).exists())
            self.selected_manager(root)

    def test_manager_package_update_and_restore(self):
        if PREVIOUS is None:
            self.skipTest("supply --previous-component INPUTS MANAGER for an MM data upgrade")
        previous = manager.package(*PREVIOUS, owner=OWNER, version=PREDECESSOR[VERSION])
        old_pin = COMPONENTS[PREDECESSOR[VERSION]]
        self.assertEqual(previous["component_sha256"], old_pin)
        self.assertNotEqual(self.pin, old_pin)

        def pref(pin):
            return update.request("package", False, pin=MANIFEST, fallback="refuse",
                                  mm_native_sha256=pin, mm_inbox_native=True, mm_data_native=True)

        before, after = pref(old_pin), pref(self.pin)
        with lifecycle() as (root, _), patch.object(rt, "MM_GENERATION_SHA256", p.digest(READER)):
            self.stage(root)
            status = root / "var/lib/dpkg/status"
            base = status.read_bytes()

            def register(version):
                put(status, base + (
                    f"Package: {p.MM_PACKAGE}\nStatus: install ok installed\nArchitecture: arm64\n"
                    f"Version: {version}\n\n").encode())

            def install(package):
                # Only replace the independent component in this synthetic root.
                for name in p.MM_FILES:
                    put(root / rt.PACKAGE / name, (package / deb.PREFIX / name).read_bytes(), p.mode(name))

            install(PREVIOUS[1])
            register(previous["version"])
            put(root / rt.PREFERENCE, before, 0o600)
            old = self.select(root)
            self.assertEqual(old["mm_native_sha256"], old_pin)
            self.selected_manager(root)
            state = record(root / "var/lib/a22x-modem")
            running = record(root / "run")
            install(self.component)
            self.assertEqual(record(root / "run"), running)
            self.assertEqual((root / rt.PREFERENCE).read_bytes(), before)
            with patch.object(nb, "mm_stopped") as gate:
                gate.side_effect = p.Refused("mm-still-running")
                with self.assertRaisesRegex(p.Refused, "mm-still-running"):
                    self.change(root, "package", before, after)
                gate.side_effect = None
                with self.assertRaisesRegex(p.Refused, "wrong-debian-version"):
                    self.change(root, "package", before, after)
                register(self.row["version"])
                plan = p.canonical(self.change(root, "package", before, after))
                # The considered package changes after review, before publication.
                install(PREVIOUS[1])
                with self.assertRaisesRegex(p.Refused, "mm-component-digest"):
                    self.change(root, "apply", plan)
                self.assertEqual((root / rt.PREFERENCE).read_bytes(), before)
                install(self.component)
                self.change(root, "apply", plan)
                self.assertEqual((root / rt.PREFERENCE).read_bytes(), after)
                self.assertEqual(record(root / "run"), running)
                self.retire_snapshot(root, "mm-old")
                active = self.select(root)
                self.assertEqual(active["mm_native_sha256"], self.pin)
                self.selected_manager(root)
                running = record(root / "run")
                with self.assertRaisesRegex(p.Refused, "mm-component-digest"):
                    self.change(root, "restore", plan)
                install(PREVIOUS[1])
                with self.assertRaisesRegex(p.Refused, "wrong-debian-version"):
                    self.change(root, "restore", plan)
                self.assertEqual((root / rt.PREFERENCE).read_bytes(), after)
                register(previous["version"])
                undo = p.canonical(self.change(root, "restore", plan))
                self.change(root, "apply", undo)
                self.assertEqual(record(root / "run"), running)
                self.assertEqual((root / rt.PREFERENCE).read_bytes(), before)
                self.retire_snapshot(root, "mm-new")
                self.assertEqual(self.select(root), old)
                self.selected_manager(root)
                self.assertEqual(record(root / "var/lib/a22x-modem"), state)


if __name__ == "__main__":
    if "--archives" in sys.argv:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--archives", nargs=3, type=Path, required=True,
                            metavar=("USERSPACE", "INPUTS", "MANAGER"))
        parser.add_argument("--version", choices=COMPONENTS, default=VERSION)
        parser.add_argument("--base-version", choices=BASES, default=BASE_VERSION)
        parser.add_argument("--previous-component", nargs=2, type=Path, metavar=("INPUTS", "MANAGER"))
        parser.add_argument("--writer", type=Path)
        args, sys.argv[1:] = parser.parse_known_args()
        VERSION, ARCHIVES, WRITER = args.version, args.archives, args.writer
        BASE_VERSION = args.base_version
        MANIFEST, NATIVE = BASES[BASE_VERSION]
        PREVIOUS = args.previous_component
        if PREVIOUS is not None and VERSION not in PREDECESSOR:
            parser.error("--previous-component requires an approved upgrade pair")
        if (VERSION in p.MM_INBOX_VERSIONS) != bool(WRITER):
            parser.error("supply --writer exactly for the inbox profile")
    unittest.main()
