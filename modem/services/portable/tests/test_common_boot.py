# SPDX-License-Identifier: GPL-2.0-or-later
"""Only synthetic input here. Tests exercise qualification before publication."""
import dataclasses
import lzma
import os
from pathlib import Path
import stat
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE))
import bootformat as bf
import common_boot as c
import payload as p


def elf(suffix):
    return b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + struct.pack(
        "<HHIQ", 3, 183, 1, 987) + bytes(32) + suffix


def make(files, version="1.0", schema=p.SCHEMA):
    return p.Payload(version, p.canonical({
        "schema": schema, "version": version, "requires": p.requirements(schema),
        "files": {k: p.record(v) for k, v in files.items()},
    }), files, schema)


class Carrier(unittest.TestCase):
    def setUp(self):
        self.temp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.source = self.temp / "src"
        files = {path: b"# fixture\n" for path in p.FILES}
        files[c.SIM] = elf(b"sim")
        files[p.BRIDGE] = elf(b"hfp")
        self.image = make(files)
        self.sim = p.digest(files[c.SIM])
        self.pin = p.digest(self.image.manifest)
        self.enterContext(patch.object(c, "PROFILES", {"1.0": (self.pin, self.sim)}))
        self.enterContext(patch.object(c, "HFP", p.digest(files[p.BRIDGE])))
        for rel, data in files.items():
            dest = self.source / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
        (self.source / p.MANIFEST).write_bytes(self.image.manifest)

    def verify(self, image):
        return c.validate_runtime(image, p.digest(image.manifest),
                                  p.digest(image.files[c.SIM]), self.source)

    def test_exact_input(self):
        self.assertEqual(self.verify(self.image), self.image)

    def test_exact_v2_elf_inventory(self):
        files = {path: self.image.files.get(path, b'') for path in p.FILES_V2}
        for path in p.ELF_V2:
            if path not in (p.BRIDGE, c.SIM):
                files[path] = elf(path.encode())
        image = make(files, schema=p.SCHEMA_V2)
        with patch.dict(c.PROFILES, {"1.0": (p.digest(image.manifest), self.sim)}):
            self.assertEqual(self.verify(image), image)
        for path in p.ELF_V2:
            bad = make({**files, path: b"#!/bin/sh\n"}, schema=p.SCHEMA_V2)
            with self.subTest(path=path), patch.dict(c.PROFILES, {
                    "1.0": (p.digest(bad.manifest), p.digest(bad.files[c.SIM]))}):
                with self.assertRaises(p.Refused):
                    self.verify(bad)
        extra = make({**files, p.KICK + ".py": b"old"}, schema=p.SCHEMA_V2)
        with self.assertRaisesRegex(p.Refused, "unqualified-userspace"):
            self.verify(extra)

    def test_self_signed_version_and_programs_rejected(self):
        for changed in (make(self.image.files, "private"),
                        make({**self.image.files, c.SIM: elf(b"other")}),
                        make({**self.image.files, p.BRIDGE: elf(b"alt")}),
                        make({**self.image.files, p.DAEMON: b"# new\n"})):
            with self.assertRaisesRegex(p.Refused, "unqualified-profile"):
                self.verify(changed)

    def test_required_paths_exact(self):
        for name in ("bin/physical-sim1.json", "device-binding", "media-stock.json",
                     "modules/runtime.ko", "conn/bt_addr", "../state", "/run/a22x"):
            with self.subTest(name=name), self.assertRaisesRegex(p.Refused, "unqualified-userspace"):
                self.verify(make({**self.image.files, name: b"ignored"}))
        with self.assertRaises(p.Refused):
            self.verify(make({k: v for k, v in self.image.files.items() if k != p.DAEMON}))
        with self.assertRaises(p.Refused):
            self.verify(dataclasses.replace(self.image, manifest=self.image.manifest + b"\n"))

    def test_local_files_never_staged(self):
        for rel in ("physical-sim1.json", "bin/extra", "lib/extra", "conn/bt_addr"):
            name = self.source / rel
            name.parent.mkdir(exist_ok=True, parents=True)
            name.write_bytes(b"fixture-private")
        verified = self.verify(p.verify(self.source, self.pin, owner=os.geteuid()))
        tree = c.common_tree(verified)
        regular = {k for k, item in tree.items() if stat.S_ISREG(item.mode)}
        self.assertEqual(regular, {f"run/a22x/{k}" for k in (*p.FILES, p.MANIFEST)})
        self.assertTrue(all(stat.S_ISREG(x.mode) or stat.S_ISDIR(x.mode) for x in tree.values()))
        self.assertNotIn(b"fixture-private", bf.pack_newc(tree))
        self.assertEqual(tree["run/a22x/" + c.SIM].mode, stat.S_IFREG | 0o755)
        self.assertEqual(tree["run/a22x/" + p.MANIFEST].mode, stat.S_IFREG | 0o644)
        packed, size = c.encode(tree)
        self.assertEqual(len(lzma.decompress(packed)), size)
        self.assertEqual(bf.unpack_newc(lzma.decompress(packed)), tree)

    def test_source_symlink_and_changed_script_refused(self):
        path = self.source / p.DAEMON
        path.write_bytes(b"# changed\n")
        with self.assertRaisesRegex(p.Refused, "unreviewed-script"):
            self.verify(self.image)
        path.unlink()
        path.symlink_to(self.source / p.ENTRY)
        with self.assertRaises(p.Refused):
            self.verify(self.image)

    def test_even_preapproved_input_has_local_checks(self):
        for name, data, error in (
                (c.SIM, elf(b"physical-sim1.json"), "personal-sim-proof"),
                (c.SIM, b"#!/usr/bin/env python3\n", "wrong-userspace-elf"),
                (p.DAEMON, b"# /home/fixture", "local-reference"),
                (p.DAEMON, b"# device-binding", "local-reference"),
                (p.DAEMON, b"# \x00", "unreviewed-script")):
            image = make({**self.image.files, name: data})
            (self.source / name).write_bytes(data)
            with self.subTest(name=name), patch.object(c, "PROFILES", {
                    "1.0": (p.digest(image.manifest), p.digest(image.files[c.SIM]))}):
                with self.assertRaisesRegex(p.Refused, error):
                    self.verify(image)

    def test_only_pinned_board_and_positive_limit(self):
        with self.assertRaisesRegex(p.Refused, "unqualified-board"):
            c.board(b"")
        with self.assertRaisesRegex(p.Refused, "unqualified-board"):
            c.board(bytes(bf.LIMIT))
        for limit in (-1, 0, True, bf.LIMIT+1):
            with self.assertRaisesRegex(p.Refused, "invalid-partition"):
                c.compose(b"", self.image, self.pin, self.sim, limit=limit)

    def test_hook_is_inactive_and_unambiguous(self):
        init = b"#!/bin/sh\n" + c.ANCHOR
        result = c.hook(init, self.pin)
        self.assertIn(self.pin.encode(), result)
        self.assertIn(b"missing-qualified-platform", result)
        for token in (b"systemctl", b"a22x-selected", b"/etc/", b"insmod"):
            self.assertNotIn(token, result)
        for blob, pin in ((init, "untrusted"), (b"", self.pin), (init * 2, self.pin)):
            with self.assertRaisesRegex(p.Refused, "bad-hook"):
                c.hook(blob, pin)

    def test_output_is_new_and_private(self):
        path = self.temp / "image"
        c.write_once(path, b"one")
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        with self.assertRaises(FileExistsError):
            c.write_once(path, b"two")
        self.assertEqual(path.read_bytes(), b"one")
        for bad in (Path("relative.img"), HERE / "do-not-create.img"):
            with self.assertRaisesRegex(p.Refused, "outside-repository"):
                c.write_once(bad, b"two")


if __name__ == "__main__":
    unittest.main()
