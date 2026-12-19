# SPDX-License-Identifier: GPL-2.0-or-later
"""Test staging, active snapshot independence and cold selections in temporary roots."""
from contextlib import contextmanager, ExitStack
import json
import os
from pathlib import Path
import shutil
import stat
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import debian_package as deb
import enrollment
import payload as p
import runtime as rt
import runtime_update as update
from test_installed import install_image

OWNER = os.geteuid()
TARGET = "debian13"


def put(file, data, mode=0o644):
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_bytes(data)
    file.chmod(mode)


def package_directories(root):
    """Set the package's directory modes even under a restrictive build umask."""
    for folder in root.rglob("*"):
        if folder.is_dir() and not folder.is_symlink():
            folder.chmod(0o755)


def make(root, version, *, docs=deb.DOCUMENTS):
    for name in p.FILES:
        if name == p.BRIDGE:
            data = b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + struct.pack("<HHIQ", 3, 183, 1, 987) + bytes(32)
        else:
            data = ("# test " + version + " " + name).encode()
        put(root / deb.PREFIX / name, data, p.mode(name))
    for doc in docs:
        put(root / deb.DOCS / doc, b"fixture\n")
    image = p.assemble(root / deb.PREFIX, version, owner=OWNER, lint=True)
    put(root / deb.PREFIX / p.MANIFEST, image.manifest)
    package_directories(root)
    pin = p.digest(image.manifest)
    deb.check(root, pin, TARGET, create=True, owner=OWNER)
    return pin


def record(root):
    """Include byte contents, ownership, permissions, timestamps and inode identity."""
    result = {}
    for entry in sorted(root.rglob("*")):
        if not entry.is_file():
            continue
        x = entry.lstat()
        result[entry.relative_to(root).as_posix()] = (
            p.digest(entry.read_bytes()), x.st_uid, x.st_gid, x.st_mode, x.st_mtime_ns, x.st_ino)
    return result


@contextmanager
def lifecycle():
    with tempfile.TemporaryDirectory() as work:
        root = Path(work) / "image"
        for name in ("etc", "run", "usr", "var/lib"):
            (root / name).mkdir(parents=True)
        for name, value in {
            rt.ATTEMPTS: b"1",
            "var/lib/a22x-modem/sms/inbox": b"synthetic unread",
            "var/lib/a22x-modem/sms/read": b"synthetic read",
            "var/lib/a22x-modem/sms/storage": b"synthetic status",
            "var/lib/a22x-modem/sim2-preferences": b"test preference",
            "var/lib/a22x-modem/network": b"test settings",
            "var/lib/a22x-modem/history": b"synthetic history",
            "var/lib/a22x-modem/queued": b"fixture only, never sent",
            "etc/NetworkManager/system-connections/demo": b"synthetic network",
            "etc/dbus-1/system.d/fixture.conf": b"fixture policy",
            "etc/systemd/system/fixture.service": b"fixture unit",
        }.items():
            put(root / name, value, 0o600)
        fd = os.open(root, enrollment.DIRECTORY)
        try:
            yield root, fd
        finally:
            os.close(fd)


def exercise(old, old_pin, new, new_pin, *, ofono):
    """Input roots are previously checked --raw-extract trees, never live filesystems."""
    images = []
    for path, digest in ((old, old_pin), (new, new_pin)):
        deb.check(path, digest, TARGET, owner=OWNER)
        images.append(p.verify(path / deb.PREFIX, digest, owner=OWNER))
    first, second = images
    assert old_pin != new_pin and first.version != second.version
    media = {name: p.canonical({"fixture": "synthetic-" + str(i)}) for i, name in enumerate(p.MEDIA)}
    boot = update.request("boot", ofono)
    one = update.request("package", ofono, pin=old_pin, fallback="refuse")
    two = update.request("package", ofono, pin=new_pin, fallback="refuse")
    with lifecycle() as (root, fd):
        def state():
            return {k: v for k, v in record(root).items() if k.startswith(("etc/", "var/"))
                    and k != rt.PREFERENCE}

        baseline = state()
        steps = []

        def start(origin, pin):
            # Synthetic public BOOT userspace only. No image, device data or bus.
            install_image(root / rt.BOOT, first)
            put(root / rt.DEFAULT, boot)
            choice = rt.choice(root, OWNER)
            observed = rt.snapshot(root, OWNER, old_pin, media, choice)
            assert observed["source"] == origin and observed["manifest_sha256"] == pin
            assert observed["ofono"] is ofono
            assert rt.verify_snapshot(root / rt.SELECTED, OWNER, media, boot_pin=old_pin) == observed
            steps.append((origin, observed["version"]))
            assert state() == baseline
            return observed

        def stop():
            # Retain the old /run for post-test comparisons.
            (root / "run").rename(root.parent / f"snapshot-{len(steps)}")
            (root / "run").mkdir()
            assert state() == baseline

        def passive(provider):
            current = record(root / "run")
            preference = record(root / "etc")
            shutil.copytree(provider / "usr", root / "usr", dirs_exist_ok=True)
            assert record(root / "run") == current
            assert record(root / "etc") == preference
            assert state() == baseline
            assert not (root / "usr/lib/systemd").exists()
            assert not (root / "usr/share/dbus-1").exists()

        def refused(reason, func, *args, **kwargs):
            before = record(root)
            try:
                func(*args, **kwargs)
            except p.Refused as exc:
                assert str(exc) == reason, str(exc)
            else:
                raise AssertionError(reason)
            assert record(root) == before

        assert update.inspect(fd, owner=OWNER) == update.describe(None)
        cold = start("boot", old_pin)
        passive(old)
        assert rt.verify_snapshot(root / rt.SELECTED, OWNER, media) == cold
        refused("live-state", update.select, fd, one, None, version=first.version, owner=OWNER)
        stop()
        receipt = update.select(fd, one, None, version=first.version, owner=OWNER)
        assert receipt["previous"] == update.describe(None)
        assert update.inspect(fd, owner=OWNER) == update.describe(one)
        running = start("package", old_pin)
        # Regression case. A naïve package upgrade leaves a stale pin.
        passive(new)
        assert rt.verify_snapshot(root / rt.SELECTED, OWNER, media) == running
        refused("manifest-digest", rt.choose, root, OWNER, old_pin, rt.choice(root, OWNER))
        fallback = rt.preference(update.request("package", ofono, pin=old_pin, fallback="boot"))
        source, reason, image = rt.choose(root, OWNER, old_pin, fallback)
        assert (source, reason, image.version) == ("boot", "package-refused-manifest-digest", first.version)
        passive(old)
        stop()
        # Guarded upgrade. BOOT remains the next choice through any interruption.
        previous = receipt["next"]["preference_sha256"]
        refused("stale-choice", update.select, fd, boot, None, owner=OWNER)
        safe = update.select(fd, boot, previous, owner=OWNER)
        assert safe["previous"] == receipt["next"]
        passive(new)
        assert update.inspect(fd, owner=OWNER) == update.describe(boot)
        safe_pin = safe["next"]["preference_sha256"]
        refused("manifest-digest", update.select, fd, one, safe_pin, owner=OWNER, version=first.version)
        refused("wrong-version", update.select, fd, two, safe_pin, owner=OWNER, version=first.version)
        # A torn public file cannot become the next provider.
        entry = root / rt.PACKAGE / p.DAEMON
        entry.write_bytes(b"# interrupted package update")
        refused("payload-mismatch", update.select, fd, two, safe_pin, owner=OWNER, version=second.version)
        start("boot", old_pin)
        stop()
        passive(new)
        updated = update.select(fd, two, safe_pin, owner=OWNER, version=second.version)
        assert updated["previous"] == update.describe(boot)
        selected = start("package", new_pin)
        entry.write_bytes(b"# staged update while the old snapshot is running")
        assert rt.verify_snapshot(root / rt.SELECTED, OWNER, media) == selected
        stop()
        assert update.inspect(fd, owner=OWNER) == update.describe(two)
        rollback = update.select(fd, boot, updated["next"]["preference_sha256"], owner=OWNER)
        assert rollback["previous"] == update.describe(two)
        assert rollback["next"] == update.describe(boot)
        start("boot", old_pin)
        stop()
        assert state() == baseline and len(baseline) == 11
        return {"selection": steps, "ofono": ofono, "unchanged_state_files": len(baseline),
                "stale_pin_refused": True, "rollback_with_damaged_package": True,
                "physical": "NOT_RUN", "status": "OFFLINE_PASS"}


class Package(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        self.a, self.b = self.root / "one", self.root / "two"
        self.pin = make(self.a, "0.2.0")

    def test_roundtrip(self):
        pin = make(self.b, "0.2.0+trial1")
        for ofono in (True, False):
            with self.subTest(ofono=ofono):
                summary = exercise(self.a, self.pin, self.b, pin, ofono=ofono)
                self.assertEqual([x[0] for x in summary["selection"]], ["boot", "package", "boot", "package", "boot"])

    def check(self):
        return deb.check(self.a, self.pin, TARGET, owner=OWNER)

    def test_debian_dependencies(self):
        self.assertEqual(self.check(), "a22x-modem-userspace_0.2.0-4~debian13_arm64.deb")
        for dep in ("dash", "coreutils", "alsa-utils", "bluez", "iproute2", "iptables", "kmod", "procps",
                    "pipewire", "pipewire-bin", "wireplumber", "mobile-broadband-provider-info"):
            self.assertIn(dep, deb.DEPENDENCIES)
        self.assertIn("python3-phonenumbers | libebook-contacts-1.2-4t64", deb.DEPENDENCIES)
        for provider in ("ofono", "modemmanager"):
            self.assertNotIn(provider, deb.DEPENDENCIES)

    def test_explicit_authority_documents(self):
        self.assertEqual(deb.AUTHORITY_DOCUMENTS, (
            "README", "API.uk.md", "ModemAuthority1.uk.md", "examples/mm_lines.py"))
        pin = make(self.b, "0.2.0", docs=deb.AUTHORITY_DOCUMENTS)
        self.assertEqual(pin, self.pin)
        self.assertEqual(deb.check(self.b, pin, TARGET, owner=OWNER), self.check())
        example = self.b / deb.DOCS / "examples/mm_lines.py"
        self.assertEqual(stat.S_IMODE(example.stat().st_mode), 0o644)
        example.chmod(0o755)
        with self.assertRaisesRegex(p.Refused, "debian-member-mode"):
            deb.check(self.b, pin, TARGET, owner=OWNER)
        example.unlink()
        example.symlink_to("../README")
        with self.assertRaisesRegex(p.Refused, "untrusted-file"):
            deb.check(self.b, pin, TARGET, owner=OWNER)

    def test_refuse_partial_or_extra_docs(self):
        for missing in deb.AUTHORITY_DOCUMENTS:
            with self.subTest(missing=missing), tempfile.TemporaryDirectory() as work:
                docs = tuple(name for name in deb.AUTHORITY_DOCUMENTS if name != missing)
                with self.assertRaisesRegex(p.Refused, "non-passive-debian-package"):
                    make(Path(work) / "pkg", "0.2.0", docs=docs)
        for extra in ("examples/other.py", "examples/__pycache__/stale.pyc", "extra"):
            with self.subTest(extra=extra), tempfile.TemporaryDirectory() as work:
                with self.assertRaisesRegex(p.Refused, "non-passive-debian-package"):
                    make(Path(work) / "pkg", "0.2.0", docs=deb.AUTHORITY_DOCUMENTS + (extra,))

    def test_reject_maintainer_scripts_and_providers(self):
        for name in ("DEBIAN/preinst", "DEBIAN/postinst", "DEBIAN/prerm", "DEBIAN/postrm",
                     "DEBIAN/triggers", "DEBIAN/conffiles", rt.PREFERENCE,
                     "usr/lib/systemd/system/a22x-modemd.service",
                     "usr/share/dbus-1/system.d/a22x-modemd.conf",
                     "usr/share/dbus-1/system-services/org.ofono.service",
                     "usr/lib/a22x/lib/a22x-modem/unlisted.py"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as work:
                q = Path(work) / "pkg"
                shutil.copytree(self.a, q)
                put(q / name, b"# test")
                with self.assertRaisesRegex(p.Refused, "non-passive-debian-package"):
                    deb.check(q, self.pin, TARGET, owner=OWNER)

    def test_reject_control_and_modes(self):
        control = self.a / "DEBIAN/control"
        raw = control.read_bytes()
        for change in (raw.replace(b"arm64", b"amd64"), raw + b"Conflicts: modemmanager\n",
                       raw.replace(b"wireplumber", b"ofono")):
            put(control, change)
            with self.assertRaisesRegex(p.Refused, "wrong-debian-control"):
                self.check()
        put(control, raw)
        entry = self.a / deb.PREFIX / p.BRIDGE
        entry.chmod(0o644)
        with self.assertRaisesRegex(p.Refused, "debian-member-mode"):
            self.check()
        entry.unlink()
        entry.symlink_to("missing")
        with self.assertRaisesRegex(p.Refused, "untrusted-file"):
            self.check()

    def test_incompatible_state_and_uapi(self):
        manifest = self.a / deb.PREFIX / p.MANIFEST
        original = manifest.read_bytes()
        for field in ("state", "uapi", "arch", "board", "python_min"):
            obj = p.decode(original)
            obj["requires"][field] = "incompatible"
            value = p.canonical(obj)
            manifest.write_bytes(value)
            with self.subTest(field=field), self.assertRaisesRegex(p.Refused, "incompatible-runtime"):
                deb.check(self.a, p.digest(value), TARGET, owner=OWNER)

    def test_refuse_unknown_counter_and_stock_conflict(self):
        with lifecycle() as (root, fd):
            raw = update.request("boot", True)
            put(root / rt.ATTEMPTS, b"3", 0o600)
            with self.assertRaisesRegex(p.Refused, "attempt-limit-or-unknown"):
                update.select(fd, raw, None, owner=OWNER)
            self.assertEqual((root / rt.ATTEMPTS).read_bytes(), b"3")
            put(root / rt.ATTEMPTS, b"1", 0o600)
            for service in ("ModemManager.service", "ofono.service"):
                unit = root / "etc/systemd/system" / service
                put(unit, b"fixture")
                with self.assertRaisesRegex(p.Refused, "stock-unit"):
                    update.select(fd, raw, None, owner=OWNER)
                unit.unlink()
            self.assertFalse((root / rt.PREFERENCE).exists())

    def test_previous_cas_and_interruption(self):
        with lifecycle() as (root, fd):
            old = update.request("boot", True)
            raw = update.request("boot", False)
            update.select(fd, old, None, owner=OWNER)
            with patch.object(os, "replace", side_effect=OSError("interrupted")):
                with self.assertRaises(OSError):
                    update.select(fd, raw, p.digest(old), owner=OWNER)
            self.assertEqual(update.inspect(fd, owner=OWNER), update.describe(old))
            self.assertEqual(stat.S_IMODE((root / rt.PREFERENCE).stat().st_mode), 0o600)

    def test_first_publication_has_no_hardlink_interval(self):
        publish = enrollment._publish_first
        with lifecycle() as (root, fd):
            raw = update.request("boot", True)

            def at_publication(target, source):
                publish(target, source)
                self.assertEqual((root / rt.PREFERENCE).stat().st_nlink, 1)
                self.assertEqual(p.read(root, rt.PREFERENCE, owner=OWNER, private=True), raw)
                raise OSError("interruption after publication")

            with patch.object(enrollment, "_publish_first", side_effect=at_publication):
                with self.assertRaises(OSError):
                    update.select(fd, raw, None, owner=OWNER)
            self.assertEqual(update.inspect(fd, owner=OWNER), update.describe(raw))

    def test_first_publication_cannot_replace_a_concurrent_choice(self):
        publish = enrollment._publish_first
        with lifecycle() as (root, fd):
            other = update.request("boot", False)

            def competing_choice(target, source):
                put(root / rt.PREFERENCE, other, 0o600)
                publish(target, source)

            with patch.object(enrollment, "_publish_first", side_effect=competing_choice):
                with self.assertRaisesRegex(p.Refused, "stale-choice"):
                    update.select(fd, update.request("boot", True), None, owner=OWNER)
            self.assertEqual(update.inspect(fd, owner=OWNER), update.describe(other))

    def test_explicit_choices(self):
        for kwargs in ({"pin": self.pin}, {"fallback":"boot"}, {"pin":"f"*64, "fallback":"force"}):
            with self.assertRaises(p.Refused):
                update.request("package", False, **kwargs)
        with self.assertRaises(p.Refused):
            update.request("boot", True, pin=self.pin)
        for invalid in ("", "off", 0, None):
            with self.assertRaises(p.Refused):
                update.request("boot", invalid)


if __name__ == "__main__":
    if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
        raise SystemExit("use python3 -IB")
    if len(sys.argv) == 5:
        for enabled in (False, True):
            report = exercise(Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3]), sys.argv[4], ofono=enabled)
            print(json.dumps(report, sort_keys=True), flush=True)
    else:
        unittest.main()
