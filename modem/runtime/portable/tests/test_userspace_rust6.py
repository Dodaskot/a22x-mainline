# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify only the two public userspace layers. No boot image or service starts."""
from pathlib import Path
import os
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE))
import build_boot as builder
import userspace_rust6 as release
from userspace_rust6 import p, deb

OWNER = os.geteuid()


class Proof(unittest.TestCase):
    def test_explicit_pair_table(self):
        self.assertEqual(builder.common.PROFILES[release.BASE], (release.BASE_PIN, builder.common.SIM_011))
        self.assertEqual(builder.common.PROFILES[release.VERSION], (release.PIN, builder.common.SIM_011))
        self.assertEqual(builder.PAIRS[release.BASE], (release.BASE_COMPONENT, builder.OFONO_ELF_011))
        self.assertEqual(builder.PAIRS[release.VERSION], (release.COMPONENT, release.BINARY))
        self.assertEqual(p.digest((HERE / "units/a22x-ofono-native.service.in").read_bytes()),
                         release.TEMPLATE)

    def test_both_pins_mandatory(self):
        for version in (release.BASE, release.VERSION):
            descriptor, binary = builder.PAIRS[version]
            image = p.Payload(version, b"manifest", {})
            for component, elf in ((descriptor, "0"*64), ("1"*64, binary)):
                with (self.subTest(version=version, component=component),
                      patch.object(p, "verify", return_value=image),
                      patch.object(builder.common, "validate_runtime", return_value=image),
                      patch.object(p, "native_ofono", return_value={p.NATIVE_BINARY: b"inert"}),
                      patch.object(p, "digest", return_value=elf),
                      self.assertRaisesRegex(p.Refused, "unknown-runtime-pair")):
                    builder.paired_payload(Path("/synthetic"), "0"*64, component)


@unittest.skipUnless(os.environ.get("A22X_RUST6_REVIEW"), "supply the isolated release directory")
class Artifacts(unittest.TestCase):
    def setUp(self):
        review = Path(os.environ["A22X_RUST6_REVIEW"])
        self.base = review / "base"
        self.inputs = review / "inputs"
        self.package = review / "review"
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_same_base_and_passive_payload(self):
        self.assertEqual(release.verify(self.package, owner=OWNER),
                         "a22x-modem-userspace_0.2.1+rust.6-4~debian13_arm64.deb")
        previous, legacy = builder.paired_payload(self.base / deb.PREFIX, release.BASE_PIN,
                                                   release.BASE_COMPONENT)
        current, latest = builder.paired_payload(self.package / deb.PREFIX, release.PIN,
                                                  release.COMPONENT)
        self.assertEqual(previous.files, current.files)
        self.assertEqual(len(current.files), 34)
        self.assertEqual(len(latest), 2)
        self.assertEqual(p.decode(latest[p.NATIVE_MANIFEST])["version"], "0.1.3")
        self.assertEqual(p.decode(legacy[p.NATIVE_MANIFEST])["version"], "0.1.1")
        self.assertEqual(p.decode(current.manifest),
                         {**p.decode(previous.manifest), "version": release.VERSION})
        self.assertEqual((self.package / "DEBIAN/control").read_bytes(),
                         (self.base / "DEBIAN/control").read_bytes().replace(release.BASE.encode(),
                                                                          release.VERSION.encode()))

    def test_cross_version_splice_and_rehashed_adapter_are_refused(self):
        for original, pin, foreign, descriptor in (
                (self.package, release.PIN, self.base, release.BASE_COMPONENT),
                (self.base, release.BASE_PIN, self.package, release.COMPONENT)):
            dest = self.root / original.name
            shutil.copytree(original / deb.PREFIX, dest)
            for key in p.NATIVE_FILES:
                shutil.copyfile(foreign / deb.PREFIX / key, dest / key)
            with self.assertRaisesRegex(p.Refused, "unknown-runtime-pair"):
                builder.paired_payload(dest, pin, descriptor)
            image = (dest / p.NATIVE_BINARY).read_bytes() + b"synthetic"
            row = p.decode((dest / p.NATIVE_MANIFEST).read_bytes())
            row["files"][release.previous.BINARY] = p.record(image)
            changed = p.canonical(row)
            (dest / p.NATIVE_MANIFEST).write_bytes(changed)
            (dest / p.NATIVE_BINARY).write_bytes(image)
            with self.assertRaisesRegex(p.Refused, "unknown-runtime-pair"):
                builder.paired_payload(dest, pin, p.digest(changed))

    def test_each_of_the_seven_inputs_is_pinned_before_staging(self):
        clone = self.root / "inputs"
        shutil.copytree(self.inputs, clone)
        for item in clone.iterdir():
            saved = item.read_bytes()
            item.write_bytes(saved + b"changed")
            with self.subTest(key=item.name), self.assertRaisesRegex(p.Refused, "unqualified-adapter-source"):
                release.stage(self.base, clone, self.root / "stage", owner=OWNER)
            self.assertFalse((self.root / "stage").exists())
            item.write_bytes(saved)


if __name__ == "__main__":
    unittest.main()
