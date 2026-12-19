# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify explicit opt-in and refusal on generated, inert files. No system access."""
import sys
from itertools import product
from pathlib import Path
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
from test_mm_inbox import (MEDIA, OWNER, RUST, bench, dispatch, elf, nb, p, put, rt,
                           snapshot, update)
import mm_native_deb as release


def request(source, package, component, data=True, inbox=True):
    extra = dict(pin=package, fallback="refuse") if source == "package" else {}
    return update.request(source, False, mm_native_sha256=component,
                          mm_inbox_native=inbox, mm_data_native=data, **extra)


class Data(unittest.TestCase):
    def test_exact_selector_pairs_for_safe_and_mm_08(self):
        current = tuple(p.digest(Path(source).read_bytes()) for source in (rt.__file__, p.__file__))
        old = (
            ("837ffd46f28b695a6c4597098c0741a541ab3ebff40576963b31afcfd6ab481e",
             "dd050f3483f2a730e94cd11b4fb8d64d399d20dce1cf77edd433464a986a798a"),
            ("32e73a4edabf3f8401d0712c39882b40b01d988f48e8e6ccfea7aaaedae78c6f",
             "dd050f3483f2a730e94cd11b4fb8d64d399d20dce1cf77edd433464a986a798a"),
        )
        self.assertEqual(nb.USSD_SELECTORS, old)
        for pair in (*old, current):
            with self.subTest(pair=pair):
                self.assertTrue(nb.selector_supports(pair, current, False, None))
                self.assertTrue(nb.selector_supports(pair, current, True, p.MM_USSD))
                self.assertEqual(nb.selector_supports(pair, current, True, p.MM_08), pair == current)
                self.assertFalse(nb.selector_supports(pair, current, True, "0.1.6"))
                self.assertFalse(nb.selector_supports(pair, current, True, "0.1.7"))
                for unknown in ((pair[0], "0"*64), ("0"*64, pair[1])):
                    self.assertFalse(nb.selector_supports(unknown, current, False, None))
                    self.assertFalse(nb.selector_supports(unknown, current, True, p.MM_08))
        self.assertFalse(nb.selector_supports(nb.PREVIOUS_MM_V2, current, True, p.MM_USSD))
        self.assertFalse(nb.selector_supports(nb.PREVIOUS_MM_V2, current, True, p.MM_08))
        for version in ("0.1.6", "0.1.7"):
            with self.assertRaisesRegex(p.Refused, "mm-component-version"):
                p.mm_descriptor(elf("unreleased"), "3"*40, "4"*64, version=version)

    def test_reject_held_dtmf_service_when_relabelled(self):
        source = "5971aa1a74b166c0f7caa3ee2eef68db988d91d7"
        self.assertEqual(p.REVOKED_DTMF_SERVICE,
                         "66065a9592e8a503ee577dc8012c6896af46c3a4a99fe9bfca62d704003b802f")
        candidate = elf("inert manager")
        for version in (p.MM_USSD, p.MM_08):
            with self.assertRaisesRegex(p.Refused, "revoked-mm-binary"):
                p.mm_descriptor(candidate, source, "4"*64, version=version)
            with patch.object(p, "REVOKED_DTMF_SERVICE", p.digest(candidate)):
                with self.assertRaisesRegex(p.Refused, "revoked-mm-binary"):
                    p.mm_descriptor(candidate, "3"*40, "4"*64, version=version)

    def test_mm_08_does_not_opt_in_to_additional_operations(self):
        for source in ("boot", "package"):
            with self.subTest(source=source), bench(p.MM_08) as (root, boot, package, pins):
                raw = request(source, package, pins[source])
                obj = p.decode(raw)
                for key in ("mm_cs_multi", "mm_mode_read"):
                    for value in (True, False, None):
                        with self.assertRaises(p.Refused):
                            rt.preference(p.canonical({**obj, key: value}))
                state = snapshot(root, boot, raw)
                folder = root / rt.SELECTED
                self.assertIs(state["ofono"], False)
                for key, name in (("mm_cs_multi", "mm.cs.multi"), ("mm_mode_read", "mm.mode.read")):
                    self.assertNotIn(key, state)
                    extra = folder / name
                    self.assertFalse(extra.exists())
                    put(extra, b"1\n", 0o644)
                    with self.assertRaises(p.Refused):
                        rt.verify_snapshot(folder, OWNER, MEDIA, boot_pin=boot)
                    extra.unlink()
                self.assertEqual(rt.verify_snapshot(folder, OWNER, MEDIA, boot_pin=boot), state)

    def test_explicit_pair_select_verify_restore(self):
        for version, source in product(p.MM_DATA_VERSIONS, ("boot", "package")):
            with self.subTest(version=version, source=source), bench(version) as (root, boot, package, pins):
                raw = request(source, package, pins[source])
                self.assertIs(update.describe(raw)["mm_data_native"], True)
                self.assertEqual(nb.installed_version(root, OWNER, version, manager=True),
                                 version + "-1~debian13")
                state = snapshot(root, boot, raw)
                self.assertEqual(state, rt.mm_receipt(source, state["version"], state["manifest_sha256"],
                                                       pins[source], inbox=True, data=True))
                folder = root / rt.SELECTED
                self.assertEqual(rt.verify_snapshot(folder, OWNER, MEDIA, boot_pin=boot), state)
                for marker in (rt.MM_MARKER, rt.INBOX_MARKER, rt.DATA_MARKER):
                    self.assertEqual((folder / marker).read_bytes(), b"1\n")
                    self.assertEqual((folder / marker).stat().st_mode & 0o7777, 0o644)
                self.assertEqual(dispatch.command(rt, root, OWNER, store_check=lambda: None), RUST)
                self.assertFalse((folder / "ofono.enabled").exists())
                # Exercise the next synthetic boot without modifying the old snapshot.
                folder.rename(root / "old-selection")
                (root / rt.SELECTION_LOCK).rename(root / "old-digest")
                prior = snapshot(root, boot, update.request("boot", True))
                self.assertNotIn("mm_data_native", prior)
                self.assertFalse((folder / rt.DATA_MARKER).exists())
                self.assertTrue((folder / "ofono.enabled").exists())

    def test_missing_or_unexpected_feature(self):
        for version in p.MM_RELEASES:
            with self.subTest(version=version), bench(version) as (root, boot, package, pins):
                raw = request("package", package, pins["package"],
                              data=None if version in p.MM_DATA_VERSIONS else True)
                with self.assertRaises(p.Refused):
                    snapshot(root, boot, raw)
                self.assertFalse((root / rt.SELECTED).exists())
        with bench(p.MM_DATA) as (_, _, package, pins):
            original = p.decode(request("package", package, pins["package"]))
            for key in ("mm_native_sha256", "mm_inbox_native"):
                with self.assertRaises(p.Refused):
                    rt.preference(p.canonical({k: v for k, v in original.items() if k != key}))
            for bad in (False, 1, None, "true", [], {}):
                with self.subTest(value=bad), self.assertRaises(p.Refused):
                    rt.preference(p.canonical({**original, "mm_data_native": bad}))
            for change in ({"fallback": "boot"}, {"ofono": True}, {"ofono_native_sha256": "0"*64}):
                with self.assertRaises(p.Refused):
                    rt.preference(p.canonical({**original, **change}))

    def test_verify_requires_marker_and_metadata(self):
        with bench(p.MM_DATA) as (root, boot, package, pins):
            snapshot(root, boot, request("package", package, pins["package"]))
            folder = root / rt.SELECTED
            marker = folder / rt.DATA_MARKER
            for value, mode in ((b"1", 0o644), (b"1\n", 0o600), (b"0\n", 0o644)):
                put(marker, value, mode)
                with self.assertRaises(p.Refused):
                    rt.verify_snapshot(folder, OWNER, MEDIA, boot_pin=boot)
            marker.unlink()
            with self.assertRaises((FileNotFoundError, p.Refused)):
                dispatch.command(rt, root, OWNER, store_check=self.fail, generation_check=self.fail)
            marker.symlink_to(rt.INBOX_MARKER)
            with self.assertRaises((OSError, p.Refused)):
                rt.verify_snapshot(folder, OWNER, MEDIA, boot_pin=boot)

    def test_revoked_manager_and_mismatched_debian_packages(self):
        fake = elf("inert data owner")
        with self.assertRaisesRegex(p.Refused, "revoked-mm-binary"):
            p.mm_descriptor(fake, p.REVOKED_DATA_SOURCE, "4"*64, version=p.MM_DATA)
        with patch.object(p, "REVOKED_DATA_BINARIES", {p.digest(fake)}):
            with self.assertRaisesRegex(p.Refused, "revoked-mm-binary"):
                p.mm_descriptor(fake, "3"*40, "4"*64, version=p.MM_DATA)
        with bench(p.MM_DATA) as (root, _, _, _):
            with self.assertRaisesRegex(p.Refused, "wrong-debian-version"):
                nb.installed_version(root, OWNER, p.MM_INBOX, manager=True)
        required = set(release.AUDIO_DEPENDS) | {"iproute2", "iptables", "mobile-broadband-provider-info"}
        self.assertEqual(set(release.DATA_DEPENDS), required)
        for version in p.MM_DATA_VERSIONS:
            control = release.control(1, version=version)
            self.assertIn(f"Version: {version}-1~debian13\n".encode(), control)
            self.assertIn(("Depends: " + ", ".join(release.DATA_DEPENDS) + "\n").encode(), control)
            self.assertNotIn(b"network-manager", control)
            with bench(version) as (root, _, _, _):
                for other in p.MM_DATA_VERSIONS:
                    if other != version:
                        with self.assertRaisesRegex(p.Refused, "wrong-debian-version"):
                            nb.installed_version(root, OWNER, other, manager=True)


if __name__ == "__main__":
    unittest.main()
