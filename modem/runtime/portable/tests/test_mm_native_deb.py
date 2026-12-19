# SPDX-License-Identifier: GPL-2.0-or-later
"""Passive package only. Synthetic inputs or a separately supplied, fixed file set."""
from pathlib import Path
import os
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import mm_native_deb as deb
from test_userspace_v2 import OWNER, elf, p, put


class NativePackage(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.inputs = self.root / "inputs"
        self.tree = self.root / "stage"
        self.pins = {}
        for name in deb.PINS:
            item = (elf("inert mm").ljust(988136, b".") if name == "a22x-modemd"
                    else b"MIT\n" if "dbus" in name else b"example\n")
            put(self.inputs / name, item)
            self.pins[name] = p.digest(item)

    def verify(self, *, create=False):
        return deb.package(self.inputs, self.tree, owner=OWNER, create=create)

    def test_production_digests_are_required(self):
        self.assertNotEqual(deb.PINS["a22x-modemd"], p.MM_REVOKED)
        with self.assertRaisesRegex(p.Refused, "unqualified-mm-input"):
            self.verify(create=True)
        self.assertFalse(self.tree.exists())

    def test_only_one_executable_and_no_service_or_hooks(self):
        with patch.object(deb, "PINS", self.pins):
            info = self.verify(create=True)
            self.assertEqual(self.verify(), info)
            self.assertEqual(info["files"], 4)
            self.assertIs(info["automatic_activation"], False)
            self.assertEqual(set(x.relative_to(self.tree) for x in self.tree.rglob("*")
                                 if x.is_file()), deb.FILES | {Path("DEBIAN/control")})
            self.assertEqual([x.relative_to(self.tree) for x in self.tree.rglob("*")
                              if x.is_file() and os.access(x, os.X_OK)], [deb.PROGRAM])
            descriptor = (self.tree / deb.MANIFEST).read_bytes()
            self.assertEqual(info["component_sha256"], p.digest(descriptor))
            self.assertEqual((self.tree / "DEBIAN/control").read_bytes().count(b"Depends:"), 1)
            for path in ("DEBIAN/postinst", "usr/share/dbus-1/system-services/extra.service",
                         "etc/a22x/runtime.json", "usr/lib/systemd/system/a22x-modemd.service"):
                with self.subTest(path=path):
                    target = self.tree / path
                    put(target, b"wrong")
                    with self.assertRaisesRegex(p.Refused, "non-passive-component"):
                        self.verify()
                    target.unlink()
                    while target.parent != self.tree and not any(target.parent.iterdir()):
                        target = target.parent
                        target.rmdir()
            self.assertEqual(self.verify(), info)

    def test_every_data_file_is_protected(self):
        with patch.object(deb, "PINS", self.pins):
            self.verify(create=True)
            for name in deb.FILES:
                path = self.tree / name
                original = path.read_bytes()
                path.write_bytes(original + b"bad")
                with self.subTest(name=name), self.assertRaises(p.Refused):
                    self.verify()
                path.write_bytes(original)
            self.verify()

    @unittest.skipUnless(os.environ.get("A22X_MM_CHECKED_INPUTS"), "exact local package inputs")
    def test_explicit_fixed_bytes(self):
        self.inputs = Path(os.environ["A22X_MM_CHECKED_INPUTS"])
        info = self.verify(create=True)
        self.assertEqual(self.verify(), info)
        self.assertEqual(info["component_sha256"],
                         "ef770e6197b8b4d2c8e0a7283b55dc258ce53a532566c5123ba10489a3d0ecab")


if __name__ == "__main__":
    unittest.main()
