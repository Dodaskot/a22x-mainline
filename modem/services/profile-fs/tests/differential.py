"""Synthetic AST oracle. No daemon imports, OS reads in the reference or payload dumps.

The pipe carries only pass/fail bits for the Rust unit test. The Python OS
object consists exclusively of in-memory synthetic metadata and byte strings.
"""
import ast
import hashlib
import json
from pathlib import Path
import re
import stat
import sys
from types import SimpleNamespace


SOURCE = (Path(__file__).resolve().parents[2] /
          "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/lib/sim2_profile.py")
NODES = ("state", "home_head_v1", "dual_v1", "home_v1")


def meta(mode, inode, uid=0, gid=0, links=1):
    return SimpleNamespace(st_mode=mode, st_dev=1, st_ino=inode,
                           st_uid=uid, st_gid=gid, st_nlink=links)


class Synthetic:
    # Private tokens local to this in-memory model.
    O_RDONLY, O_CLOEXEC, O_NOFOLLOW, O_DIRECTORY, O_NONBLOCK = (1, 2, 4, 8, 16)
    path = SimpleNamespace(realpath=lambda name: name)
    root = "synthetic"
    directory = meta(stat.S_IFDIR | 0o700, 1)
    entries = {name: meta(stat.S_IFREG | 0o400, i) for i, name in enumerate(NODES, 2)}

    def getuid(self):
        return self.real

    def geteuid(self):
        return self.effective

    def stat(self, name, *, dir_fd=None, follow_symlinks=True):
        assert not follow_symlinks
        if name == self.root:
            return self.directory
        assert dir_fd == 1 or name.startswith(self.root + "/")
        return self.entries[name.removeprefix(self.root + "/")]

    def fstat(self, fd):
        return self.directory if fd == 1 else self.file

    def open(self, name, flags, *, dir_fd=None):
        expected = self.O_RDONLY | self.O_CLOEXEC | self.O_NOFOLLOW
        if name == self.root:
            assert dir_fd is None and flags == expected | self.O_DIRECTORY
            return 1
        assert dir_fd == 1 and flags == expected | self.O_NONBLOCK
        self.file = self.entries[name]
        return 2

    def read(self, fd, bound):
        assert fd == 2
        data, self.remaining = self.remaining[:bound], self.remaining[bound:]
        return data

    def close(self, fd):
        self.closed.append(fd)


def reference(raw, synthetic):
    names = {"Unavailable", "_check", "_identity", "_open_once", "Records"}
    selected = []
    for node in ast.parse(raw).body:
        if isinstance(node, (ast.ClassDef, ast.FunctionDef)) and node.name in names:
            selected.append(node)
        if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name):
            if node.targets[0].id == "_BOUNDS":
                selected.append(node)
    assert len(selected) == 6
    module = ast.Module(body=selected, type_ignores=[])
    assert not any(isinstance(n, (ast.Import, ast.ImportFrom)) for n in ast.walk(module))
    scope = {"os": synthetic, "stat": stat, "_ROOT": synthetic.root,
             "re": re, "get_ident": lambda: 1, "__name__": __name__}
    exec(compile(module, "synthetic_profile_policy", "exec"), scope)
    return scope


def decisions(raw):
    fake = Synthetic()
    ref = reference(raw, fake)
    result = bytearray()

    def compare(function, *args):
        try:
            function(*args)
        except ref["Unavailable"]:
            result.append(0)
        else:
            result.append(1)

    for directory in (False, True):
        for kind in (stat.S_IFREG, stat.S_IFDIR, stat.S_IFLNK, stat.S_IFIFO):
            for mode in range(0o10000):
                for uid, gid, links in ((0, 0, 1), (0, 0, 2), (0, 1, 1), (1, 0, 1), (1, 1, 1)):
                    compare(ref["_identity"], meta(mode | kind, 2, uid, gid, links), directory)
    assert len(result) == 163840 and sum(result) == 2049
    for fake.real, fake.effective in ((0, 0), (0, 1), (1, 0), (1, 1)):
        compare(ref["Records"], SimpleNamespace(_HomeHealth=object()))
    assert result[-4:] == bytes([1, 0, 0, 0])
    bounds = {"state": 8193, **ref["_BOUNDS"]}
    for node in NODES:
        maximum = bounds[node] - 1
        frames = [bytes([byte, 10]) for byte in range(256)]
        frames.extend(b"\n" * n for n in (0, 1, maximum - 1, maximum, maximum + 1))
        for fake.remaining in frames:
            fake.closed = []
            compare(ref["_open_once"], node, bounds[node], (1, 1), (1, fake.entries[node].st_ino))
            assert fake.closed == [2, 1]
    assert len(result) == 164888
    return result


if __name__ == "__main__":
    source = SOURCE.read_bytes()
    answers = decisions(source)
    summary = {"source_sha256": hashlib.sha256(source).hexdigest(),
               "metadata": 163840, "process_ids": 4, "framing": 1044,
               "total": len(answers), "accepted": sum(answers)}
    if sys.argv[1:] == ["--pipe-decisions"]:
        assert not sys.stdout.isatty()
        sys.stdout.buffer.write(answers)
        print(json.dumps(summary, sort_keys=True), file=sys.stderr)
    else:
        print(json.dumps(summary, sort_keys=True))
