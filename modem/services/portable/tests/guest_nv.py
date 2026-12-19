# SPDX-License-Identifier: GPL-2.0-or-later
"""Only run inside the isolated AArch64 QEMU guest with synthetic tmpfs drives."""
import contextlib
from dataclasses import replace
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys

HERE = Path(__file__).resolve().parent
if (not __debug__ or HERE != Path("/lab/nv/tests") or os.uname().machine != "aarch64"
        or Path("/proc/device-tree/model").read_bytes() != b"linux,dummy-virt\0"
        or Path("/sys/module/a22x_ccci_runtime_probe").exists() or Path("/run/a22x").exists()):
    raise SystemExit("disposable guest only")
sys.path[:0] = [str(HERE), str(HERE.parent)]
import provider
import test_nv_snapshot as fixture
import nv_snapshot as nv
import nv_binding as binding
import payload
from fsd_probe import transaction
from table_shapes import Shape
from test_fsd import check_shapes

WORKER = HERE.parent / "a22x-fsd"
LAB = Path("/lab/volumes")
PACK = struct.Struct("<I").pack
BUSYBOX = "/lab/busybox"


def mount(*args):
    subprocess.run([BUSYBOX, "mount", *args], check=True, timeout=5)


def readonly(path):
    mount("-o", "bind", path, path)
    mount("-o", "remount,bind,ro", path)


def exercise(directory, source, approval, expected, write=False, shapes=()):
    a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
    with a, b:
        a.settimeout(8)
        contract = struct.pack("<III", approval.drive_mask, approval.block_size, approval.block_count)
        a.sendall(b"A22XVC01" + contract)
        cmd = [WORKER, str(b.fileno()), "--source-volume", str(source)]
        worker = subprocess.Popen(cmd, cwd=directory, stdin=subprocess.DEVNULL,
                                  pass_fds=(b.fileno(), source), stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, umask=0o077)
        b.close()
        try:
            assert a.recv(256) == b"A22XFS02" + contract
            summary = check_shapes(a, shapes)
            for role, value in expected.items():
                filename = role + ":\\SAMPLE"
                assert transaction(a, 0x1001, filename, 0x700) == [PACK(1)]
                assert transaction(a, 0x1003, 1, 128) == [PACK(0), PACK(len(value)), value]
                assert transaction(a, 0x1005, 1) == [PACK(0)]
                if role in "XY":
                    # OPEN may return a read handle. WRITE and CREATE must
                    # independently return FS_WRITE_PROT, including on restart.
                    assert transaction(a, 0x1001, filename, 0) == [PACK(1)]
                    protected = struct.pack("<i", -30)
                    assert transaction(a, 0x1004, 1, b"denied", 6)[0] == protected
                    assert transaction(a, 0x1005, 1) == [PACK(0)]
                    assert transaction(a, 0x1001, role + ":\\NEW", 0x10000) == [protected]
            if write:
                # Only this n084 compatibility operation may mirror a local
                # X file into the private Y overlay. Raw writes stay blocked.
                assert transaction(a, 0x100c, r"X:\\SAMPLE", r"Y:\\SAMPLE", 1) == [PACK(0)]
                for missing in (r"S:\mdota\MISSING", r"T:\MISSING"):
                    assert transaction(a, 0x1025, missing) == [struct.pack("<i", -9), bytes(24)]
                assert transaction(a, 0x1001, "Z:\\SAMPLE", 0) == [PACK(1)]
                assert transaction(a, 0x1004, 1, b"changed", 7) == [PACK(0), PACK(7)]
                assert transaction(a, 0x1005, 1) == [PACK(0)]
        finally:
            a.close()
            stdio = worker.communicate(timeout=10)
        assert not any(stdio) and worker.returncode == 0
        return summary


def main():
    key = hashlib.sha256(WORKER.read_bytes()).hexdigest()
    LAB.mkdir(mode=0o700)
    profiles = {}
    source_layout = Path("/run/synthetic-reads.json")
    shapes = []
    if source_layout.exists():
        assert source_layout.stat().st_size <= 1 << 20
        shapes = [Shape(**row) for row in json.loads(source_layout.read_bytes())]
        assert len(shapes) == 876
    with contextlib.ExitStack() as stack:
        for label in ("a", "b"):
            source = LAB / ("source-" + label)
            source.mkdir(mode=0o700)
            mount("-t", "tmpfs", "-o", "size=64m,mode=0700", "tmpfs", source)
            fixture.device(source, label)
            if label == "a":
                for row in shapes:
                    name = source / nv.DRIVES[row.letter][0] / "md" / row.filename()
                    if not name.exists():
                        name.write_bytes(row.contents())
            for role in fixture.ROLES:
                readonly(source / role)
            descriptors = {r:stack.enter_context(fixture.directory(source/r)) for r in fixture.ROLES}
            authority = replace(fixture.authority(label, descriptors), worker_sha256=key)
            approved = nv.inspect(authority, fixture.target(label), descriptors)
            output = LAB / ("output-" + label)
            output.mkdir(mode=0o700)
            with fixture.directory(output) as out:
                nv.provision(approved, fixture.target(label), descriptors, out)
            directory = output / "profile"
            readonly(directory / "ro")
            with fixture.directory(directory) as fd:
                contract = nv.worker_profile(provider, approved, fixture.target(label), descriptors, fd)
            with fixture.directory(directory / "ro", nv.DIRECTORY) as ro:
                assert provider._inventory(ro, contract.snapshot.mount_id) == contract.snapshot_sha256
            assert not list((directory / "rw").iterdir())
            profiles[label] = (directory, descriptors["nvdata"], contract)
        assert profiles["a"][2].epoch != profiles["b"][2].epoch
        def values(label):
            return {letter:(label + nv.DRIVES[letter][0]).encode() for letter in "XYZ"}
        summary = exercise(*profiles["a"], values("a"), write=True, shapes=shapes)
        exercise(*profiles["b"], values("b"))
        exercise(*profiles["a"], {**values("a"), "Z":b"changed", "Y":values("a")["X"]})
        for label in ("a", "b"):
            directory, _, contract = profiles[label]
            original = LAB / ("source-" + label)
            for role in fixture.ROLES:
                src = original / role / "md/SAMPLE"
                snap = directory / "ro" / role / "md/SAMPLE"
                assert src.read_bytes() == snap.read_bytes() == (label+role).encode()
            with fixture.directory(directory / "ro", nv.DIRECTORY) as ro:
                assert provider._inventory(ro, contract.snapshot.mount_id) == contract.snapshot_sha256
        # The real supervisor must reject a virtual board. No override or mock.
        try:
            provider._approved(profiles["a"][2])
        except provider.Refused as exc:
            assert str(exc) == "board"
        else:
            raise AssertionError("unexpected physical approval")
        observed = fixture.target("a")
        local = binding.Binding(observed.boot_id, observed.cid_sha256, observed.firmware_sha256,
                                observed.firmware_bytes, key,
                                (("nvdata", "nvdata"), ("protect_f", "protect1"),
                                 ("protect_s", "protect2"), ("md1img", "md1img")))
        try:
            binding.qualify(local, None, {})
        except payload.Refused as exc:
            assert str(exc) in ("board-or-boot-mode", "target-qualification")
        else:
            raise AssertionError("unexpected virtual-device enrollment")
    print("A22X_PRIVATE_NV", json.dumps(dict(status="OFFLINE_PASS", physical="NOT_RUN",
          worker_sha256=key, profiles=2, starts=3, direct_write_protected="XY",
          isolated_change="Z", mirror="X-to-private-Y", ota_missing=2,
          originals="unchanged", virtual_target="refused", synthetic_reads=summary),
          sort_keys=True), flush=True)


if __name__ == "__main__":
    main()
