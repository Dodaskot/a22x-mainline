"""Compare private regular-file fixtures. Never open or consume a modem queue."""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import subprocess

from runner import command, SYSROOT
from store_candidate import CANDIDATE, source
from store_consumer import consume, messages
from store_fixture import DIGEST, Fixture, PROGRAM, Row, expected, reference, synthetic, typical, write


def sets():
    payloads = [Row(1 + 2 * n + lane, lane, synthetic(n, n, 3))
                for n in range(2, 256) for lane in (0, 1)]
    for index in range(0, len(payloads), 16):
        yield payloads[index:index + 16]
    yield typical()
    yield [Row(2**32-1, 0, synthetic(2, 0)), Row(0, 1, synthetic(2, 0))]
    yield [Row(4_000_000_000 + i, i % 2, synthetic(255, i)) for i in range(16)]
    yield messages()
    yield [Row(4, None, synthetic(23, 11))]
    yield []


def success(f, rows, rust):
    f.inputs(rows)
    before = f.files()
    result = f.run(rust)
    current = {**expected(rows), **before}
    assert f.files() == current
    assert len(list(f.inbox.iterdir())) == len(current)
    assert all(p.stat().st_mode & 0o7777 == 0o600 for p in f.inbox.iterdir())
    assert f.inbox.stat().st_mode & 0o7777 == 0o700
    assert f.status.stat().st_mode & 0o7777 == 0o600
    assert f.receipts() == [(r.seq, "" if r.lane is None else f".sim{r.lane+1}") for r in rows]
    if rows:
        assert f.sink.read_bytes() == f"{rows[-1].seq}\n".encode()
    if rust:
        created = len(current) - len(before)
        assert result.stdout.split() == [b"ok", *(str(x).encode() for x in
                            (created, len(rows)-created, len(rows), 0, len(rows)))]
        assert not (f.root / "confirming.v1").exists()
    assert not result.stderr


def parity(raw, rust):
    checks = records = unique = 0
    for rows in sets():
        legacy = bool(rows and rows[0].lane is None)
        with Fixture(raw, legacy) as f:
            success(f, rows, rust)
            checks += 1
            records += len(rows)
            unique += len(f.files())
    with Fixture(raw) as f:
        success(f, typical(), rust)
        fresh = [Row(20, 1, synthetic(32, 1, 9)), Row(21, 0, synthetic(32, 1, 5))]
        success(f, fresh, rust)
        assert len(f.files()) == 3
    with Fixture(raw) as f:
        success(f, messages(), rust)
        consumer = consume(f)
    return dict(batches=checks, records=records, unique=unique, consumer=consumer)


def malformed(raw):
    good = typical()[0].raw()
    failures = [
        b"\n", good[:-1], good + b"\n", good * 2, good + b"bad\n",
        good.replace(b" 0 ", b" 2 "), good.replace(b" 0 ", b" -1 "),
        good.replace(b" 0 ", b"  "), good.replace(b" 0 ", b" "),
        b"-1" + good[1:], b"01" + good[1:], b"4294967296" + good[1:],
        good[:4] + b"01" + good[6:], good[:14] + b"01" + good[16:],
        good[:-1]+b"0\n", good[:-1]+b"00\n", good[:-1]+b"\r\n",
        good[:-2]+b"\x00\n", good[:-2]+b"\xff\n", good[:-2]+b"A\n",
        b"".join(Row(n, 0, synthetic(2, n)).raw() for n in range(17)),
        b"0"*9000+b"\n",
    ]
    for i, payload in enumerate(failures):
        with Fixture(raw) as f:
            f.set_input(payload)
            ret = f.run(True, check=False)
            assert ret.returncode == 2 and ret.stdout == b"err Snapshot 0\n", i
            assert not f.sink.read_bytes() and not f.receipts()
            assert not f.files() and not ret.stderr
    return len(failures)


def integrity(raw):
    row = typical()[0]
    content = expected([row])[row.name()]
    faults = ("truncated", "second-record", "conflict", "symlink", "links", "fifo",
              "mode", "inbox-mode", "inbox-link", "status-link", "status-links", "marker")
    for mode in faults:
        with Fixture(raw) as f:
            f.inputs([row])
            f.inbox.mkdir(mode=0o700)
            name = f.inbox / row.name()
            other = f.root / "synthetic"
            write(other, content)
            if mode == "truncated":
                write(name, content[:-1])
            elif mode == "second-record":
                write(name, content + b"a\n")
            elif mode == "conflict":
                write(name, (synthetic(32, 9) + "\n").encode())
            elif mode == "symlink":
                name.symlink_to(other)
            elif mode == "links":
                os.link(other, name)
            elif mode == "fifo":
                os.mkfifo(name, mode=0o600)
            elif mode == "mode":
                write(name, content, 0o644)
            elif mode == "inbox-mode":
                f.inbox.chmod(0o755)
            elif mode == "inbox-link":
                alt = f.root / "other"
                f.inbox.rename(alt)
                f.inbox.symlink_to(alt)
            elif mode == "status-link":
                f.status.symlink_to(other)
            elif mode == "status-links":
                os.link(other, f.status)
            elif mode == "marker":
                write(f.root / "confirming.v1", b"")
            ret = f.run(True, check=False)
            assert ret.returncode == 2 and ret.stdout.split()[-1] == b"0", mode
            assert not f.sink.read_bytes() and other.read_bytes() == content
            assert not ret.stderr
    # Crash before publication and between link and unlink.
    for linked in (False, True):
        with Fixture(raw) as f:
            f.inbox.mkdir(mode=0o700)
            name = f.inbox / row.name()
            tmp = f.inbox / (name.name + ".rust-v1.tmp")
            write(tmp, content if linked else content[:8])
            if linked:
                os.link(tmp, name)
            success(f, [row], True)
    return len(faults)


def crash(raw):
    for option in ("--lost", "--crash"):
        with Fixture(raw) as f:
            f.inputs(typical())
            ret = f.run(True, option, check=False)
            assert ret.returncode == (2 if option == "--lost" else 19)
            assert f.sink.read_bytes() == b"1\n"
            assert f.files() == expected(typical()[:1])
            assert not f.receipts()
            assert (f.root / "confirming.v1").read_bytes() == b"pending-v1\n"
            write(f.sink, b"")
            for _ in range(2):
                ret = f.run(True, check=False)
                assert ret.returncode == 2 and ret.stdout == b"err ConfirmationUnknown 0\n"
                assert not f.sink.read_bytes() and not f.receipts()
    return 4


@contextlib.contextmanager
def interactive(f):
    cmd = command(PROGRAM) + [str(f.base), "n084", "--interactive"]
    with subprocess.Popen(cmd, cwd=f.base, env=f.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as proc:
        try:
            assert proc.stdout.readline() == b"ready\n"
            yield proc
            stdout, stderr = proc.communicate(input=b"q\n", timeout=5)
            assert proc.returncode == 0 and not stderr and not stdout
        finally:
            if proc.poll() is None:
                proc.kill()


def request(proc):
    proc.stdin.write(b"r\n")
    proc.stdin.flush()
    return proc.stdout.readline()


def owner(raw):
    with Fixture(raw) as f, interactive(f) as proc:
        f.inputs(typical())
        ret = f.run(True, check=False)
        assert ret.returncode == 2 and ret.stdout == b"err Busy 0\n"
        assert not f.sink.read_bytes()
        assert request(proc) == b"ok 3 1 4 0 4\n"
        assert request(proc) == b"ok 0 0 0 4 4\n"
        f.inputs([Row(1, 1, synthetic(32, 1))])
        assert request(proc) == b"err Conflict 4\n"
        f.inputs([])
        assert request(proc) == b"ok 0 0 0 0 4\n"
        f.inputs([Row(5, 0, synthetic(32, 1, 7))])
        assert request(proc) == b"ok 0 1 1 0 5\n"
        assert len(f.receipts()) == 5


def inject(f, number):
    # Only the private child is traced. Collect fsync return codes alone.
    cmd = ["strace", "-qq", "-e", "trace=fsync", "-e", f"inject=fsync:error=EIO:when={number}",
           str(PROGRAM), str(f.base), "n084"]
    ret = subprocess.run(cmd, capture_output=True, timeout=15, cwd=f.base, env=f.env)
    assert ret.returncode == 2 and b"INJECTED" in ret.stderr, number
    return ret.stdout


def faults(raw):
    failures = 0
    for existing in (False, True):
        for number in range(1, 7):
            with Fixture(raw) as f:
                rows = typical()[:1]
                if existing:
                    success(f, rows, True)
                f.inputs(rows)
                write(f.sink, b"")
                for _ in range(2):
                    assert inject(f, number) == b"err Storage 0\n"
                    assert not f.sink.read_bytes() and not f.receipts()
                    failures += 1
                success(f, rows, True)
    # A failure during post-confirmation cleanup cannot undo an ACK.
    with Fixture(raw) as f:
        f.inputs(typical())
        assert inject(f, 7) == b"err AfterConfirmation 1\n"
        assert f.sink.read_bytes() == b"1\n" and len(f.receipts()) == 1
    return dict(failures=failures, premature=0, cleanup_after_ack=1)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("use Python without -O")
    parser = argparse.ArgumentParser()
    parser.add_argument("--candidate", type=Path)
    parser.add_argument("--rust-only", action="store_true")
    args = parser.parse_args()
    base = reference()
    result = dict(architecture="arm64-qemu" if SYSROOT else "native",
                  elf=hashlib.sha256(PROGRAM.read_bytes()).hexdigest(),
                  malformed=malformed(base), integrity=integrity(base), restart_blocks=crash(base))
    owner(base)
    result["exclusive_owner"] = True
    result["rust"] = parity(base, True)
    if not SYSROOT:
        result["fsync"] = faults(base)
    if not args.rust_only:
        assert result["rust"] == parity(base, False)
        result["baseline"] = DIGEST
        assert result["rust"] == parity(source(args.candidate), False)
        result["candidate"] = CANDIDATE
    print(json.dumps(dict(**result, result="OFFLINE_PASS", physical="NOT_RUN"), sort_keys=True))
