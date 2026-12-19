"""Independent fault injection into an unchanged SHA-pinned store script."""
import argparse
import hashlib
import json
from pathlib import Path
import shlex
import subprocess

from store_fixture import Fixture, Row, synthetic, expected, write, HERE, SCRIPT

COMMIT = "ce1a4ce89a334bff3da52aa2a784153cfeb5f7de"
CANDIDATE = "990a8d841d90a9e0b1fdcb87c726e12aa96c27409ed8715f50603803b36f71a5"
TOOLS = ("cut", "sha256sum", "mkdir", "sleep", "mktemp", "sync", "mv", "rm", "wc")
SYNC = '''case "$1" in
    "$A22X_SMS_DIR/inbox") kind=directory ;;
    "$A22X_SMS_DIR/inbox/..") kind=parent ;;
    "$A22X_SMS_DIR/inbox/../..") kind=ancestor ;;
    "$A22X_SMS_DIR/inbox/"*) kind=file ;;
    *) exit 99 ;;
esac
echo "$kind" >> "$A22X_SMS_DIR/sync-trace"
if [ "$kind" = "$FAULT" ]; then exit 1; fi
'''


def source(path=None):
    if path:
        raw = path.read_bytes()
    else:
        raw = subprocess.run(["git", "-C", HERE, "cat-file", "blob", COMMIT + ":" + SCRIPT],
                             check=True, stdout=subprocess.PIPE, timeout=10).stdout
    if hashlib.sha256(raw).hexdigest() != CANDIDATE:
        raise RuntimeError("unqualified storage script")
    return raw


def arm_tool(root, name):
    return ["/usr/bin/qemu-aarch64", "-L", str(root), str(root / "usr/bin" / name)]


def setup(f, root):
    wrappers = f.base / "wrappers"
    wrappers.mkdir(mode=0o700)
    for name in TOOLS:
        program = arm_tool(root, name) if root else [f"/usr/bin/{name}"]
        stub = "#!/bin/sh\n" + (SYNC if name == "sync" else "")
        stub += 'exec ' + shlex.join(program) + ' "$@"\n'
        write(wrappers / name, stub.encode(), 0o700)
    f.env["PATH"] = str(wrappers)
    f.shell = arm_tool(root, "dash") if root else ["/bin/sh"]


def run(f, row, phase, present):
    f.inputs([row])
    write(f.sink, b"")
    trace = f.root / "sync-trace"
    write(trace, b"")
    f.env["FAULT"] = phase
    ret = subprocess.run(f.shell + [str(f.script)], cwd=f.base, env=f.env,
                         capture_output=True, timeout=30)
    assert ret.returncode == 0 and not ret.stdout and not ret.stderr
    order = ("file", "directory", "parent", "ancestor")
    expected_trace = list(order[:order.index(phase) + 1] if phase else order)
    assert trace.read_text().splitlines() == expected_trace, (phase, "unexpected sync order")
    assert f.receipts() == ([] if phase else [(row.seq, f".sim{row.lane + 1}")])
    assert f.sink.read_bytes() == (b"" if phase else f"{row.seq}\n".encode())
    assert len(list(f.inbox.iterdir())) == int(present or phase != "file")


def qualify(raw, root):
    failed = successes = restored = 0
    for lane in (0, 1):
        for fault in ("file", "directory", "parent", "ancestor"):
            with Fixture(raw) as f:
                setup(f, root)
                first = Row(1, lane, synthetic(32, 1))
                changed = Row(2, lane, synthetic(32, 1, 7))
                for _ in range(2):
                    run(f, first, fault, False)
                    failed += 1
                run(f, first, "", False)
                successes += 1
                assert f.files() == expected([first])
                for _ in range(2):
                    run(f, changed, fault, True)
                    failed += 1
                    assert f.files() == expected([first])
                run(f, changed, "", True)
                successes += 1
                assert f.files() == expected([first])
                restored += 1
    result = dict(result="OFFLINE_PASS", sha256=CANDIDATE, physical="NOT_RUN",
                  sync_failures=failed, acks_after_fault=0, success_acks=successes,
                  recovered=restored, lanes=2, stages=["file","directory","parent","ancestor"])
    if root:
        result["arch"] = "arm64-qemu-dash"
        result["tools"] = {name: hashlib.sha256((root / "usr/bin" / name).read_bytes()).hexdigest()
                           for name in ("dash", *TOOLS)}
    else:
        result["arch"] = "host-sh"
    return result


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("use Python without -O")
    parser = argparse.ArgumentParser()
    parser.add_argument("script", type=Path, nargs="?")
    parser.add_argument("--sysroot", type=Path)
    args = parser.parse_args()
    root = args.sysroot.resolve(strict=True) if args.sysroot else None
    print(json.dumps(qualify(source(args.script), root), sort_keys=True))
