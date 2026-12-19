# SPDX-License-Identifier: MIT
"""Project synthetic health bytes and exercise thread-affine Records windows."""
import ast
import hashlib
import json
from pathlib import Path
import re
import stat
import subprocess
import sys
from types import SimpleNamespace

SOURCE = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/lib/sim2_profile.py"
source = SOURCE.read_bytes()
assert hashlib.sha256(source).hexdigest() == "3e49b2d5c2ee8c6313a00ddbc5ee90f268f33a76a77f20ad06f3ca5748cce135"
allowed = {"Unavailable", "_check", "_project", "_identity", "_open_once", "Records"}
tree = ast.parse(source)
tree.body = [node for node in tree.body if getattr(node, "name", "") in allowed
             or isinstance(node, ast.Assign) and node.targets[0].id in ("_HEALTH", "_BOUNDS")]
env = dict(re=re, stat=stat, _ROOT="synthetic", get_ident=lambda: 1)
exec(compile(tree, "sim2_profile.py", "exec"), env)
Unavailable = env["Unavailable"]
bounds = env["_BOUNDS"]


class Source:
    """No OS calls. All identities, opens, reads and closes are in memory."""
    O_RDONLY, O_CLOEXEC, O_NOFOLLOW, O_DIRECTORY, O_NONBLOCK = 1, 2, 4, 8, 16
    path = SimpleNamespace(realpath=lambda name: name)
    getuid = geteuid = staticmethod(lambda: 0)

    def __init__(self):
        self.open_handles = set()
        self.calls = []
        self.pending = None
        self.entries = {"synthetic": 1, **{k: i for i, k in enumerate([*bounds, "state"], 2)}}

    def stat(self, name, *, follow_symlinks, dir_fd=None):
        assert follow_symlinks is False
        if dir_fd:
            assert dir_fd == "synthetic" and dir_fd in self.open_handles
        key = name.removeprefix("synthetic/")
        mode = stat.S_IFDIR | 0o500 if key == "synthetic" else stat.S_IFREG | 0o400
        return SimpleNamespace(st_uid=0, st_gid=0, st_mode=mode, st_dev=1,
                               st_ino=self.entries[key], st_nlink=1)

    def open(self, name, flags, dir_fd=None):
        if dir_fd:
            assert dir_fd == "synthetic" and dir_fd in self.open_handles and flags == 23
        else:
            assert name == "synthetic" and flags == 15
        assert name not in self.open_handles
        self.open_handles.add(name)
        return name

    def close(self, handle):
        self.open_handles.remove(handle)

    def fstat(self, handle):
        assert handle in self.open_handles
        return self.stat(handle, follow_symlinks=False)

    def read(self, handle, size):
        assert handle in self.open_handles
        if self.pending is None:
            assert size == 1
            return b""
        self.calls.append((handle, size))
        raw, action = self.pending
        self.pending = None
        if action == "lost":
            raise OSError()
        if action == "during":
            self.records.close()
        if action == "nested":
            try:
                self.records.read("home_v1", 513)
                raise AssertionError("unexpected nested read")
            except Unavailable:
                pass
        return raw[:size]


def render(values):
    return ",".join(map(str, values))


def reference(op, action, name, limit, raw):
    if op == "P":
        try:
            return env["_project"](raw, lambda *args: render(args))
        except Unavailable:
            return "-"
    src = env["os"] = Source()
    env["get_ident"] = lambda: 1
    rec = src.records = env["Records"](SimpleNamespace(_HomeHealth=lambda *args: render(args)))
    if action == "closed":
        rec.close()
        rec.close()
    if action == "wrong":
        env["get_ident"] = lambda: 2
    src.pending = raw, action
    try:
        if op == "H":
            result = rec.health()
        else:
            assert rec.read(name, limit) == raw
            result = "same"
    except Unavailable:
        result = "-"
    assert not src.open_handles
    if src.calls:
        assert src.calls == [(name, limit)]
    closed = rec.closed
    env["get_ident"] = lambda: 1
    src.pending = b"ok\n", "normal"
    try:
        follow = rec.read("home_v1", 513) == b"ok\n"
    except Unavailable:
        follow = False
    assert not src.open_handles
    return f"{result} {int(closed)} {len(src.calls)} {int(follow)} {int(rec.closed)}"


def states():
    data = dict(t_first="1", blocked="2", error="-3", stop="4", finished="5")

    def blob(fields):
        return (" ".join(k + "=" + v for k, v in fields.items()) + "\n").encode()

    valid = blob(data)
    yield valid
    yield blob(dict(reversed(list(data.items()))))
    yield b"\n  " + valid.replace(b" ", b"\n  ") + b"\n"
    yield valid.rstrip()
    yield b""
    yield b"\n"
    for k in data:
        yield blob({a:b for a,b in data.items() if a != k})
        yield valid + f"{k}=1\n".encode()
    for k in [*data, "unknown_2"]:
        for v in ("0", "00", "01", "1", "4294967295", "4294967296",
                  "2147483647", "2147483648", "-2147483648", "-2147483649",
                  "-9999999999", "-10000000000", "-01", "-1", "-0", "+0", "+1",
                  "0x0", "0xa", "0xABC", "0x00000000", "0xffffffff", "0x100000000",
                  "18446744073709551616", "9"*20, "9"*21, "1_0", "", "1=2", "0X4"):
            yield blob({**data, k:v})
    for k in ("", "b", "ab2_0", "A", "_", "1", "k+", "x"*63, "x"*64):
        yield blob({**data, k:"1"})
    yield valid + b"other=2 other=3\n"
    for i in range(256):
        yield valid + b"x" + bytes([i]) + b"=2\n"
    for size in (8191, 8192, 8193, 8200):
        yield valid.ljust(size-1) + b"\n"


def cases():
    for raw in states():
        yield "P", "normal", "state", 8193, raw
        yield "H", "normal", "state", 8193, raw
    for name, limit in [*bounds.items(), ("state", 8193)]:
        for actor in ("closed", "wrong", "during", "lost", "nested", "normal"):
            yield "H" if name == "state" else "R", actor, name, limit, next(states())
        for size in (0, 1, limit-1, limit, limit+1, 8193):
            yield "R", "normal", name, size, b"a\n"
    for name, limit in bounds.items():
        for raw in (b"", b"\n", b"a=0", b"v=2 -S_\n", b"a"*(limit-2)+b"\n",
                    b"a"*(limit-1)+b"\n", b"a"*limit+b"\n"):
            yield "R", "normal", name, limit, raw
        for i in range(256):
            yield "R", "normal", name, limit, bytes([i]) + b"\n"
    for name in ("bogus", "sec", "HOME_V1", "home_v1/", "home_v1.extra", "state"):
        yield "R", "normal", name, 513, b"v=1\n"


if __name__ == "__main__":
    assert len(sys.argv) > 1
    rows = list(dict.fromkeys(cases()))
    queries = [f"{op} {action} {name} {limit} {raw.hex()}\n" for op, action, name, limit, raw in rows]
    results = subprocess.run(sys.argv[1:], check=True, input="".join(queries),
                             text=True, stdout=subprocess.PIPE).stdout.splitlines()
    for index, (case, line, actual) in enumerate(zip(rows, queries, results, strict=True)):
        expected = reference(*case)
        scope = {"P":"_project", "H":"Records.health", "R":"Records.read"}[case[0]]
        print(json.dumps(dict(id=index, scope=scope, actor=case[1], python=expected,
                              rust=actual, input_sha256=hashlib.sha256(line.encode()).hexdigest())))
        assert expected == actual, (scope, index, expected, actual)
