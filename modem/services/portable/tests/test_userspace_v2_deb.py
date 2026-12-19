# SPDX-License-Identifier: GPL-2.0-or-later
"""Passive release checks and synthetic switches for authenticated v1/v2 archives."""
from pathlib import Path
import shutil
import stat
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import userspace_v2_deb as release
import next_boot as nb
from test_debian_update import (OWNER, deb, lifecycle, p, put, record, rt, update)
from test_integrated_deb import provide_units
from test_userspace_v2 import deploy, elf, MEDIA

ARCHIVES = None
MANIFEST = "6cc7333dc7ac41376621e467b47ade9d941286dcbf85017fdeac90f927a2788f"


class Contracts(unittest.TestCase):
    def test_exact_program_set(self):
        self.assertEqual(set(release.NEW), set(release.SOURCES))
        self.assertEqual(set(release.RETAINED), {p.SIM, p.BRIDGE})
        self.assertEqual(set(release.NEW) | set(release.RETAINED), {*p.ELF_V2, p.NATIVE_BINARY})
        self.assertEqual(len(release.NEW), 6)
        self.assertEqual(len(release.RECORDS), 7)
        self.assertTrue(all(p.sha(v) for v in release.NEW.values()))

    def test_private_artifacts_denied_without_echoing_input(self):
        clean = elf("neutral")
        release.verify_binary(clean, p.digest(clean))
        for bad in (b"/home/build", b"/root/build", b"/tmp/staging", b"/mnt/project",
                    b"/Users/test", b"/var/tmp/user", b"target/aarch64-unknown-linux-gnu"):
            blob = clean + bad
            with self.assertRaisesRegex(p.Refused, "^private-build-path$"):
                release.verify_binary(blob, p.digest(blob))
        with self.assertRaisesRegex(p.Refused, "^wrong-elf-digest$"):
            release.verify_binary(clean + b"extra", p.digest(clean))


class Archives(unittest.TestCase):
    def setUp(self):
        if ARCHIVES is None:
            self.skipTest("pass --archives R4 INPUTS R5 to verify binary release trees")
        self.base, self.inputs, self.current = ARCHIVES

    def test_stage_from_base_and_verify_unchanged_control(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work) / "new"
            row = release.stage(self.base, self.inputs, folder, owner=OWNER)
            self.assertEqual(row["manifest_sha256"], MANIFEST)
            self.assertEqual(row["ofono_native_sha256"], release.NATIVE)
            self.assertEqual((row["v2_files"], row["opt_in_files"]), (34, 2))
            self.assertFalse(row["automatic_activation"])
            for image in (folder, self.current):
                name = deb.check(image, MANIFEST, "debian13", owner=OWNER,
                                 ofono_native_sha256=release.NATIVE)
                self.assertEqual(row["package"], name)
                self.assertEqual({q.name for q in (image / "DEBIAN").iterdir()}, {"control"})
                self.assertEqual(len(record(image)), 43)
            for path, meta in record(folder).items():
                actual = self.current / path
                self.assertEqual(meta[0], p.digest(actual.read_bytes()))
                self.assertEqual(stat.S_IMODE(meta[3]), stat.S_IMODE(actual.stat().st_mode))
            with self.assertRaises(FileExistsError):
                release.stage(self.base, self.inputs, folder, owner=OWNER)

    def test_each_pinned_input_is_mandatory(self):
        with tempfile.TemporaryDirectory() as work:
            source = Path(work) / "test-inputs"
            dest = Path(work) / "dest"
            shutil.copytree(self.inputs, source)
            names = set(release.RECORDS) | {Path(n).name for n in release.NEW} | {"a22x-modemd.py"}
            self.assertEqual(len(names), 14)
            for name in sorted(names):
                path = source / name
                raw = path.read_bytes()
                put(path, raw + b"!")
                with self.subTest(name=name), self.assertRaises(p.Refused):
                    release.stage(self.base, source, dest, owner=OWNER)
                self.assertFalse(dest.exists())
                put(path, raw)

    def test_boot_only_new_and_legacy_package(self):
        with lifecycle() as (root, _):
            shutil.copytree(self.current / deb.PREFIX, root / rt.BOOT)
            deploy(root)
            provide_units(root)
            initial = update.request("boot", True, ofono_native_sha256=release.NATIVE)
            put(root / rt.DEFAULT, initial)
            self.assertFalse((root / rt.PACKAGE).exists())
            self.assertFalse((root / rt.PREFERENCE).exists())
            result = rt.snapshot(root, OWNER, MANIFEST, MEDIA, rt.choice(root, OWNER))
            self.assertEqual(result["source"], "boot")
            self.assertEqual(result["ofono_native_sha256"], release.NATIVE)
            self.assertEqual(result["userspace_schema"], p.SCHEMA_V2)
            self.assertEqual(rt.sim2_command(root, OWNER), ["/" + rt.SELECTED + "/" + p.KICK])
            before = record(root / "run")
            self._install(root, self.base, release.previous.UPDATED_MM)
            request = update.request("package", True, pin=release.BASE, fallback="refuse")
            self._apply(root, request, release.previous.UPDATED_MM)
            self.assertEqual(record(root / "run"), before)
            self._reboot(root)
            chosen = rt.snapshot(root, OWNER, MANIFEST, MEDIA, rt.choice(root, OWNER))
            self.assertEqual(chosen["manifest_sha256"], release.BASE)
            self.assertNotIn("ofono_native_sha256", chosen)
            self.assertNotIn("userspace_schema", chosen)
            self.assertEqual(rt.sim2_command(root, OWNER),
                             ["/usr/bin/python3", "-IB", "/" + rt.SELECTED + "/" + p.KICK + ".py"])

    def _install(self, root, package, version):
        location = root / rt.PACKAGE
        if location.exists():
            location.rename(location.with_name("retired-" + p.digest((location / p.MANIFEST).read_bytes())))
        shutil.copytree(package / deb.PREFIX, location)
        for name in ("lock-frontend", "lock"):
            put(root / "var/lib/dpkg" / name, b"", 0o640)
        put(root / "var/lib/dpkg/status",
            f"Package: {deb.NAME}\nStatus: install ok installed\nArchitecture: arm64\n"
            f"Version: {deb.version(version, 'debian13')}\n\n".encode())

    def _apply(self, root, request, version=None):
        previous = root / rt.PREFERENCE
        before = p.digest(previous.read_bytes()) if previous.exists() else None
        original = record(root)
        args = dict(previous=before, request=request, version=version)
        plan = p.canonical(nb.execute(root, OWNER, MANIFEST, rt.preference(request).source, **args))
        self.assertEqual(record(root), original)
        result = nb.execute(root, OWNER, MANIFEST, "apply", input_bytes=plan, digest=p.digest(plan))
        self.assertEqual(result["scope"], "next-boot")
        self.assertEqual(previous.read_bytes(), request)
        return plan

    def _reboot(self, root):
        # Only the fixture changes generation. Retain the old tree and digest.
        with tempfile.TemporaryDirectory(dir=root.parent) as temp:
            for path in (rt.SELECTED, rt.SELECTION_LOCK):
                (root / path).rename(Path(temp) / Path(path).name)

    def test_change_package_while_running_then_back_out(self):
        with lifecycle() as (root, _):
            shutil.copytree(self.current / deb.PREFIX, root / rt.BOOT)
            deploy(root)
            provide_units(root)
            safe = update.request("boot", True)
            old = update.request("package", True, pin=release.BASE, fallback="refuse")
            new = update.request("package", True, pin=MANIFEST, fallback="refuse")
            put(root / rt.DEFAULT, safe)
            put(root / rt.PREFERENCE, old, 0o600)
            self._install(root, self.base, release.previous.UPDATED_MM)
            first = rt.snapshot(root, OWNER, MANIFEST, MEDIA, rt.choice(root, OWNER))
            before = record(root / "run")
            state = record(root / "var/lib/a22x-modem")
            plan = self._apply(root, safe)
            self._install(root, self.current, release.VERSION)
            with self.assertRaises(p.Refused):
                nb.execute(root, OWNER, MANIFEST, "restore", input_bytes=plan, digest=p.digest(plan))
            self.assertEqual((root / rt.PREFERENCE).read_bytes(), safe)
            self.assertEqual(rt.verify_snapshot(root / rt.SELECTED, OWNER, MEDIA, boot_pin=MANIFEST), first)
            self._apply(root, new, release.VERSION)
            self.assertEqual(record(root / "run"), before)
            self._reboot(root)
            chosen = rt.snapshot(root, OWNER, MANIFEST, MEDIA, rt.choice(root, OWNER))
            self.assertEqual(chosen["userspace_schema"], p.SCHEMA_V2)
            self.assertEqual(chosen["source"], "package")
            before = record(root / "run")
            self._apply(root, safe)
            self._install(root, self.base, release.previous.UPDATED_MM)
            self._apply(root, old, release.previous.UPDATED_MM)
            self.assertEqual(record(root / "run"), before)
            self.assertEqual(record(root / "var/lib/a22x-modem"), state)
            self._reboot(root)
            self.assertEqual(rt.snapshot(root, OWNER, MANIFEST, MEDIA, rt.choice(root, OWNER)), first)


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "--archives":
        if len(sys.argv) != 5:
            raise SystemExit("use --archives R4 INPUTS R5")
        ARCHIVES = tuple(map(Path, sys.argv[2:]))
        sys.argv[1:] = []
    unittest.main()
