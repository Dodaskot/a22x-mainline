# SPDX-License-Identifier: GPL-2.0-or-later
"""Only synthetic trees. Never invoke the system-facing CLI or touch a host lock."""
from contextlib import ExitStack
import fcntl
import os
from pathlib import Path
import stat
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import next_boot as nb
from test_debian_update import (OWNER, deb, make, p, rt, put, install_image, lifecycle, record, update)


class NextBoot(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root, _ = stack.enter_context(lifecycle())
        self.file = self.root / rt.PREFERENCE
        self.db = self.root / "var/lib/dpkg"
        for name in ("lock-frontend", "lock"):
            put(self.db / name, b"", 0o640)
        self.status = b"Package: a22x-modem-userspace\nStatus: install ok installed\nArchitecture: arm64\nVersion: 0.2.1-4~debian13\n\n"
        put(self.db / "status", self.status)
        base = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        self.pin = make(base / "boot", "0.2.0")
        self.new = make(base / "package", "0.2.1")
        for location, source, pin in ((rt.BOOT, "boot", self.pin), (rt.PACKAGE, "package", self.new)):
            install_image(self.root / location, p.verify(base / source / deb.PREFIX, pin, owner=OWNER))
        self.boot = update.request("boot", True)
        self.package = update.request("package", True, pin=self.new, fallback="refuse")
        put(self.root / rt.DEFAULT, self.boot)
        rt.snapshot(self.root, OWNER, self.pin, {name: b"{}" for name in p.MEDIA}, rt.Choice("boot", True))
        self.active = record(self.root / "run")

    def op(self, action, **kwargs):
        return nb.execute(self.root, OWNER, self.pin, action, **kwargs)

    def dry(self):
        previous = p.digest(self.file.read_bytes()) if self.file.exists() else None
        return p.canonical(self.op("package", previous=previous, request=self.package, version="0.2.1"))

    def commit(self, data, command="apply"):
        return self.op(command, input_bytes=data, digest=p.digest(data))

    def test_exact_restore_and_no_active_changes(self):
        raw = b'{ "source": "boot", "ofono":false, "mode":"standalone" }\n'
        for old, mode in ((None, None), (raw, 0o600), (raw, 0o644)):
            with self.subTest(mode=mode):
                if old:
                    put(self.file, old, mode)
                before = record(self.root)
                data = self.dry()
                self.assertEqual(before, record(self.root))
                self.assertEqual(self.commit(data)["pending"]["source"], "package")
                self.assertEqual(self.file.read_bytes(), self.package)
                self.assertEqual(stat.S_IMODE(self.file.stat().st_mode), 0o600)
                self.assertEqual(self.op("inspect")["running"]["source"], "boot")
                undo = p.canonical(self.commit(data, "restore"))
                self.assertEqual(self.file.read_bytes(), self.package)
                self.commit(undo)
                if old is None:
                    self.assertFalse(self.file.exists())
                else:
                    self.assertEqual(self.file.read_bytes(), old)
                    self.assertEqual(stat.S_IMODE(self.file.stat().st_mode), mode)
                self.assertEqual(self.active, record(self.root / "run"))
                self.assertEqual({k:v for k,v in before.items() if k != rt.PREFERENCE},
                                 {k:v for k,v in record(self.root).items() if k != rt.PREFERENCE})

    def test_no_replay_or_overwrite(self):
        plan = self.dry()
        self.commit(plan)
        with self.assertRaisesRegex(p.Refused, "stale-choice"):
            self.commit(plan)
        self.file.chmod(0o644)
        with self.assertRaisesRegex(p.Refused, "stale-choice"):
            self.commit(plan, "restore")
        put(self.file, self.boot, 0o600)
        for action in ("apply", "restore"):
            with self.assertRaisesRegex(p.Refused, "stale-choice"):
                self.commit(plan, action)
        self.assertEqual(self.file.read_bytes(), self.boot)

    def test_bad_plan_or_other_boot(self):
        plan = self.dry()
        with self.assertRaisesRegex(p.Refused, "wrong-plan-digest"):
            self.op("apply", input_bytes=plan, digest="0"*64)
        for key in ("before", "after", "next", "running", "boot_manifest_sha256"):
            broken = p.decode(plan)
            broken[key] = {}
            with self.subTest(key=key), self.assertRaises(p.Refused):
                self.commit(p.canonical(broken))
        self.assertFalse(self.file.exists())

    def test_dpkg_validation(self):
        plan = self.dry()
        for data in (self.status * 2, self.status.replace(b"arm64", b"amd64"),
                     self.status.replace(b"0.2.1", b"0.2.3"),
                     self.status.replace(b"installed", b"unpacked")):
            put(self.db / "status", data)
            with self.assertRaises(p.Refused):
                self.commit(plan)
        self.assertFalse(self.file.exists())

    def test_missing_counter_is_never_created(self):
        reviewed = self.dry()
        counter = self.root / rt.ATTEMPTS
        counter.unlink()
        with self.assertRaises(p.Refused):
            self.dry()
        with self.assertRaises(p.Refused):
            self.commit(reviewed)
        self.assertFalse(counter.exists())
        self.assertFalse(self.file.exists())

    def test_boot_allows_package_repair_but_undo_needs_verified_package(self):
        self.commit(self.dry())
        undo = p.canonical(self.op("boot", previous=p.digest(self.package), request=self.boot))
        item = self.root / rt.PACKAGE / p.DAEMON
        raw = item.read_bytes()
        item.write_bytes(b"damage")
        self.commit(undo)
        with self.assertRaisesRegex(p.Refused, "payload-mismatch"):
            self.commit(undo, "restore")
        self.assertEqual(self.file.read_bytes(), self.boot)
        item.write_bytes(raw)
        self.commit(p.canonical(self.commit(undo, "restore")))
        self.assertEqual(self.file.read_bytes(), self.package)

    def test_hierarchy_and_aliases(self):
        put(self.file, self.boot, 0o600)
        plan = self.dry()
        for target in ("etc", "etc/a22x", rt.PREFERENCE, "usr", "usr/lib", rt.PACKAGE,
                       "var", "var/lib", "var/lib/dpkg", "var/lib/dpkg/status",
                       "var/lib/dpkg/lock", "run", rt.BOOT, rt.SELECTED, rt.SELECTION_LOCK):
            with self.subTest(target=target):
                path = self.root / target
                moved = path.with_name(path.name+".backup")
                path.rename(moved)
                path.symlink_to(moved.name)
                with self.assertRaises((OSError, p.Refused)):
                    self.commit(plan)
                path.unlink()
                moved.rename(path)
                mode = stat.S_IMODE(path.stat().st_mode)
                path.chmod(mode | 0o020)
                with self.assertRaises((OSError, p.Refused)):
                    self.commit(plan)
                path.chmod(mode)
        self.file.with_name("copy").hardlink_to(self.file)
        with self.assertRaisesRegex(p.Refused, "aliased-file"):
            self.commit(plan)
        self.assertEqual(self.file.read_bytes(), self.boot)

    def test_occupied_provider_unknown_attempt_and_invalid_receipt(self):
        plan = self.dry()
        for service in ("ModemManager.service", "ofono.service"):
            item = self.root / "etc/systemd/system" / service
            put(item, b"fixture")
            with self.assertRaisesRegex(p.Refused, "stock-unit"):
                self.commit(plan)
            item.unlink()
        put(self.root / rt.ATTEMPTS, b"?", 0o600)
        with self.assertRaisesRegex(p.Refused, "attempt-limit"):
            self.commit(plan)
        put(self.root / rt.ATTEMPTS, b"1", 0o600)
        put(self.root / rt.SELECTION_LOCK, b"0"*64, 0o600)
        with self.assertRaisesRegex(p.Refused, "selection-receipt"):
            self.commit(plan)
        self.assertFalse(self.file.exists())

    def test_failed_publication_never_tears_old_preference(self):
        put(self.file, self.boot, 0o600)
        plan = self.dry()
        for target in ("os.fsync", "os.replace"):
            with patch(target, side_effect=OSError("interrupted")):
                with self.assertRaises(OSError):
                    self.commit(plan)
            self.assertEqual(self.file.read_bytes(), self.boot)
            self.assertEqual(list(self.file.parent.iterdir()), [self.file])
        with patch("os.fsync", side_effect=[None, OSError("uncertain")]):
            with self.assertRaises(OSError):
                self.commit(plan)
        self.assertEqual(self.op("inspect")["pending"]["preference_sha256"], p.digest(self.package))
        self.assertEqual(record(self.root / "run"), self.active)

    def test_parallel_managers_and_publication(self):
        with nb.locked(self.root, OWNER), self.assertRaisesRegex(p.Refused, "selection-busy"):
            self.dry()
        with patch.object(fcntl, "lockf", side_effect=BlockingIOError()):
            with self.assertRaisesRegex(p.Refused, "package-manager-busy"):
                self.dry()
        plan = self.dry()
        publish = nb.enrollment._publish_first
        def race(directory, filename):
            put(self.file, self.boot, 0o600)
            publish(directory, filename)
        with patch.object(nb.enrollment, "_publish_first", race):
            with self.assertRaisesRegex(p.Refused, "stale-choice"):
                self.commit(plan)
        self.assertEqual(self.file.read_bytes(), self.boot)

    def test_real_dpkg_range_locks_on_fixture_files(self):
        for name in ("lock-frontend", "lock"):
            with self.subTest(name=name), (self.db / name).open("r+b") as target:
                # POSIX locks are per-process. The child sees our parent lock.
                fcntl.lockf(target, fcntl.LOCK_EX | fcntl.LOCK_NB)
                child = os.fork()
                if child == 0:
                    try:
                        self.dry()
                    except p.Refused as error:
                        os._exit(0 if str(error) == "package-manager-busy" else 1)
                    except BaseException:
                        os._exit(2)
                    os._exit(3)
                self.assertEqual(os.waitpid(child, 0), (child, 0))
        self.assertFalse(self.file.exists())
        self.assertTrue(self.dry())


if __name__ == "__main__":
    unittest.main(verbosity=2)
