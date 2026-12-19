"""Synthetic-only source-bound reference for the MM event parser."""
import ast
from binascii import unhexlify
import ctypes
import hashlib
import io
from pathlib import Path
import subprocess
import sys

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE / "python"))
from a22x_mm_core import EventSelector

COMMIT = "86d02b1ee86b895226685000fb2016bd4f87c94b"
SOURCE = "packaging/a22x/modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py"
SHA = "4f9692b7b82f8d37c052e4bb384d42da0459b2aa169d6184693903bbf7731b0a"


NEXT = "5b4d0051c9aa99db8915b56e1b30dbd45ccfc008"
NEXT_SHA = "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"


def read_source(commit=COMMIT, sha=SHA):
    data = subprocess.check_output(["git", "-C", HERE, "cat-file", "blob", commit + ":" + SOURCE])
    assert hashlib.sha256(data).hexdigest() == sha
    return data


def function_node(data):
    tree = ast.parse(data)
    node, = [n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "_new_events"]
    return node


def same_reference():
    older = function_node(read_source())
    newer = function_node(read_source(NEXT, NEXT_SHA))
    assert ast.dump(older) == ast.dump(newer)
    return NEXT_SHA


def reference(*, disk=False):
    function = function_node(read_source())
    # Only the pure row decoder and a test reader. Never execute module initialization.
    module = ast.Module(body=[function], type_ignores=[])
    namespace = {"unhexlify": unhexlify}
    if not disk:
        namespace["open"] = lambda data, mode, buffering: io.BytesIO(data)
    exec(compile(module, "<pinned MM decoder>", "exec"), namespace)
    return namespace["_new_events"]


def library():
    path = HERE / "target/release/liba22x_mm_core.so"
    pin = hashlib.sha256(path.read_bytes()).hexdigest()
    lib = ctypes.CDLL(path)
    return EventSelector(lib), lib, pin


def make_snapshot(calls, start, count, size, lane=0):
    # Three inert snapshots, synthetic monotonic counters, no modem reads.
    assert 0 <= start <= 10000000 and count <= 64 and 0 <= size <= 600
    payload = (b"3f" * size)
    label = b"" if calls else b"ipc" + str(lane).encode() + b" 7f7f/2 "
    return b"".join(f"{seq} {1000000000+seq} ".encode() + label + payload + b"\n"
                    for seq in range(start, start + count))
