# SPDX-License-Identifier: GPL-2.0-or-later
"""Synthetic read-only volumes. No block device, radio, bus or installation."""
from contextlib import contextmanager, ExitStack
from dataclasses import replace
import fcntl
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE))
import nv_snapshot as nv
import nv_binding as binding
import payload as p
import runtime as rt

FLAGS = os.O_DIRECTORY | os.O_PATH | os.O_NOFOLLOW
ROLES = ("nvdata", "protect_f", "protect_s")
REQUIRED = frozenset("XYZ")


def device(base, label):
    for role in (*ROLES, "nvcfg"):
        name = base / role if role == "nvcfg" else base / role / "md"
        name.mkdir(parents=True, mode=0o700)
        (name / "SAMPLE").write_bytes((label + role).encode())
        (name / "EMPTY").touch()
        (name / "subdirectory").mkdir(mode=0o700)
    (base / "nvdata/md_cmn").mkdir(mode=0o700)
    (base / "nvdata/md_cmn/COMMON").write_bytes(b"fixture")
    (base / "nvdata/md/MULTIBLOCK").write_bytes(bytes(range(256)) * 1500)


def target(label):
    return nv.Target(("samsung,a22x", "mediatek,mt6833"), 0,
                     "10000000-0000-0000-0000-000000000001",
                     (rt.COMPATIBLE, rt.BUILD), nv.NOTES,
                     p.digest(("test-device-" + label).encode()), p.digest(b"fixture-firmware"), 16)


def authority(label, descriptors, letters=REQUIRED):
    return nv.Authority(target(label), letters,
                        tuple((name, nv.identify(fd)) for name, fd in descriptors.items()),
                        p.digest(b"worker-fixture"))


@contextmanager
def directory(path, flags=FLAGS):
    fd = os.open(path, flags)
    try:
        yield fd
    finally:
        os.close(fd)


def enter():
    if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
        raise SystemExit("use python3 -IB")
    cmd = ["bwrap", "--unshare-all", "--new-session", "--die-with-parent",
           "--clearenv", "--cap-drop", "ALL", "--ro-bind", "/usr", "/usr",
           "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib",
           "--symlink", "usr/lib", "/lib64", "--dev", "/dev", "--proc", "/proc",
           "--tmpfs", "/tmp", "--setenv", "HOME", "/tmp", "--setenv", "PATH", "/usr/bin",
           "--setenv", "LANG", "C.UTF-8", "--ro-bind", str(HERE), "/code"]
    with tempfile.TemporaryDirectory() as work:
        base = Path(work)
        for label in ("a", "b"):
            device(base / label, label)
            for role in (*ROLES, "nvcfg"):
                cmd += ["--ro-bind", str(base / label / role), f"/{label}/{role}"]
        for kind in ("symlink", "hardlink", "fifo", "empty", "deep", "mount"):
            md = base / kind / "md"
            md.mkdir(parents=True)
            if kind == "symlink":
                (md/"item").symlink_to("/tmp")
            elif kind == "hardlink":
                (md/"item").write_bytes(b"fixture")
                (md/"alias").hardlink_to(md/"item")
            elif kind == "fifo":
                os.mkfifo(md/"item")
            elif kind == "deep":
                (md / Path(*(["d"] * 35))).mkdir(parents=True)
            elif kind == "mount":
                (md/"child").mkdir()
            cmd += ["--ro-bind", str(base / kind), "/bad/" + kind]
        cmd += ["--ro-bind", str(base/"a/nvdata/md"), "/bad/mount/md/child"]
        subprocess.run(cmd + ["--chdir", "/tmp", "/usr/bin/python3", "-IB",
                              "/code/tests/test_nv_snapshot.py", "--inside"], check=True, timeout=60)
        for label in ("a","b"):
            for role in ROLES:
                assert (base/label/role/"md/SAMPLE").read_bytes() == (label+role).encode()


class Synthetic(unittest.TestCase):
    def setUp(self):
        stack = self.enterContext(ExitStack())
        self.inputs = {k: stack.enter_context(directory("/a/" + k)) for k in ROLES}
        self.approved = authority("a", self.inputs)
        self.observed = target("a")
        self.output = Path(self.enterContext(tempfile.TemporaryDirectory(dir="/tmp")))
        self.folder = stack.enter_context(directory(self.output))
        self.result = nv.inspect(self.approved, self.observed, self.inputs)

    def test_device_specific_generation(self):
        nv.provision(self.result, self.observed, self.inputs, self.folder)
        profile = self.output / "profile"
        self.assertEqual(list((profile/"rw").iterdir()), [])
        self.assertEqual(self.result.files, 7)
        self.assertEqual(self.result.drive_mask, 7 << 23)
        for role in ROLES:
            item = profile/"ro"/role/"md/SAMPLE"
            self.assertEqual(item.read_bytes(), ("a"+role).encode())
            self.assertEqual(item.stat().st_mode & 0o777, 0o600)
        # Another owner's same firmware must not inherit this generation.
        other = replace(self.approved, target=target("b"))
        twin = nv.inspect(other, target("b"), self.inputs)
        self.assertEqual(twin.snapshot_sha256, self.result.snapshot_sha256)
        self.assertNotEqual(twin.epoch, self.result.epoch)
        with directory(profile/"ro", nv.DIRECTORY) as ro:
            nv._verify(self.result, ro)
        with directory(profile) as mounted:
            with self.assertRaisesRegex(p.Refused, "overlay-mount"):
                nv.worker_profile(None, self.result, self.observed, self.inputs, mounted)
        (profile/"rw/user-change").write_bytes(b"survive")
        with self.assertRaisesRegex(p.Refused, "nonempty-generation"):
            nv.provision(self.result, self.observed, self.inputs, self.folder)
        self.assertEqual((profile/"rw/user-change").read_bytes(), b"survive")

    def test_no_unqualified_drive(self):
        with directory("/a/nvcfg") as cfg:
            sources = dict(self.inputs, nvcfg=cfg)
            claims = authority("a", sources, frozenset("SVXYZ"))
            with self.assertRaisesRegex(p.Refused, "drive-coverage"):
                nv.inspect(claims, self.observed, sources)
            with self.assertRaisesRegex(p.Refused, "volume-coverage"):
                nv.inspect(self.approved, self.observed, sources)
        nv.provision(self.result, self.observed, self.inputs, self.folder)
        self.assertFalse((self.output/"profile/ro/nvdata/md_cmn").exists())
        self.assertFalse((self.output/"profile/ro/nvcfg").exists())

    def test_target_changed_during_copy(self):
        with self.assertRaisesRegex(p.Refused, "target-changed"):
            nv.provision(self.result, self.observed, self.inputs, self.folder,
                         recheck=lambda: replace(self.approved, target=target("b")))
        self.assertFalse((self.output/"profile").exists())

    def test_device_and_boot_identity(self):
        for field, new in (("compatible", ("other", "soc")), ("boot_mode", 8),
                           ("boot_id", "20000000-0000-0000-0000-000000000001"),
                           ("kernel", ("other", "build")), ("notes_sha256", "0"*64),
                           ("cid_sha256", "1"*64), ("firmware_sha256", "2"*64), ("firmware_bytes", 12)):
            wrong = replace(self.observed, **{field:new})
            with self.subTest(field=field), self.assertRaisesRegex(p.Refused, "target-mismatch"):
                nv.provision(self.result, wrong, self.inputs, self.folder)
            self.assertFalse(list(self.output.iterdir()))
        for bad in (replace(self.observed, boot_mode=8), replace(self.observed, notes_sha256="0"*64),
                    replace(self.observed, kernel=("other", "build"))):
            with self.assertRaisesRegex(p.Refused, "target-platform"):
                nv.inspect(replace(self.approved, target=bad), bad, self.inputs)
        after = replace(self.observed, boot_id="20000000-0000-0000-0000-000000000001")
        refreshed = nv.inspect(replace(self.approved, target=after), after, self.inputs)
        self.assertEqual(refreshed.epoch, self.result.epoch)

    def test_foreign_readonly_source(self):
        with directory("/b/nvdata") as other:
            substituted = dict(self.inputs, nvdata=other)
            with self.assertRaisesRegex(p.Refused, "unqualified-origin"):
                nv.provision(self.result, self.observed, substituted, self.folder)
        self.assertFalse(list(self.output.iterdir()))
        with directory("/tmp") as writable:
            sources = dict(self.inputs, nvdata=writable)
            with self.assertRaisesRegex(p.Refused, "unqualified-origin"):
                nv.inspect(authority("a", sources), self.observed, sources)
        for drives in ("Z", "XY", "AXYZ"):
            with self.assertRaisesRegex(p.Refused, "drive-coverage"):
                nv.inspect(replace(self.approved, drives=frozenset(drives)), self.observed, self.inputs)
        with self.assertRaisesRegex(p.Refused, "volume-binding"):
            wrong = dict(self.inputs, protect_f=self.inputs["protect_s"])
            nv.inspect(authority("a", wrong), self.observed, wrong)

    def test_non_regular_paths_and_limits(self):
        for kind in ("symlink", "hardlink", "fifo", "empty", "deep", "mount"):
            with self.subTest(kind=kind), directory("/bad/" + kind) as volume:
                bad = dict(self.inputs, nvdata=volume)
                with self.assertRaises(p.Refused):
                    nv.inspect(authority("a", bad), self.observed, bad)
        for limit in ("MAX_BYTES", "MAX_NODES"):
            with patch.object(nv, limit, 2), self.assertRaises(p.Refused):
                nv.inspect(self.approved, self.observed, self.inputs)
        self.assertFalse(list(self.output.iterdir()))

    def test_failed_or_concurrent_generation(self):
        bad = replace(self.result, snapshot_sha256="0"*64)
        with self.assertRaisesRegex(p.Refused, "changed-generation"):
            nv.provision(bad, self.observed, self.inputs, self.folder)
        with directory(self.output, nv.DIRECTORY) as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaises(p.Refused):
                nv.provision(self.result, self.observed, self.inputs, self.folder)
        self.assertFalse(list(self.output.iterdir()))
        with patch.object(nv, "_verify", side_effect=p.Refused("damaged")), self.assertRaises(p.Refused):
            nv.provision(self.result, self.observed, self.inputs, self.folder)
        self.assertFalse((self.output/"profile").exists())
        self.assertTrue((self.output/".assembling").exists())
        with self.assertRaisesRegex(p.Refused, "nonempty-generation"):
            nv.provision(self.result, self.observed, self.inputs, self.folder)


class Metadata(unittest.TestCase):
    def setUp(self):
        observed = target("a")
        self.contract = binding.Binding(observed.boot_id, observed.cid_sha256, observed.firmware_sha256,
                                        observed.firmware_bytes, p.digest(b"worker-fixture"),
                                        (("nvdata", "nvdata"), ("protect_f", "protect1"),
                                         ("protect_s", "protect2"), ("md1img", "md1img")))
        self.dev = os.makedev(179, 11)
        self.mount = nv.Mount(self.dev, 2, 102)

    def test_partition_mapping(self):
        self.assertEqual(binding._contract(self.contract)["protect_f"], "protect1")
        for alias in ("protect2", "protect_f", "nvdata", "nvcfg", "md1img"):
            claims = dict(self.contract.partitions, protect_f=alias)
            with self.subTest(alias=alias), self.assertRaises(p.Refused):
                binding._contract(replace(self.contract, partitions=tuple(claims.items())))
        for wrong in (replace(self.contract, boot_id=""), replace(self.contract, firmware_bytes=0),
                      replace(self.contract, worker_sha256=None), replace(self.contract, cid_sha256="")):
            with self.assertRaises(p.Refused):
                binding._contract(wrong)

    def test_partition_uevent(self):
        event = (b"MAJOR=179\nMINOR=11\nDEVNAME=mmcblk0p11\nDEVTYPE=partition\n"
                 b"PARTN=11\nPARTNAME=nvdata\n")
        binding._partition(event, self.dev, "nvdata")
        for old, new in ((b"nvdata", b"nvcfg"), (b"179", b"181"), (b"MINOR=11", b"MINOR=12"),
                         (b"mmcblk0", b"mmcblk1"), (b"PARTN=11", b"PARTN=12"),
                         (b"partition", b"disk"), (b"nvdata", b"nvdata\nPARTNAME=nvdata")):
            with self.subTest(old=old), self.assertRaises(p.Refused):
                binding._partition(event.replace(old, new), self.dev, "nvdata")

    def test_whole_readonly_volume(self):
        safe = b"102 21 179:11 / /synthetic ro,nodev,nosuid - ext4 /test ro,noload\n"
        binding._mount(safe, self.mount)
        for bad in (safe.replace(b"179:11", b"179:12"), safe.replace(b"102", b"103"),
                    safe.replace(b"/ /", b"/subset /"), safe.replace(b"ro,nodev", b"rw,nodev"),
                    safe.replace(b"ro,noload", b"rw"), safe.replace(b"ext4", b"tmpfs"),
                    safe + safe.replace(b"102", b"103").replace(b"ro,nodev", b"rw,nodev")):
            with self.assertRaises(p.Refused):
                binding._mount(bad, self.mount)
        with self.assertRaises(p.Refused):
            binding._mount(safe, replace(self.mount, inode=3))

    def test_regular_file_never_firmware(self):
        with tempfile.TemporaryFile() as fake:
            fake.write(b"fixture-firmware")
            fake.flush()
            with self.assertRaisesRegex(p.Refused, "unqualified-firmware-fd"):
                binding._firmware(fake.fileno(), self.contract, set())


if __name__ == "__main__":
    if sys.argv[1:] == ["--inside"]:
        assert Path.cwd() == Path("/tmp") and Path(__file__) == Path("/code/tests/test_nv_snapshot.py")
        unittest.main(argv=[sys.argv[0]], verbosity=2)
    else:
        enter()
