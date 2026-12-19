"""All inputs and sinks are local to newly created synthetic staging roots."""
from dataclasses import dataclass
import hashlib
from pathlib import Path
import re
import subprocess
import tempfile

from runner import command, executable, HERE

VERSION = "fd128e7222d84f15fccd5cdf3ba47256f83eba5a"
SCRIPT = "packaging/a22x/modem-userspace/root-usr/lib/a22x/lib/a22x-modem/sms_store.sh"
DIGEST = "aaf22779efedaea4fb4c809a205b70928a02432064a5e04aacaf708a5cab5023"
PROGRAM = executable("examples/store_oracle")
PREFIX = "a22x-store-test-"


def reference():
    raw = subprocess.run(["git", "-C", HERE, "cat-file", "blob", VERSION + ":" + SCRIPT],
                         check=True, stdout=subprocess.PIPE, timeout=10).stdout
    if hashlib.sha256(raw).hexdigest() != DIGEST:
        raise RuntimeError("unqualified storage script")
    return raw


def synthetic(size, tag, change=0):
    assert 2 <= size <= 255
    body = bytes((tag + i * 19) & 255 for i in range(size))
    return (bytes([2, 1, change, change, change, size]) + body).hex()


@dataclass(frozen=True, repr=False)
class Row:
    seq: int
    lane: int | None
    data: str

    def raw(self):
        lane = "" if self.lane is None else str(self.lane) + " "
        return f"{self.seq} {lane}{self.data}\n".encode("ascii")

    def name(self):
        source = (self.data[:4] + self.data[10:]).encode("ascii")
        digest = hashlib.sha256(source).hexdigest()[:32]
        suffix = "" if self.lane is None else f".sim{self.lane + 1}"
        return digest + suffix + ".hex"


def expected(rows):
    files = {}
    for row in rows:
        files.setdefault(row.name(), (row.data + "\n").encode("ascii"))
    return files


def typical():
    return [Row(1, 0, synthetic(32, 1)), Row(3, 1, synthetic(32, 1)),
            Row(2, 0, synthetic(32, 1, 7)), Row(4, 1, synthetic(255, 255))]


def write(path, data, mode=0o600):
    path.write_bytes(data)
    path.chmod(mode)


class Fixture:
    """Create no pointers outside a new private /tmp staging tree."""
    def __init__(self, source, legacy=False, sync_fault=None, parent=None):
        self.temp = tempfile.TemporaryDirectory(prefix=PREFIX, dir=parent or "/tmp")
        self.base = Path(self.temp.name)
        self.debug = self.base / "source"
        self.root = self.base / "storage"
        self.inbox = self.root / "inbox"
        self.status = self.root / "status"
        self.script = self.base / "reference.sh"
        self.legacy = legacy
        for directory in (self.debug, self.root):
            directory.mkdir(mode=0o700)
        write(self.script, source)
        self.sink = self.debug / "inbox"
        self.feed = self.sink if legacy else self.debug / "inbox2"
        write(self.sink, b"")
        self.set_input(b"")
        self.env = dict(LC_ALL="C", PATH="/usr/bin:/bin", A22X_SMS_DEBUGFS=str(self.debug),
                        A22X_SMS_DIR=str(self.root), A22X_SMS_ONCE="1", A22X_SMS_TICK="0")
        if sync_fault:
            assert sync_fault in ("directory", "file")
            stub = self.base / "stub"
            stub.mkdir(mode=0o700)
            test = "-d" if sync_fault == "directory" else "-f"
            code = f'''#!/bin/sh
if [ "$#" = 1 ] && [ {test} "$1" ]; then
    echo failed > "$A22X_SMS_DIR/sync-fault"
    exit 1
fi
exec /usr/bin/sync "$@"
'''
            write(stub / "sync", code.encode("ascii"), 0o700)
            self.env["PATH"] = str(stub) + ":" + self.env["PATH"]

    def set_input(self, raw):
        if self.feed.exists():
            self.feed.chmod(0o600)
        write(self.feed, raw, 0o600 if self.legacy else 0o400)

    def inputs(self, rows):
        self.set_input(b"".join(row.raw() for row in rows))

    def files(self):
        return {p.name: p.read_bytes() for p in self.inbox.glob("*.hex")}

    def receipts(self):
        lines = self.status.read_text().splitlines()
        assert re.fullmatch(r"started \d+\.\d+", lines.pop(0))
        pattern = re.compile(r"stored and confirmed (\d+)(\.sim[12])? at \d+\.\d+")
        matches = [pattern.fullmatch(line) for line in lines]
        assert all(matches)
        return [(int(m[1]), m[2] or "") for m in matches]

    def run(self, rust, *extra, check=True):
        if rust:
            args = command(PROGRAM) + [str(self.base), "legacy" if self.legacy else "n084", *extra]
        else:
            assert not extra
            args = ["/bin/sh", str(self.script)]
        ret = subprocess.run(args, cwd=self.base, env=self.env, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, timeout=30)
        if check:
            assert ret.returncode == 0 and not ret.stderr
        return ret

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.temp.cleanup()


def script_faults(source):
    result = {}
    for phase in ("file", "directory"):
        with Fixture(source, sync_fault=phase) as f:
            f.inputs(typical()[:1])
            f.run(False)
            assert (f.root / "sync-fault").read_bytes() == b"failed\n"
            confirmed = f.sink.read_bytes() == b"1\n"
            assert confirmed == bool(f.receipts())
            result[phase] = confirmed
    return result


if __name__ == "__main__":
    import json
    if not __debug__:
        raise SystemExit("use Python without -O")
    src = reference()
    with Fixture(src) as f:
        f.inputs(typical())
        f.run(False)
        assert f.files() == expected(typical())
        assert len(f.receipts()) == 4
    faults = script_faults(src)
    print(json.dumps(dict(owner=VERSION, script=DIGEST, faults_confirmed=faults, physical="NOT_RUN")))
