# SPDX-License-Identifier: GPL-2.0-or-later
"""The store handover is exercised on inert bytes with no bus or device."""
from contextlib import contextmanager
from pathlib import Path
import os
import sys
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
from test_mm_dispatch import (OWNER, MEDIA, RUST, PYTHON, dispatch, laboratory, choose,
                              elf, nb, rt, p, put, update, record)

PROFILES = HERE.parent / "profiles/mm-inbox-v2"
WRITER = elf("inert writer")


@contextmanager
def bench(version=p.MM_INBOX, *, current=True):
    with laboratory() as (root, boot, package, _), patch.object(rt, "WRITER_SHA256", p.digest(WRITER)):
        if current:
            for name in (rt.MM_UNIT, rt.STORE_PATH):
                put(root / name, (PROFILES / Path(name).name).read_bytes())
            put(root / rt.WRITER_PATH, WRITER, 0o755)
        pins = {}
        for key, path in (("boot", rt.BOOT), ("package", rt.PACKAGE)):
            binary = elf(key + version)
            raw = p.mm_descriptor(binary, "3"*40, "4"*64, version=version)
            put(root / path / p.MM_DESCRIPTOR, raw)
            put(root / path / p.MM_BINARY, binary, 0o755)
            pins[key] = p.digest(raw)
        path = root / "var/lib/dpkg/status"
        put(path, path.read_bytes().replace(p.MM_RELEASE.encode(), p.MM_RELEASES[version].encode()))
        yield root, boot, package, pins


def request(source, package, pin, enabled=True):
    extra = dict(pin=package, fallback="refuse") if source == "package" else {}
    return update.request(source, False, mm_native_sha256=pin,
                          mm_inbox_native=True if enabled else None, **extra)


def snapshot(root, boot, raw, check=lambda: None):
    return rt.snapshot(root, OWNER, boot, MEDIA, rt.preference(raw), check_store=check)


class Inbox(unittest.TestCase):
    def test_explicit_for_both_sources_and_one_service(self):
        for source in "boot", "package":
            with self.subTest(source=source), bench() as (root, boot, package, pins):
                raw = request(source, package, pins[source])
                self.assertIs(update.describe(raw)["mm_inbox_native"], True)
                called = []
                decision = snapshot(root, boot, raw, lambda: called.append("idle"))
                self.assertEqual(called, ["idle", "idle"])
                self.assertIs(decision["mm_inbox_native"], True)
                folder = root / rt.SELECTED
                self.assertEqual(p.canonical(decision), (folder / "selection.json").read_bytes())
                self.assertEqual(rt.verify_snapshot(folder, OWNER, MEDIA, boot_pin=boot), decision)
                for key in (rt.MM_MARKER, rt.INBOX_MARKER):
                    self.assertEqual((folder / key).read_bytes(), b"1\n")
                    self.assertEqual((folder / key).stat().st_mode & 0o7777, 0o644)
                with self.assertRaisesRegex(p.Refused, "inbox-needs-store-check"):
                    dispatch.command(rt, root, OWNER, generation_check=self.fail)
                self.assertEqual(dispatch.command(rt, root, OWNER, store_check=lambda: called.append("skip")),
                                 RUST)
                self.assertEqual(called[-1], "skip")
                before = record(root / "run")
                put(root / rt.PREFERENCE, update.request("boot", True), 0o600)
                put(root / rt.PACKAGE / p.MM_BINARY, b"upgrade", 0o755)
                self.assertEqual(dispatch.command(rt, root, OWNER, store_check=lambda: None), RUST)
                self.assertEqual(record(root / "run"), before)

    def test_normal_rollback_keeps_previous_writer(self):
        with bench() as (root, boot, _, _):
            decision = choose(root, boot, update.request("boot", True))
            self.assertNotIn("mm_inbox_native", decision)
            self.assertFalse((root / rt.SELECTED / rt.INBOX_MARKER).exists())
            self.assertEqual(dispatch.command(rt, root, OWNER, store_check=self.fail,
                                              generation_check=self.fail), PYTHON)

    def test_previous_audio_and_manager_versions_require_prior_unit(self):
        for version in (p.MM_VERSION, p.MM_AUDIO):
            with self.subTest(version=version), bench(version, current=False) as (root, boot, package, pins):
                normal = request("package", package, pins["package"], False)
                selected = snapshot(root, boot, normal, self.fail)
                self.assertNotIn("mm_inbox_native", selected)
                self.assertEqual(dispatch.command(rt, root, OWNER, store_check=self.fail), RUST)
                self.assertEqual(nb.installed_version(root, OWNER, version, manager=True),
                                 p.MM_RELEASES[version])
                with self.assertRaisesRegex(p.Refused, "wrong-debian-version"):
                    nb.installed_version(root, OWNER, p.MM_INBOX, manager=True)
            with bench(version) as (root, boot, package, pins):
                for enabled in (False, True):
                    with self.assertRaises(p.Refused):
                        snapshot(root, boot, request("package", package, pins["package"], enabled))
                self.assertFalse((root / rt.SELECTED).exists())

    def test_version_requires_explicit_true_and_no_automatic_fallback(self):
        with bench(current=False) as (root, boot, package, pins):
            for enabled in False, True:
                with self.assertRaises(p.Refused):
                    snapshot(root, boot, request("boot", package, pins["boot"], enabled))
            normal = p.decode(request("package", package, pins["package"]))
            for change in ({"fallback": "boot"}, {"ofono": True}, {"mm_native_sha256": None},
                           {"mm_inbox_native": False}, {"mm_inbox_native": None},
                           {"mm_inbox_native": "true"}, {"mm_inbox_native": 1}):
                with self.subTest(change=change), self.assertRaises(p.Refused):
                    rt.preference(p.canonical({**normal, **change}))
            for key in ("mm_native_sha256", "ofono"):
                with self.assertRaises(p.Refused):
                    rt.preference(p.canonical({k: v for k, v in normal.items() if k != key}))
            for unknown in ("0.1.4-rc1", "9.9.9"):
                with self.subTest(unknown=unknown), self.assertRaisesRegex(p.Refused, "mm-component-version"):
                    p.mm_descriptor(elf("wrong"), "1"*40, "2"*64, version=unknown)

    def test_synthetic_pid1_proof(self):
        fields = (rt.STORE_UNIT, "loaded", "inactive", "dead", "/" + rt.STORE_PATH, "", "0", "0")
        with patch.object(rt, "unit_fields", return_value=fields):
            rt.store_inactive()
        for index, value in enumerate(("wrong", "masked", "active", "failed", "/wrong", "extra", "8", "9")):
            changed = list(fields)
            changed[index] = value
            with patch.object(rt, "unit_fields", return_value=tuple(changed)), self.assertRaises(p.Refused):
                rt.store_inactive()
        condition = ("ConditionPathExists", False, True, "/run/a22x-selected/mm.inbox.native", -1)
        rt.store_condition((0, "/"), False, [condition])
        for job, result, tests in (((1, "/"), False, [condition]), ((0, "/"), True, [condition]),
                                   ((0, "/"), False, []), ((0, "/"), False, [condition]*2)):
            with self.assertRaises(p.Refused):
                rt.store_condition(job, result, tests)
        for index, value in enumerate(("ConditionFileNotEmpty", True, False, "/other", 1)):
            changed = list(condition)
            changed[index] = value
            with self.assertRaises(p.Refused):
                rt.store_condition((0, "/"), False, [tuple(changed)])

    def test_refuse_early_or_late_writer_and_missing_inactive_proof(self):
        for fail_at in (0, 1, 2):
            with bench() as (root, boot, package, pins):
                calls = []
                def check():
                    calls.append(True)
                    p.need(len(calls) != fail_at, "writer-running")
                raw = request("package", package, pins["package"])
                with self.assertRaises(p.Refused):
                    snapshot(root, boot, raw, check if fail_at else None)
                self.assertEqual(len(calls), fail_at)
                self.assertFalse((root / rt.SELECTED).exists())
                self.assertFalse(list((root / "run").glob(".a22x-stage-*")))

    def test_incomplete_state_never_read_or_removed(self):
        for key in (*rt.STORE_LOCKS, rt.MM_STATE + "/inbox.v1/pending.inbox",
                    rt.MM_STATE + "/inbox.v1/unknown"):
            for symbolic in False, True:
                with self.subTest(record=key, symlink=symbolic), bench() as (root, boot, _, _):
                    path = root / key
                    path.parent.mkdir(mode=0o700, exist_ok=True)
                    if symbolic:
                        path.symlink_to("missing")
                    else:
                        put(path, b"", 0o000)
                    with self.assertRaises(p.Refused):
                        choose(root, boot, update.request("boot", False))
                    self.assertTrue(os.path.lexists(path))
                    self.assertFalse((root / rt.SELECTED).exists())

    def test_reject_modified_writer_or_marker(self):
        for key in (rt.MM_UNIT, rt.STORE_PATH, rt.WRITER_PATH):
            with bench() as (root, boot, package, pins):
                (root / key).write_bytes(b"edited")
                with self.assertRaises(p.Refused):
                    snapshot(root, boot, request("package", package, pins["package"]))
        for content, mode in ((b"1", 0o644), (b"1\n", 0o600), (b"0\n", 0o644), (b"", 0o644)):
            with bench() as (root, boot, package, pins):
                snapshot(root, boot, request("package", package, pins["package"]))
                put(root / rt.SELECTED / rt.INBOX_MARKER, content, mode)
                with self.assertRaises(p.Refused):
                    dispatch.command(rt, root, OWNER, generation_check=self.fail, store_check=self.fail)


if __name__ == "__main__":
    unittest.main()
