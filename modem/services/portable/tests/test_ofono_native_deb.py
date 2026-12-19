# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify v1 selection and an optional extracted ARM64 adapter without running it."""
import os
from pathlib import Path
import shutil
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import ofono_native_deb as native
import payload as p
import runtime as rt
import runtime_update as update
from test_debian_update import OWNER, install_image, lifecycle, make, put, record

ARTIFACTS = None
NATIVE_ENTRY = Path("libexec/a22x-ofono") / native.BINARY
PYTHON_ENTRY = "lib/a22x-modem/a22x-ofono.py"


class SelectorV1(unittest.TestCase):
    def test_explicit_interpreters(self):
        self.assertEqual(p.ABI, "a22x-16609-n084-inbox2-v1")
        self.assertEqual(p.SCHEMA, "a22x-userspace-v1")
        self.assertEqual(len(p.FILES), 35)
        self.assertIn(PYTHON_ENTRY, p.FILES)
        self.assertNotIn(str(NATIVE_ENTRY), p.FILES)
        for unit, flags, filename in (("a22x-ofono", "-IBu", PYTHON_ENTRY),
                                      ("a22x-modemd", "-Bsu", p.ENTRY)):
            path = HERE.parent / "units" / (unit + ".service")
            commands = [s for s in path.read_text().splitlines() if s.startswith("ExecStart=")]
            self.assertEqual(commands,
                             [f"ExecStart=/usr/bin/python3 {flags} /{rt.SELECTED}/{filename}"])

    def test_preference_has_no_native_choice(self):
        normal = p.decode(update.request("package", True, pin="1" * 64, fallback="refuse"))
        for change, reason in (({"ofono": "native"}, "invalid-ofono-choice"),
                               ({"ofono": {"adapter": "rust"}}, "invalid-ofono-choice"),
                               ({"ofono_native": True}, "invalid-package-choice")):
            with self.subTest(change=change), self.assertRaisesRegex(p.Refused, reason):
                rt.preference(p.canonical({**normal, **change}))
        with self.assertRaisesRegex(p.Refused, "standalone-not-selected"):
            rt.preference(native.component(b"test"))

    def test_021_same_inventory_only(self):
        with lifecycle() as (root, _):
            staged = root.parent / "staging"
            pin = make(staged, "0.2.1")
            provider = root / rt.PACKAGE
            shutil.copytree(staged / rt.PACKAGE, provider)
            image = p.verify(provider, pin, owner=OWNER)
            install_image(root / rt.BOOT, image)
            put(root / rt.PREFERENCE, update.request("package", True, pin=pin, fallback="refuse"))
            # An independently installed component is outside the v1 provider.
            put(root / native.MANIFEST, native.component(b"test"))
            put(root / native.ROOT / native.BINARY, b"test")
            # Even additional files in the source are outside the v1 inventory.
            put(provider / NATIVE_ENTRY, b"test")
            media = {name: b"synthetic" for name in p.MEDIA}
            status = rt.snapshot(root, OWNER, pin, media, rt.choice(root, OWNER))
            selected = root / rt.SELECTED
            self.assertEqual(status["source"], "package")
            self.assertEqual(status["version"], "0.2.1")
            self.assertTrue(status["ofono"])
            self.assertEqual((selected / "ofono.enabled").read_bytes(), b"1\n")
            self.assertFalse((selected / NATIVE_ENTRY).exists())
            self.assertFalse((selected / "ofono.native").exists())
            self.assertEqual((selected / PYTHON_ENTRY).read_bytes(), image.files[PYTHON_ENTRY])
            self.assertEqual(rt.verify_snapshot(selected, OWNER, media, boot_pin=pin), status)
            put(selected / "ofono.native", b"1\n")
            with self.assertRaisesRegex(p.Refused, "snapshot-extra"):
                rt.verify_snapshot(selected, OWNER, media, boot_pin=pin)
            manifest = p.decode(image.manifest)
            manifest["files"][str(NATIVE_ENTRY)] = p.record(b"test")
            augmented = p.canonical(manifest)
            put(provider / p.MANIFEST, augmented)
            with self.assertRaisesRegex(p.Refused, "payload-mismatch"):
                p.verify(provider, p.digest(augmented), owner=OWNER)


class Packaging(unittest.TestCase):
    def test_explicit_release_profiles(self):
        self.assertEqual(native.VERSION, "0.1.0")
        for version in ("0.1.0", "0.1.1"):
            source, pin, size = native.profile(version)
            self.assertTrue(p.sha(pin))
            self.assertGreater(size, 0)
            manifest = p.decode(native.component(b"test", version=version))
            self.assertEqual(manifest["version"], version)
            self.assertEqual(manifest["source_commit"], source)
            self.assertFalse(manifest["automatic_activation"])
        self.assertNotEqual(native.profile("0.1.0")[1], native.profile("0.1.1")[1])
        for wrong in ("0.1.1-1", "0.1.0~rc1", "latest", "../0.1.1", False, []):
            with self.subTest(version=wrong), self.assertRaisesRegex(p.Refused, "unknown-ofono-version"):
                native.component(b"test", version=wrong)

    def test_versioned_tree_has_one_executable(self):
        root = native.ROOT.parent / "0.1.1"
        data = {k: b"test" for k in (root / native.BINARY, root / native.MANIFEST.name,
                                    native.EXAMPLE, native.DOC / "copyright",
                                    native.DOC / "README.uk.md")}
        release, contents, _, modes = native.layout(data, version="0.1.1")
        self.assertEqual(release, "0.1.1-1~debian13")
        self.assertIn(b"Version: 0.1.1-1~debian13\n", contents[Path("DEBIAN/control")])
        self.assertEqual([k for k, v in modes.items() if v & 0o111], [root / native.BINARY])
        with self.assertRaisesRegex(p.Refused, "component-inventory"):
            native.layout(data)
        with self.assertRaisesRegex(p.Refused, "unknown-ofono-prerelease"):
            native.layout(data, prerelease=True, version="0.1.1")

    def test_passive_inventory(self):
        data = {k: b"test" for k in (native.ROOT / native.BINARY, native.MANIFEST,
                                    native.EXAMPLE, native.DOC / "copyright",
                                    native.DOC / "README.uk.md")}
        release, contents, directories, modes = native.layout(data)
        prior, old, _, _ = native.layout(data, prerelease=True)
        self.assertEqual(release, "0.1.0-1~debian13")
        self.assertEqual(prior, release + "~rc1")
        self.assertEqual({name for name in contents if contents[name] != old[name]},
                         {Path("DEBIAN/control")})
        self.assertEqual({name for name, mode in modes.items() if mode & 0o111},
                         {native.ROOT / native.BINARY})
        for path in set(contents) | directories:
            self.assertTrue(path.parts[0] in ("usr", "DEBIAN"))
            self.assertFalse(path.is_relative_to(rt.PACKAGE))
        for unexpected in ("DEBIAN/postinst", "usr/lib/systemd/system/a22x-ofono.service",
                           "etc/a22x/runtime.json", "usr/share/dbus-1/system.d/a22x.conf"):
            with self.subTest(unexpected=unexpected), self.assertRaisesRegex(
                    p.Refused, "component-inventory"):
                native.layout({**data, Path(unexpected): b"test"})

    def test_component_requires_future_selector(self):
        manifest = p.decode(native.component(b"test"))
        self.assertFalse(manifest["automatic_activation"])
        self.assertFalse(manifest["selectable_by_userspace_v1"])
        self.assertTrue(manifest["requires"]["explicit_selection"])
        self.assertEqual(manifest["requires"]["only_provider"], "org.ofono")
        self.assertEqual(manifest["requires"]["authority_version"], 1)
        self.assertEqual(manifest["requires"]["authority"], "org.a22x.ModemAuthority1")
        self.assertEqual(set(manifest["files"]), {native.BINARY})

    def test_bad_source_cannot_create_output(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            for name in native.PINS:
                put(root / name, b"wrong")
            with self.assertRaisesRegex(p.Refused, "wrong-component-input"):
                native.package(root, root / "output", owner=OWNER, create=True)
            self.assertFalse((root / "output").exists())


class VerifiedArtifacts(unittest.TestCase):
    def setUp(self):
        if ARTIFACTS is None:
            self.skipTest("pass --archives INPUTS FINAL_EXTRACT RC_EXTRACT")
        self.inputs, self.final, self.prior = ARTIFACTS

    def test_actual_pair_and_version(self):
        for extracted, pre in ((self.final, False), (self.prior, True)):
            report = native.package(self.inputs, extracted, owner=OWNER, prerelease=pre)
            self.assertEqual(report["files"], 5)
            self.assertEqual(report["binary_sha256"], native.PINS[native.BINARY])
            self.assertFalse(report["automatic_activation"])
            with self.assertRaisesRegex(p.Refused, "changed-component"):
                native.package(self.inputs, extracted, owner=OWNER, prerelease=not pre)
        self.assertEqual(record(self.final / "usr").keys(), record(self.prior / "usr").keys())
        for name in record(self.final / "usr"):
            self.assertEqual((self.final / "usr" / name).read_bytes(),
                             (self.prior / "usr" / name).read_bytes())

    def test_every_pin_required(self):
        for key in native.PINS:
            with self.subTest(key=key), tempfile.TemporaryDirectory() as work:
                source = Path(work) / "sources"
                shutil.copytree(self.inputs, source)
                put(source / key, b"changed")
                with self.assertRaisesRegex(p.Refused, "wrong-component-input"):
                    native.package(source, self.final, owner=OWNER)

    def test_passive_files_and_modes(self):
        controls = Path("DEBIAN/control")
        binary = native.ROOT / native.BINARY

        def link_manifest(folder):
            manifest = folder / native.MANIFEST
            other = manifest.rename(folder.parent / "other")
            manifest.symlink_to(other)

        cases = (
            ("postinst", lambda d: put(d / "DEBIAN/postinst", b"exit", 0o755)),
            ("unit", lambda d: put(d / "usr/lib/systemd/system/a22x-ofono.service", b"extra")),
            ("mode", lambda d: (d / native.EXAMPLE).chmod(0o755)),
            ("owner-executable", lambda d: (d / binary).chmod(0o644)),
            ("library-dir", lambda d: (d / native.ROOT).chmod(0o775)),
            ("control", lambda d: put(d / controls, b"other")),
            ("manifest", lambda d: put(d / native.MANIFEST, b"{}")),
            ("binary", lambda d: put(d / binary, b"other", 0o755)),
            ("hardlink", lambda d: os.link(d / binary, d.parent / "other")),
            ("symlink", link_manifest),
        )
        for case, edit in cases:
            with self.subTest(case=case), tempfile.TemporaryDirectory() as work:
                candidate = Path(work) / "review"
                shutil.copytree(self.final, candidate)
                edit(candidate)
                with self.assertRaises(p.Refused):
                    native.package(self.inputs, candidate, owner=OWNER)

    def test_no_overwrite(self):
        with tempfile.TemporaryDirectory() as work:
            destination = Path(work) / "staging"
            native.package(self.inputs, destination, owner=OWNER, create=True)
            before = record(destination)
            with self.assertRaises(FileExistsError):
                native.package(self.inputs, destination, owner=OWNER, create=True)
            self.assertEqual(record(destination), before)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--archives"]:
        if len(sys.argv) != 5:
            raise SystemExit("--archives INPUTS FINAL_EXTRACT RC_EXTRACT")
        ARTIFACTS = tuple(Path(value) for value in sys.argv[2:])
        del sys.argv[1:]
    unittest.main()
