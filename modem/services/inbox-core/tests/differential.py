"""In-memory D18 oracle for Rust tests. Only synthetic records leave stdout."""
import ast
import contextlib
import io
from pathlib import Path
import random
from types import SimpleNamespace as Obj


ROOT = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
SMS = ROOT / "a22x-modem/a22x_sms.py"
DAEMON = ROOT / "a22x-d17-auto-v1/a22x-modemd.py"
codec = {}
exec(compile(SMS.read_bytes(), str(SMS), "exec"), codec)
sms = Obj(**codec)
rng = random.Random(5747)


def frame(payload, dcs=8, ies=b"", pid=0, zone=0, sender=None, flags=0, centre=b""):
    if sender is None:
        sender = bytes([3, 0x91, 0x00, 0xf1])
    head = bytes([len(ies)]) + ies if ies else b""
    if dcs & 0xec in (4, 8) or dcs & 0xf0 == 0xe0 or dcs & 0xf4 == 0xf4:
        ud = head + payload
        udl = len(ud)
    else:
        fill = -len(head) * 8 % 7
        ud = head + sms.pack7(payload, fill)
        udl = (len(head) * 8 + fill) // 7 + len(payload)
    t = bytes([0x62, 0x21, 0x51, 0x21, 0x43, 0x65, zone])
    pdu = (bytes([len(centre)]) + centre + bytes([flags | (64 if head else 0)])
           + sender + bytes([pid, dcs]) + t + bytes([udl]) + ud)
    return bytes([2, 1, 0, 0, 1, len(pdu)]) + pdu


def cases():
    for mti in (1, 2, 3):
        yield bytes([2, 1, 0, 0, 1, 3, 0, mti, 0])
    for n in range(128):
        yield frame([n], dcs=0)
        yield frame([27, n], dcs=0)
    for payload in (b"", b"\xd8\0\0", b"\xdc\0\0", b"\xda\0", "💡Ї".encode("utf-16-be")):
        yield frame(payload)
    for n in range(4096):
        dcs = n % 256
        if dcs & 0xec in (4, 8) or dcs & 0xf0 == 0xe0 or dcs & 0xf4 == 0xf4:
            body = rng.randbytes(rng.randrange(141))
        else:
            body = [rng.randrange(128) for _ in range(rng.randrange(161))]
        ref = rng.randrange(256)
        total = rng.randrange(1, 256)
        index = rng.randrange(1, total+1)
        if n % 3 == 0:
            ies = bytes([0, 3, ref, total, index])
        elif n % 3 == 1:
            ies = bytes([8, 4, n % 127, ref, total, index])
        else:
            ies = b""
        if n % 5 == 0:
            ies += bytes([4, 2, ref, 0, 5, 4, 0, 1, 0, 3])
        if n % 11 == 0:
            ies += bytes([0x70, n % 7]) + rng.randbytes(n % 7)
        if n % 4 == 0:
            codes = sms.to7("Lab€") + [65] * (n % 5)
            sender = bytes([(len(codes) * 7 + 3) // 4, 0xd0]) + sms.pack7(codes)
        else:
            count = n % 21
            sender = bytes([count, 0x81 if n % 2 else 0x91]) + sms.bcd("0" * count)
        yield frame(body, dcs, ies, rng.randrange(256), rng.randrange(256),
                    sender, rng.choice([0, 4, 0x80]), rng.randbytes(n % 11))


def stamp(m):
    tz = m["tz"]
    return (m["time"].replace(" ", "T") + ("-" if tz < 0 else "+")
            + f"{abs(tz)//60:02}:{abs(tz)%60:02}")


def decoder():
    for raw in cases():
        m = sms.decode(raw)
        if m["kind"] != "SMS":
            rendered = "-"
        else:
            pid, dcs, ports = m["part_format"]
            group = ",".join(map(str, m["group"] or ()))
            port_text = ",".join(f"{i}/{b.hex()}" for i, b in ports)
            rendered = "|".join((m["sender"].encode().hex(), stamp(m), m["text"].encode().hex(),
                                 group, str(pid), str(dcs), port_text))
        print("D", raw.hex(), rendered, sep="\t")


class File:
    def __init__(self, number, slot, age, raw):
        suffix = "" if slot is None else f".sim{slot}"
        self.name = f"f{number}{suffix}.hex"
        self.mtime = NOW - age
        self.raw = raw

    def stat(self):
        return Obj(st_mtime=self.mtime)

    def read_text(self):
        return self.raw.hex()


class Directory(list):
    def is_dir(self):
        return True

    def glob(self, pattern):
        assert pattern == "*.hex"
        return iter(self)

    def mkdir(self, **kwargs):
        pass

    def __truediv__(self, name):
        return name


NOW = 2_000_000


def load_consumer():
    # Keep the original methods intact. Never import or initialize the daemon.
    source = ast.parse(DAEMON.read_bytes())
    owner = next(n for n in source.body if isinstance(n, ast.ClassDef) and n.name == "Modemd")
    methods = {"_sms_key", "sms_poll", "sms_repeat", "sms_received"}
    owner.body = [m for m in owner.body if isinstance(m, ast.FunctionDef) and m.name in methods]
    assert len(owner.body) == len(methods)
    owner.bases = owner.decorator_list = []
    source.body = [n for n in source.body if isinstance(n, ast.FunctionDef) and n.name == "sms_file_lane"]
    source.body.append(owner)
    namespace = dict(a22x_sms=sms, time=Obj(time=lambda: NOW),
                     V=lambda _, value: value, SMS_PROPS={}, SMS_PART_WAIT=1800)
    exec(compile(source, str(DAEMON), "exec"), namespace)
    return namespace


def replay():
    ns = load_consumer()
    for trial in range(48):
        past = Directory([File(0, 2, 3 * 86400 + (trial % 3) - 1, frame(b"\0R"))])
        inbox = Directory()
        moved, props, owners = [], {}, {}

        def add(slot, age, body, ies=b"", flags=0):
            inbox.append(File(len(inbox)+1, slot, age, frame(
                body.encode("utf-16-be"), ies=ies, flags=flags)))

        add(2, 1, "R")
        add(1, 1, "R")
        add(None, 60, "U")
        for slot in (1, 2):
            add(slot, 3, "S")
            add(slot, 2, "S", flags=4)
            count = 2 + trial % 8
            for index in range(count, 0, -1):
                ies = bytes([0, 3, 1, count, index])
                add(slot, rng.randrange(1, 120), f"{slot}/{index}", ies)
            for index in (2, 4):
                age = 1800 + (trial % 3) - 1
                add(slot, age, f"P{index}", bytes([8, 4, 0, 1, 6, index]))
        rng.shuffle(inbox)
        print("B", NOW * 10**9, sep="\t")
        for tag, files in [("R", past), ("L", sorted(inbox, key=lambda f: f.mtime))]:
            for f in files:
                print(tag, f.name, f.mtime * 10**9, f.raw.hex(), sep="\t")

        def move(src, name):
            assert name == src.name
            moved.append(name)
            inbox.remove(src)
            past.append(src)

        def publish(kind, obj):
            assert kind == "Sms"
            key = len(props)
            props[key] = obj
            return key

        ns.update(INBOX=inbox, READ=past, os=Obj(replace=move))
        d = ns["Modemd"]()
        d.sms = {}
        d.add = publish
        d.sms_list = lambda: None
        d.persim = Obj(own=lambda path, lane, _: owners.update({path: lane + 1}),
                       note_unattributed=lambda: None, message_signal=lambda *_: None)
        d.mms = Obj(check=lambda: None, collect=lambda *_: False, deliver=lambda _: None)
        with contextlib.redirect_stdout(io.StringIO()):
            assert d.sms_poll()
            count = len(props)
            assert d.sms_poll() and len(props) == count
        rendered = []
        for obj, record in d.sms.items():
            f = props[obj]
            rendered.append("|".join((str(owners[obj]), ",".join(p.name for p in record["files"]),
                                      f["Number"].encode().hex(), f["Timestamp"], f["Text"].encode().hex())))
        print("E", ",".join(moved), ";".join(rendered), sep="\t")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test requires assertions")
    decoder()
    replay()
