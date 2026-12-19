# SPDX-License-Identifier: GPL-2.0-or-later
"""Review inactive ARM64 package trees only. Never invoke a provider or manager."""
from pathlib import Path
import shutil
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import integrated_deb as release
import ofono_native_deb as adapter
import sim_native_deb as collector
from test_debian_update import OWNER, deb, p, put, record

ARCHIVES = None
R3 = "908d436bbbfa365e593daee7b7904cdbc52577777e3f6c6c2c879f928ac56284"
R4 = "7b438e48c7d84b6949ccb8b7a0bf26f21a6423a9b50dfdbb76f2f20f1be2da1b"
ADAPTER = "0d6aa7f47f51050026cb916578818b253099c1afac76c0bcd35a0256e5f2019f"
CLI = collector.PINS[collector.BINARY]


class Profiles(unittest.TestCase):
    def test_default_and_pins(self):
        self.assertEqual(release.VERSION, "0.2.1+rust.2")
        self.assertEqual(release.PROFILES[release.VERSION], ("0.1.0", release.BASE_MM))
        self.assertEqual(release.PROFILES[release.MASKED], ("0.1.1", release.BASE_MM))
        self.assertEqual(release.PROFILES[release.UPDATED_MM], ("0.1.1", release.NEXT_MM))
        self.assertEqual(set(release.DOCUMENTS), set(deb.AUTHORITY_DOCUMENTS))
        self.assertNotEqual(release.NEXT_MM, release.BASE_MM)

    def test_refuse_unqualified_inputs_before_read(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            for profile, manager, reason in (
                ("latest", None, "unknown-userspace-profile"),
                ("0.2.1+rust.1", None, "unknown-userspace-profile"),
                (release.VERSION, folder, "unexpected-manager-input"),
                (release.MASKED, folder, "unexpected-manager-input"),
                (release.UPDATED_MM, None, "unexpected-manager-input"),
            ):
                with self.subTest(version=profile), self.assertRaisesRegex(p.Refused, reason):
                    release.stage(folder, folder, CLI, folder, folder / "output",
                                  owner=OWNER, version=profile, manager=manager)
                self.assertFalse((folder / "output").exists())


class Archives(unittest.TestCase):
    def setUp(self):
        if ARCHIVES is None:
            self.skipTest("pass --archives BASE INPUTS R2 R3 R4 STANDALONE")
        self.base, self.inputs, self.r2, self.r3, self.r4, self.standalone = ARCHIVES
        self.cli = self.r2 / deb.PREFIX / p.SIM
        self.mm = self.r4 / deb.PREFIX / p.DAEMON

    def test_component_identity_and_profiles(self):
        row = adapter.package(self.inputs, self.standalone, owner=OWNER, version="0.1.1")
        self.assertEqual(row["component_sha256"], ADAPTER)
        self.assertEqual(row["binary_sha256"], adapter.profile("0.1.1")[1])
        standalone = self.standalone / adapter.ROOT.parent / "0.1.1"
        for tree, pin in ((self.r3, R3), (self.r4, R4)):
            name = deb.check(tree, pin, "debian13", owner=OWNER, ofono_native_sha256=ADAPTER)
            self.assertTrue(name.startswith(deb.NAME + "_0.2.1+rust."))
            extra = p.native_ofono(tree / deb.PREFIX, ADAPTER, owner=OWNER)
            for filename, raw in extra.items():
                self.assertEqual((standalone / Path(filename).name).read_bytes(), raw)
        with self.assertRaisesRegex(p.Refused, "wrong-component-input"):
            adapter.package(self.inputs, self.standalone, owner=OWNER)
        with self.assertRaisesRegex(p.Refused, "ofono-component-digest"):
            p.native_ofono(self.r2 / deb.PREFIX, ADAPTER, owner=OWNER)

    def test_exact_delta(self):
        paths = deb.data_modes(deb.NATIVE_DOCUMENTS, native=True)
        for before, after, keys in (
                (self.r2, self.r3, {p.MANIFEST, *p.NATIVE_FILES}),
                (self.r3, self.r4, {p.MANIFEST, p.DAEMON})):
            changed = {path for path in paths if (before / path).read_bytes() != (after / path).read_bytes()}
            self.assertEqual(changed, {deb.PREFIX / key for key in keys})
            self.assertEqual(len(paths), 43)
            for folder in (before, after):
                self.assertEqual(set((folder / "DEBIAN").iterdir()), {folder / "DEBIAN/control"})

    def test_rebuild_each_profile_and_reject_mismatch(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            for name, mm, source, pin in ((release.MASKED, None, self.r3, R3),
                                           (release.UPDATED_MM, self.mm, self.r4, R4)):
                dest = root / name
                result = release.stage(self.base, self.cli, CLI, self.inputs, dest, owner=OWNER,
                                       version=name, manager=mm)
                self.assertEqual(result["manifest_sha256"], pin)
                self.assertEqual(result["ofono_native_sha256"], ADAPTER)
                self.assertEqual(set(record(source)), set(record(dest)))
                for path in record(source):
                    self.assertEqual((source / path).read_bytes(), (dest / path).read_bytes())
            with self.assertRaisesRegex(p.Refused, "wrong-manager-input"):
                release.stage(self.base, self.cli, CLI, self.inputs, root / "bad", owner=OWNER,
                              version=release.UPDATED_MM, manager=self.r3 / deb.PREFIX / p.DAEMON)
            with self.assertRaisesRegex(p.Refused, "wrong-component-input"):
                release.stage(self.base, self.cli, CLI, self.inputs, root / "bad", owner=OWNER)
            self.assertFalse((root / "bad").exists())

    def test_document_integrity(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            for document in release.DOCUMENTS:
                with self.subTest(document=document):
                    base = root / Path(document).name
                    shutil.copytree(self.base, base)
                    target = base / deb.DOCS / document
                    original = target.read_bytes()
                    # Preserve Installed-Size and modes, so only SHA can detect it.
                    put(target, bytes([original[0] ^ 1]) + original[1:])
                    with self.assertRaisesRegex(p.Refused, "wrong-document-input"):
                        release.stage(base, self.cli, CLI, self.inputs, root / "bad", owner=OWNER,
                                      version=release.MASKED)
                    self.assertFalse((root / "bad").exists())


if __name__ == "__main__":
    if sys.argv[1:2] == ["--archives"]:
        if len(sys.argv) != 8:
            raise SystemExit("--archives BASE INPUTS R2 R3 R4 STANDALONE")
        ARCHIVES = tuple(Path(value) for value in sys.argv[2:])
        del sys.argv[1:]
    unittest.main()
