# SPDX-License-Identifier: GPL-2.0-or-later
"""Native or QEMU-user synthetic tests without hardware or a system bus."""
from contextlib import contextmanager
from dataclasses import asdict
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
from fsd_probe import transaction, PACK
from table_shapes import Shape

MASK = 7 << 23
ERR = struct.Struct("<i").pack


def populate(root, extra=False):
    for role in ("nvdata", "protect_f", "protect_s"):
        (root/role/"md/TEST").mkdir(mode=0o700, parents=True)
    for i in range(14):
        (root/f"protect_f/md/TEST/ITEM{i}").write_bytes(f"new{i}".encode())
        if i % 2:
            (root/f"protect_s/md/TEST/ITEM{i}").write_bytes(f"old{i}".encode())
    (root/"nvdata/md/ONE").write_bytes(b"fixture")
    if extra:
        (root/"nvcfg").mkdir()


def enter(shapes=None):
    if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
        raise SystemExit("use python3 -IB")
    binary = Path(sys.argv[1]).resolve(strict=True)
    cmd = ["bwrap", "--unshare-all", "--new-session", "--die-with-parent",
           "--clearenv", "--cap-drop", "ALL", "--ro-bind", "/usr", "/usr",
           "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib",
           "--symlink", "usr/lib", "/lib64", "--dev", "/dev", "--proc", "/proc",
           "--tmpfs", "/tmp", "--setenv", "HOME", "/tmp", "--setenv", "PATH", "/usr/bin",
           "--setenv", "ASAN_OPTIONS", "detect_leaks=0:abort_on_error=1",
           "--setenv", "UBSAN_OPTIONS", "halt_on_error=1",
           "--setenv", "LANG", "C.UTF-8", "--ro-bind", str(HERE.parent), "/code",
           "--ro-bind", str(binary), "/worker", "--size", str(16 << 20), "--tmpfs", "/origin",
           "--remount-ro", "/origin"]
    with tempfile.TemporaryDirectory() as work:
        source = Path(work)
        for label in ("ok", "extra"):
            base = source/label
            populate(base/"ro", label == "extra")
            if label == "ok" and shapes:
                paths = {"X":"protect_f", "Y":"protect_s", "Z":"nvdata"}
                for row in shapes:
                    file = base / "ro" / paths[row.letter] / "md" / row.filename()
                    if not file.exists():
                        file.write_bytes(row.contents())
            (base/"rw").mkdir(mode=0o700)
            cmd += ["--ro-bind", str(base/"ro"), f"/tmp/{label}/ro",
                    "--bind", str(base/"rw"), f"/tmp/{label}/rw"]
        args = ["--inside"]
        if sys.argv[2:] == ["--arm64"]:
            args += ["--arm64"]
        else:
            assert len(sys.argv) == 2
        subprocess.run(cmd + ["--chdir", "/tmp", "/usr/bin/python3", "-IB",
                              "/code/tests/test_fsd.py", *args],
                       input=json.dumps([asdict(row) for row in (shapes or [])]).encode("ascii"),
                       check=True, timeout=90)
        assert not list((source/"extra/rw").iterdir())
        for i in range(14):
            assert (source/f"ok/ro/protect_f/md/TEST/ITEM{i}").read_bytes() == f"new{i}".encode()
            y = source/f"ok/ro/protect_s/md/TEST/ITEM{i}"
            if i % 2:
                assert y.read_bytes() == f"old{i}".encode()
            else:
                assert not y.exists()
            assert (source/f"ok/rw/protect_s/md/TEST/ITEM{i}").read_bytes() == f"new{i}".encode()


@contextmanager
def worker(args, name="ok", status=0):
    a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
    with a, b:
        source = os.open("/origin", os.O_PATH | os.O_DIRECTORY)
        v = os.fstatvfs(source)
        fields = struct.pack("<III", MASK, v.f_bsize, v.f_blocks)
        a.settimeout(8)
        a.sendall(b"A22XVC01" + fields)
        try:
            child = subprocess.Popen([*args, str(b.fileno()), "--source-volume", str(source)],
                pass_fds=(b.fileno(), source), cwd=name, umask=0o077, stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        finally:
            os.close(source)
        b.close()
        try:
            if not status:
                assert a.recv(256) == b"A22XFS02" + fields
            yield a
        finally:
            a.close()
            output, error = child.communicate(timeout=10)
        assert not output and not error and child.returncode == status, (child.returncode, error[:400])


def read(bus, filename, data):
    assert transaction(bus, 0x1001, filename, 0x700) == [PACK(1)]
    assert transaction(bus, 0x1003, 1, 128) == [PACK(0), PACK(len(data)), data]
    assert transaction(bus, 0x1005, 1) == [PACK(0)]


def check_shapes(bus, rows):
    results = {"requests":0, "fragments":0, "bytes":0}
    for idx, row in enumerate(rows):
        name = row.letter + ":\\" + row.filename()
        assert len((name + "\0").encode("utf-16le")) == row.path_bytes
        param = struct.pack("<10I", 31, 0, 0, 0x700, 0, row.offset, 1, 0, row.count, 0)
        actual = transaction(bus, 0x1022, name, param, slot=idx % 5, stats=results)
        contents = row.contents()[row.offset:row.offset + row.count]
        assert actual == [PACK(31)+PACK(0), PACK(row.total), PACK(row.count), contents], idx
        results["bytes"] += row.count
    return results


def inside():
    if Path.cwd() != Path("/tmp") or HERE != Path("/code/tests"):
        raise SystemExit("unqualified test root")
    rows = [Shape(**item) for item in json.loads(sys.stdin.buffer.read(1 << 20))]
    args = ["/worker"]
    if sys.argv[2:] == ["--arm64"]:
        args.insert(0, "/usr/bin/qemu-aarch64")
    assert subprocess.run(args + ["3"], check=False, capture_output=True).returncode == 64
    with worker(args, "extra", status=68):
        pass
    with worker(args) as bus:
        dimensions = check_shapes(bus, rows)
        left, right = r"X:\\TEST\ITEM1", r"Y:\\TEST\ITEM1"
        read(bus, right, b"old1")
        for a,b,flags in ((right,left,1),(left,right,2),(left,right,5),(left,right+"X",1),
                          (left,r"Z:\ONE",1),(r"Z:\ONE",right,1),(left,r"Y:\..\ITEM1",1),
                          (left+"\0suffix",right,1)):
            assert struct.unpack("<i", transaction(bus, 0x100c, a, b, flags)[0])[0] < 0
        assert transaction(bus, 0x1001, right, 0x700) == [PACK(1)]
        assert transaction(bus, 0x100c, left, right, 1) == [ERR(-16)]
        assert transaction(bus, 0x1005, 1) == [PACK(0)]
        read(bus, right, b"old1")
        for i in range(14):
            src, dst = f"X:\\\\TEST\\ITEM{i}", f"Y:\\\\TEST\\ITEM{i}"
            assert transaction(bus, 0x100c, src, dst, 1) == [PACK(0)]
            read(bus, dst, f"new{i}".encode())
        for letter in "XY":
            item = letter + r":\TEST\ITEM5"
            assert transaction(bus, 0x1001, item, 0) == [PACK(1)]
            assert transaction(bus, 0x1004, 1, b"ignore", 6)[0] == ERR(-30)
            assert transaction(bus, 0x1005, 1) == [PACK(0)]
            assert transaction(bus, 0x1001, letter+r":\NEW", 0x10000) == [ERR(-30)]
            read(bus, item, b"new5")
        for ota in (r"S:\mdota\MISSING", r"T:\MISSING"):
            assert transaction(bus, 0x1025, ota) == [ERR(-9), bytes(24)]
        assert struct.unpack("<i", transaction(bus, 0x1001, r"S:\SECRET", 0x10000)[0])[0] < 0
        assert not (Path("ok")/"rw/nvcfg").exists()
    with worker(args) as again:
        for i in range(14):
            read(again, f"Y:\\TEST\\ITEM{i}", f"new{i}".encode())
    print(json.dumps({"status":"OFFLINE_PASS", "synthetic_mirrors":14, "starts":2,
                      "ota_absent":2, "extra_drive":"refused", "physical":"NOT_RUN",
                      "synthetic_reads":dimensions}))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--inside"]:
        inside()
    else:
        enter([Shape("ZXY"[i % 3], i, 28+2*i, n+i, i, n)
               for i,n in enumerate((1, 3, 4, 3419, 3420, 3421, 4096, 8192, 16383, 16384))])
