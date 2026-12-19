# SPDX-License-Identifier: GPL-2.0-or-later
"""Review passive .8/.9 Debian trees and next-boot decisions in disposable roots."""
import argparse
from pathlib import Path
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import test_userspace_rust8 as t
from test_userspace_rust8 import (OWNER, PINS, VERSIONS, COMPONENTS, PROFILES, nb, rt, deb, p,
                                  put, record, cold, request, register, laboratory)

ARCHIVES = WRITER = PREVIOUS = None


def plan(root, boot, index, profile, *, raw=None):
    if raw is None:
        raw = request("package", profile, index)
    return nb.execute(root, OWNER, PINS[boot], "package", previous=None,
                      request=raw, version=VERSIONS[index])


class Adjacent(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if ARCHIVES is None or WRITER is None:
            raise unittest.SkipTest("use --archives EIGHT NINE --writer WRITER --previous-selector PAYLOAD")
        for index, folder in ARCHIVES.items():
            COMPONENTS[index].verify(folder, owner=OWNER)
        if PREVIOUS is not None:
            assert p.digest(PREVIOUS.read_bytes()) == nb.PREVIOUS_MM_V2[1]

    def test_exact_delta(self):
        old, new = (p.verify(folder / deb.PREFIX, PINS[n], owner=OWNER)
                    for n, folder in ARCHIVES.items())
        self.assertEqual(len(new.files), 34)
        self.assertEqual(new.files, old.files)
        self.assertEqual(p.decode(new.manifest), {**p.decode(old.manifest), "version": VERSIONS[9]})
        modes = deb.data_modes(deb.BUNDLE_DOCUMENTS, native=True, schema=p.SCHEMA_V2, bundle=True)
        self.assertEqual(len(modes), 45)
        changed = {path for path in modes if
                   (ARCHIVES[8] / path).read_bytes() != (ARCHIVES[9] / path).read_bytes()}
        expected = {deb.PREFIX / name for name in (*p.MM_FILES, *p.NATIVE_FILES, p.MANIFEST)}
        self.assertEqual(changed, expected | {deb.DOCS / "PROFILES.uk.md"})
        for index, folder in ARCHIVES.items():
            other = 9 if index == 8 else 8
            self.assertEqual(list((folder / "DEBIAN").iterdir()), [folder / "DEBIAN/control"])
            ctrl = (folder / "DEBIAN/control").read_bytes()
            self.assertEqual(ctrl.count(b"Conflicts: a22x-modemd-native\n"), 1)
            self.assertNotIn(b"Replaces:", ctrl)
            self.assertNotIn(b"Provides:", ctrl)
            for wrong in ("ofono", "mm"):
                owner = COMPONENTS[other if wrong == "ofono" else index].COMPONENT
                manager = COMPONENTS[other if wrong == "mm" else index].MANAGER
                with self.subTest(index=index, mismatched=wrong), self.assertRaisesRegex(
                        p.Refused, "wrong-bundle-pins"):
                    deb.check(folder, PINS[index], "debian13", owner=OWNER,
                              ofono_native_sha256=owner, mm_native_sha256=manager)

    def test_cannot_mix_components_or_add_maintainer_script(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work) / "bundle"
            shutil.copytree(ARCHIVES[9], folder)
            for rel in (*p.MM_FILES, *p.NATIVE_FILES):
                path = folder / deb.PREFIX / rel
                original = path.read_bytes()
                path.write_bytes((ARCHIVES[8] / deb.PREFIX / rel).read_bytes())
                with self.subTest(replaced=rel), self.assertRaises(p.Refused):
                    t.newer.verify(folder, owner=OWNER)
                path.write_bytes(original)
            put(folder / "DEBIAN/postinst", b"unexpected", 0o755)
            with self.assertRaisesRegex(p.Refused, "non-passive-debian-package"):
                t.newer.verify(folder, owner=OWNER)

    def test_dpkg_and_component_ownership(self):
        with laboratory(ARCHIVES, WRITER, 8, 9) as root:
            cold(root, 8)
            snapshot = record(root / "run")
            register(root, 9, conflict=True)
            with self.assertRaisesRegex(p.Refused, "ambiguous-mm-package"):
                plan(root, 8, 9, "mm")
            register(root, 9)
            for profile, key in (("mm", "mm_native_sha256"), ("ofono", "ofono_native_sha256")):
                data = p.decode(request("package", profile, 9))
                data[key] = p.decode(request("package", profile, 8))[key]
                with self.subTest(profile=profile), self.assertRaisesRegex(p.Refused, "wrong-bundle-pins"):
                    plan(root, 8, 9, profile, raw=p.canonical(data))
                self.assertEqual(plan(root, 8, 9, profile)["next"][key],
                                 p.decode(request("package", profile, 9))[key])
            raw = p.decode(request("package", "mm", 9))
            for override in ({"ofono": True}, {"ofono_native_sha256": t.newer.COMPONENT},
                             {"fallback": "boot"}, {"mm_cs_multi": True}):
                with self.subTest(override=override), self.assertRaises(p.Refused):
                    plan(root, 8, 9, "mm", raw=p.canonical({**raw, **override}))
            self.assertEqual(record(root / "run"), snapshot)
            self.assertFalse((root / rt.PREFERENCE).exists())

    def test_previous_selector_allows_existing_profiles_only(self):
        if PREVIOUS is None:
            self.skipTest("supply the checked previous payload.py to test provider compatibility")
        for index in ARCHIVES:
            with self.subTest(package=index), laboratory(ARCHIVES, WRITER, 8, index) as root:
                helper = root / rt.BOOT / "libexec/payload.py"
                put(helper, PREVIOUS.read_bytes())
                cold(root, 8)
                for profile in PROFILES:
                    if index == 9 and profile == "mm":
                        with self.assertRaisesRegex(p.Refused, "v2-needs-selector"):
                            plan(root, 8, index, profile)
                    else:
                        self.assertEqual(plan(root, 8, index, profile)["debian_version"],
                                         deb.version(VERSIONS[index], "debian13"))
                put(helper, PREVIOUS.read_bytes() + b"\n")
                with self.assertRaisesRegex(p.Refused, "v2-needs-selector"):
                    plan(root, 8, index, "python")
                self.assertFalse((root / rt.PREFERENCE).exists())

    def test_changed_state_before_apply_preserved(self):
        hazards = [*((value, "ofono-transition-pending") for value in rt.NATIVE_LOCKS),
                   *((value, "store-transition-pending") for value in rt.STORE_LOCKS),
                   (rt.MM_STATE + "/pending.operation", "mm-transition-pending"),
                   (rt.MM_STATE + "/inbox.v1/unknown", "mm-transition-pending")]
        for rel, error in hazards:
            with self.subTest(rel=rel), laboratory(ARCHIVES, WRITER, 9, 9) as root:
                cold(root, 9)
                allowed = p.canonical(plan(root, 9, 9, "mm"))
                path = root / rel
                put(path, b"", 0o600)
                if rel.startswith(rt.MM_STATE + "/"):
                    (root / rt.MM_STATE).chmod(0o700)
                    path.parent.chmod(0o700)
                original = record(root)
                with self.assertRaisesRegex(p.Refused, error):
                    nb.execute(root, OWNER, PINS[9], "apply", input_bytes=allowed,
                               digest=p.digest(allowed))
                self.assertEqual(record(root), original)
                self.assertFalse((root / rt.PREFERENCE).exists())

    def test_safe_cold_roundtrips(self):
        t.roundtrips(self, ARCHIVES, WRITER, 8, 9)


if __name__ == "__main__":
    if not sys.flags.isolated or not sys.flags.dont_write_bytecode or not __debug__:
        raise SystemExit("use python3 -IB")
    if "--archives" in sys.argv:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--archives", nargs=2, type=Path, required=True)
        parser.add_argument("--writer", type=Path, required=True)
        parser.add_argument("--previous-selector", type=Path, required=True)
        args, sys.argv[1:] = parser.parse_known_args()
        ARCHIVES = dict(zip((8, 9), args.archives, strict=True))
        WRITER, PREVIOUS = args.writer, args.previous_selector
    unittest.main()
