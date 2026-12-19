"""Generate decision bits from the packaged Python methods using only fakes."""
import ast
from pathlib import Path
import re
import stat
import struct
from types import SimpleNamespace as NS

ROOT = Path(__file__).resolve().parents[2]
SRC = ROOT / "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/lib/sim2_profile.py"


class FakeOS:
    O_CREAT, O_EXCL, O_NOFOLLOW, O_NONBLOCK = 1, 2, 4, 8
    O_CLOEXEC, O_WRONLY, O_RDONLY = 16, 32, 64
    data = b""
    mode = 0o600

    def open(self, path, flags, mode=None):
        if mode is not None:
            assert flags == 55 and mode == 0o600
            self.path = path.name
            self.data = b""
        else:
            assert flags == 92
        return 100

    def write(self, fd, data):
        assert fd == 100
        self.data = data
        return len(data)

    def close(self, fd):
        assert fd == 100

    def read(self, fd, size):
        assert fd == 100 and size == 33
        return self.data[:size]

    def fstat(self, fd):
        assert fd == 100
        return NS(st_mode=stat.S_IFREG | self.mode, st_uid=0, st_nlink=1)


fake = FakeOS()
tree = ast.parse(SRC.read_bytes(), str(SRC))
names = {"accepted", "policy_read", "prefer", "auto", "marked"}
methods = {"file", "claim", "restore"}
items = [n for n in tree.body if
         isinstance(n, ast.FunctionDef) and n.name in names or
         isinstance(n, ast.Assign) and getattr(n.targets[0], "id", None) in {"VALUE", "MARKER"}]
cls = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "AutomaticProfile")
cls.body = [n for n in cls.body if isinstance(n, ast.FunctionDef) and n.name in methods]
assert len(items) == len(names) + 2 and len(cls.body) == len(methods)
scope = dict(os=fake, re=re, stat=stat, struct=struct, GLib=NS(Variant=lambda t, v: v))
exec(compile(ast.Module(items + [cls], []), str(SRC), "exec"), scope)
ref = NS(**scope)


def profile(case, other, second):
    row = {
        "connection": {"type": "gsm", "autoconnect": not bool(case & 4)},
        "gsm": {"auto-config": not bool(case & 1), "home-only": bool(case & 8),
                "sim-operator-id": "00102" if case & 2 else "00101"},
        "ipv4": {"method": "auto", "never-default": bool(case & 16)},
        "ipv6": {"method": "ignore" if case & 32 else "auto"},
        "user": {"data": {}},
        "fixture": {"opaque": [1, 2, 3]},
    }
    if case & 64:
        row["gsm"]["initial-eps-bearer-configure"] = True
    if case & 128:
        row["gsm"]["apn"] = ""
    if other:
        row["gsm"]["device-id"] = "elsewhere"
        if second and case & 256:
            row["fixture"]["opaque"][2] = 4
    if second and case & 1024 and not other:
        row["fixture"]["opaque"][0] = 5
    return row


def decision(case):
    gen = ref.policy_read("fixture", "00101", bool(case & 512))
    action = next(gen)
    step = 0
    calls = 0
    try:
        while True:
            calls += 1
            if action[3] == "GetNameOwner":
                value = ":1.19"
            elif action[3] == "ListConnections":
                step += 1
                value = [action[1] + "/2", action[1] + "/1"]
            else:
                assert action[3] == "GetSettings"
                value = profile(case, action[1].endswith("/2"), step == 2)
            action = gen.send(value)
    except StopIteration as done:
        return bool(done.value), calls


for i in range(2048):
    result, count = decision(i)
    print("N", i, int(result), count)

adapter = ref.AutomaticProfile()
adapter.root = Path("fixture")
adapter.valid = lambda *a, **k: True
key = (1000000000, 1, 3)
body = struct.pack("<4Q", 1, 11, 2000000000, 2)
for kind in ("lookup", "attach", "pair"):
    adapter.claim(kind, key, body if kind == "pair" else b"")
    print("J", kind, fake.path, fake.data.hex() or "-")


def restore(phase=3, event=11, head=11, serial=1, source=2000000000, control=2):
    cut = NS(receipts=((), (serial, phase, event)), head=head, source=source, control=control)
    req = NS(inspect=lambda: cut, resolve=lambda *args: args)
    try:
        return adapter.restore(req, cut, key) == (1, 10, head, 11)
    except ValueError:
        return False


for mode in range(0o10000):
    fake.mode = mode
    print("M", mode, int(restore()))
fake.mode = 0o600
for i in range(1024):
    print("R", i, int(restore(phase=2 + (i & 3), event=0 if i & 4 else 11,
                              head=9 + ((i >> 3) & 15), serial=1 + bool(i & 128),
                              source=2000000000 + bool(i & 256), control=2 + bool(i & 512))))
