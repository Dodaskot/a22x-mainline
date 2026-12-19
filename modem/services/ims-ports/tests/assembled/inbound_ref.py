"""Drive unchanged IMS class bodies against in-memory, synthetic events."""
import ast
import ipaddress
from collections import OrderedDict, deque
from pathlib import Path
import re
import struct
import sys
from types import SimpleNamespace as NS

N = 10**9
trace = []
environment = {}


def record(group, operation, args, value):
    fields = [group, operation, ",".join(map(str, args)) or "-", str(value), ",".join(trace) or "-"]
    print("\t".join(fields))
    trace.clear()


class Clock:
    left = right = wall = now = 0

    def boot(self, _):
        left = self.left
        self.left = self.right
        return left


class Descriptor:
    def __init__(self, mode):
        self.mode = mode
        if mode != "missing":
            self.recvmsg = True

    def setsockopt(self, level, option, on):
        assert level == 1 and on == 1
        trace.append(f"activate-{option}")
        if self.mode == "fail":
            raise OSError()


clock = Clock()
local, peer, other = ("2001:db8::1", "2001:db8::2", "2001:db8::3")


def inet_pton(family, key):
    assert family == 10
    try:
        return ipaddress.IPv6Address(key).packed
    except ValueError as exc:
        raise OSError() from exc


addr = {name:inet_pton(10, value) for name, value in [("local",local), ("peer",peer), ("other",other)]}
socket = NS(socket=Descriptor, AF_INET6=10, inet_pton=inet_pton,
            MSG_CTRUNC=8, MSG_TRUNC=32, SOL_SOCKET=1, IPPROTO_TCP=6,
            CMSG_SPACE=lambda size: trace.append(f"space-{size}") or 16+size)
machine = NS(machine="aarch64")
time = NS(CLOCK_BOOTTIME=7, clock_gettime_ns=clock.boot, time_ns=lambda: clock.wall,
          clock_gettime=lambda _: clock.now)
os = NS(uname=lambda: machine)
platform = NS(platform="linux")


def load(source):
    keep = {"ArrivalClock", "ArrivedText", "DeliveryTimes", "SipRecords", "ImsInbound",
            "header", "headers", "transaction_key", "status"}
    selected = [d for d in ast.parse(source.read_bytes()).body
                if isinstance(d, (ast.ClassDef, ast.FunctionDef)) and d.name in keep]
    assert {d.name for d in selected} == keep
    environment.update(socket=socket, time=time, os=os, sys=platform, re=re, struct=struct,
                       deque=deque, OrderedDict=OrderedDict,
                       subprocess=NS(SubprocessError=RuntimeError))
    exec(compile(ast.Module(selected, type_ignores=[]), source.name, "exec"), environment)
    return NS(**environment)


def stamp(now, age):
    return None if now < 0 else (now, age)


def pair(value):
    return "-" if value is None else "%d:%d" % value


def clocks(p):
    for left, wall, right in [(0, 100*N, 0), (0, 100*N, 1_000_000),
                              (3, 10, 4), (0, 100*N, 1_000_001), (1, 100*N, 0)]:
        clock.left, clock.wall, clock.right = left, wall, right
        got = p.ArrivalClock.sample()
        result = "-"
        if got:
            # Exercise each sampled component through the public observer.
            probes = []
            for extra in [0, -2_000_001, -2_000_000, 2_000_000, 2_000_001]:
                c = p.ArrivalClock()
                c.since, c.offset = got[1], got[2]
                clock.left = clock.right = right + N
                clock.wall = wall + N + (right-left+1)//2 + extra
                raw = struct.pack("=qq", *divmod(wall, N))
                probes.append(pair(c.observe([(1, 64, raw)], 0)))
            result = "/".join(probes)
        record("clock", "sample", [left, wall, right], result)
    for kernel, arch, mode in [
            ("linux", "x86_64", "ok"), ("linux", "aarch64", "ok"),
            ("other", "x86_64", "ok"), ("linux", "other", "ok"),
            ("linux", "aarch64", "wrong"), ("linux", "aarch64", "missing"),
            ("linux", "aarch64", "slow"), ("linux", "aarch64", "fail"),
            ("linux", "aarch64", "ok")]:
        platform.platform, machine.machine = kernel, arch
        clock.left, clock.wall, clock.right = 0, 100*N, 2_000_000 if mode == "slow" else 0
        descriptor = object() if mode == "wrong" else Descriptor(mode)
        c = p.ArrivalClock.enable(descriptor)
        record("clock", "enable", [kernel, arch, mode], int(c is not None))
    for mode in ["short", "long", "missing", "extra", "duplicate", "other", "ctrunc",
                 "trunc", "slow", "ok"]:
        observe(p, c, mode, 5*N, 0, 102, 3)
    for sec, ns in [(99, N-1), (100, 0), (100, -1), (100, N), (105, 0), (105, 1),
                    (-1, 0), (2**63-1, 0)]:
        observe(p, c, "ok", 5*N, 0, sec, ns)
    for now in [60*N-1, 60*N]:
        observe(p, c, "ok", now, 0, 100, 0)
    for mode, drift in [("ok", 2_000_000), ("trunc", 2_000_001), ("ok", 2_000_000),
                        ("missing", 2_000_001), ("ok", 2_000_001)]:
        observe(p, c, mode, 61*N, drift, 160, 1)
    observe(p, c, "ok", 62*N, 2_000_001, 161, 2_000_001)


def observe(p, c, mode, now, drift, sec, ns):
    clock.left = clock.right = now
    clock.wall = 100*N + now + drift
    if mode == "slow":
        clock.left -= 1_000_001
    raw = struct.pack("=qq", sec, ns)
    fields = [(1, 64, raw)]
    if mode == "short":
        fields = [(1, 64, raw[:-1])]
    elif mode == "long":
        fields = [(1, 64, raw+b"x")]
    elif mode == "missing":
        fields = []
    elif mode == "duplicate":
        fields *= 2
    elif mode == "other":
        fields = [(0, 64, raw), (1, 65, raw)]
    elif mode == "extra":
        fields.extend([(0, 64, raw), (1, 65, raw)])
    flags = {"trunc": 32, "ctrunc": 8}.get(mode, 0)
    result = c.observe(fields, flags)
    record("clock", "observe", [mode, now, drift, sec, ns], pair(result))


def delivery(p):
    def observe(text):
        _, _, event, _, offset = text.split()
        trace.append(f"{event}-{offset}")
        if failing:
            raise ValueError()

    failing = False
    clock.left = clock.right = N
    times = p.DeliveryTimes(observe, 1, 2, 3)
    # Observe the first relative offset, then keep the same window and budget.
    times.emit("udp-invite", None)
    record("delivery", "new", [1, 2, 3], "-")
    for channel, src, dst, words, size, flags in [
            (3, 1, 2, 5, 20, 2), (3, 1, 2, 5, 20, 18), (3, 2, 1, 5, 20, 2),
            (4, 1, 2, 5, 20, 2), (3, 1, 2, 6, 20, 2), (3, 1, 2, 4, 20, 2),
            (3, 1, 2, 5, 19, 2), (3, 1, 2, 15, 60, 130), (3, 1, 2, 5, 20, 4)]:
        data = bytearray(68)
        struct.pack_into("!HH", data, 8, src, dst)
        data[20:22] = bytes([words << 4, flags])
        times.tcp(channel, data, size+8, None)
        record("delivery", "tcp", [channel, src, dst, words, size, flags], "-")
    for message in ["INVITE ", "CANCEL ", "NOTIFY ", "INFO ",
                    "SIP/2.0 200 OK\r\ncseq:\t123\tSubscribe\r\n\r\n",
                    "SIP/2.0 200 OK\r\n\r\nCSeq: 33 SUBSCRIBE",
                    "SIP/2.0 403 Test\r\nCSeq: 33 SUBSCRIBE\r\n\r\n"]:
        times.udp(message, None)
        record("delivery", "udp", [message.encode().hex()], "-")
        for t in [(5, 1), None]:
            value = p.ArrivedText.attach(message, t)
            record("delivery", "attach", [message.encode().hex(), int(t is not None)],
                   str(value).encode().hex()+"."+pair(getattr(value, "timing", None)))
    cases = [(N, N, 0), (N+1, N, 1), (2*N, 0, 2), (3*N, 4*N, 0)]
    cases += [(i*N, -1, 0) for i in range(4, 33)]
    cases += [(i*N, i*N, age) for i, age in [(60, 0), (61, N), (62, 1), (121, 0)]]
    for now, received, age in cases:
        clock.left = clock.right = now
        failing = now == 3*N
        times.emit("udp-invite", stamp(received, age))
        record("delivery", "emit", [now, received, age, int(failing)], "-")


def request(method, number, compact=False):
    via, field = ("v", "l") if compact else ("Via", "Content-Length")
    return (f"{method} sip:item@invalid SIP/2.0\r\n{via}: SIP/2.0/TCP local;branch=b{number}\r\n"
            f"From: x\r\nTo: y\r\nCall-ID: c{number}\r\nCSeq: {number} {method}\r\n"
            f"{field}: 0\r\n\r\n")


def reply(method, number):
    return "SIP/2.0 200 OK\r\n" + request(method, number).partition("\r\n")[2]


class Fixture:
    """Mock all resource boundaries. No imports from the transport module."""
    def __init__(self, p):
        self.p = p
        self.frames = deque()
        self.drop_note = False
        self.output_ok = True
        self.tun = object()
        self.listener = NS(close=lambda: trace.append("drop-listener"), accept=self.accept)
        os.close = lambda link: trace.append("drop-link")
        os.write = self.write
        os.read = self.read
        environment["_private_listener"] = self.begin
        self.stream = p.ImsInbound(local, peer, 2, 1, 3, 4, self.note)
        self.log("new", [local, peer])

    def log(self, op, args, result="-"):
        s = self.stream
        readers = "".join("o" if r is self.tun else "l" if r is self.listener else "r"
                          for r in s.readers()) or "-"
        delay = int(s.retry) if s.retry is not None else "-"
        record("stream", op, args, f"{result}|{readers}|{s.epoch}|{len(s.pending)}|{delay}")

    def note(self, label):
        trace.append(label.removeprefix("IMS stream "))
        if self.drop_note:
            raise OSError()

    def begin(self, me, remote, server):
        trace.append(f"begin-{me}-{remote}-{server}")
        if self.entry == "missing":
            raise OSError()
        return self.tun, self.listener

    def write(self, link, data):
        assert link is self.tun
        trace.append("put-"+data.hex())
        if self.entry == "full":
            raise BlockingIOError()
        if self.entry == "failed":
            raise OSError()
        return len(data)-int(self.entry == "short")

    def read(self, link, limit):
        assert link is self.tun and limit == 65575
        trace.append("out")
        if not self.frames:
            raise BlockingIOError()
        kind = self.frames.popleft()
        if kind == "fail":
            raise OSError()
        if kind == "ended":
            return b""
        self.output_ok = kind != "refused"
        frame = bytearray(60)
        if kind == "body":
            frame.extend(b"ordinary-message")
        frame[0], frame[6] = 0x40 if kind == "version" else 0x60, 17 if kind == "protocol" else 6
        frame[8:24] = addr["other" if kind == "local" else "local"]
        frame[24:40] = addr["other" if kind == "peer" else "peer"]
        struct.pack_into("!H", frame, 4, 21 if kind == "declared" else len(frame)-40)
        struct.pack_into("!HH", frame, 40, 9 if kind == "source" else 2, 9 if kind == "destination" else 1)
        return frame[:-1] if kind == "short" else frame

    def _send_inner(self, channel, protocol, data):
        assert protocol == 6
        trace.append(f"forward-{channel}-{data.hex()}")
        if not self.output_ok:
            raise OSError()

    def accept(self):
        trace.append("accept")
        if self.candidate == "blocked":
            raise BlockingIOError()
        if self.candidate == "fail":
            raise OSError()
        c = Connection(self)
        return c, (other if self.candidate == "other" else peer, 6 if self.candidate == "port" else 1)

    def receive(self, now, action="ok", age=1, header=(3, 1, 2, 5, 20, 2)):
        channel, source, dest, words, size, flags = header
        segment = bytearray(max(20, size))
        struct.pack_into("!HH", segment, 0, source, dest)
        segment[12:14] = bytes([words << 4, flags])
        if size > 20:
            segment[20:] = bytes(range(size-20))
        self.entry = action
        clock.now = now
        self.drop_note = action == "no-note"
        matched = self.stream.matches(channel, segment[:size])
        self.stream.receive(channel, segment[:size], stamp(now*N if age >= 0 else -1, age))
        self.drop_note = False
        self.log("receive", [now, action, age, *header], int(matched))

    def process(self, mask, data="-", candidate="ok", frames="-"):
        s = self.stream
        self.chunk = data
        self.candidate = candidate
        if frames != "-":
            self.frames.extend(frames.split("/"))
        ordered = dict(o=self.tun, l=self.listener, r=s.conn)
        ready = [ordered[c] for c in mask if ordered[c] is not None]
        s.process(ready, self)
        self.log("process", [mask, data, candidate, frames])

    def take(self):
        channel, text = self.stream.take()
        timing = pair(getattr(text, "timing", None))
        self.log("take", [], f"{channel}:{text.encode().hex()}:{timing}")

    def answer(self, method, seq, outcome="ok", frames="-"):
        self.tx = outcome
        if frames != "-":
            self.frames.extend(frames.split("/"))
        try:
            value = str(int(self.stream.answer(reply(method, seq), self)))
        except OSError:
            value = "error"
        self.log("answer", [method, seq, outcome, frames], value)

    def close(self, all_readers=True):
        if all_readers:
            self.stream.close()
        else:
            self.stream.disconnect()
        self.log("close" if all_readers else "disconnect", [])


class Connection:
    def __init__(self, parent):
        self.parent = parent
        self.connected = False

    def close(self):
        trace.append("drop-connection" if self.connected else "decline")

    def setblocking(self, mode):
        assert not mode
        if not self.connected:
            self.connected = True
            trace.append("select")

    def settimeout(self, seconds):
        self.timeout_ms = int(seconds*1000)

    def sendall(self, message):
        trace.append(f"reply-{self.timeout_ms}-{message.hex()}")
        if self.parent.tx == "fail":
            raise OSError()

    def recv(self, limit):
        trace.append(f"read-{limit}")
        data = self.parent.chunk
        if data == "blocked":
            raise BlockingIOError()
        if data == "fail":
            raise OSError()
        return b"" if data == "eof" else bytes.fromhex(data)


def streams(p):
    def connected():
        f = Fixture(p)
        f.receive(100)
        f.process("l")
        return f

    for me, remote in [("invalid", peer), (local, "127.0.0.1"), (local, "2001:db8:::2"),
                       ("2001:0db8:0:0:0:0:0:1", peer)]:
        try:
            path = p.ImsInbound(me, remote, 2, 1, 3, 4, None)
            value = path.local.hex()+"."+path.remote.hex()
        except OSError:
            value = "error"
        record("stream", "address", [me, remote], value)
    f = Fixture(p)
    for header in [(4, 1, 2, 5, 20, 2), (3, 1, 3, 5, 20, 2), (3, 2, 1, 5, 20, 2),
                   (3, 1, 2, 4, 20, 2), (3, 1, 2, 6, 20, 2), (3, 1, 2, 5, 19, 2),
                   (3, 1, 2, 5, 20, 18)]:
        f.receive(1, header=header)
    f.receive(2, "missing")
    f.receive(31)
    f.receive(32, "no-note")
    f.receive(32, "ok", 1, header=(3, 1, 2, 6, 49, 16))
    f.process("l", candidate="other")
    f.process("l", candidate="port")
    f.process("l", candidate="blocked")
    f.process("l")
    f.process("l")
    f.receive(33, "full", 2)
    f.process("rl", "blocked")
    f.process("olr", request("INVITE", 1, True).encode().hex(), frames="ok/short/version/protocol/declared/local/peer/source/destination/body")
    f.take()
    f.answer("INVITE", 1, frames="ok")
    f.answer("INVITE", 2)
    f.receive(34, "ok", 13)
    for i, method in enumerate(["NOTIFY", "ACK", "PRACK", "UPDATE", "BYE", "OPTIONS", "OTHER"], 2):
        f.process("r", request(method, i).encode().hex())
        f.take()
    chunk = (request("CANCEL", 9) + request("INVITE", 10)).encode()
    f.process("r", chunk[:15].hex())
    f.process("r", chunk[15:].hex())
    f.take()
    f.take()
    f.process("o", frames="/".join(["ok"]*33))
    f.process("o")
    f.process("rl", "eof")
    f.answer("INVITE", 1)
    f.close(False)
    f.process("l")
    f.receive(35, "ok", -1)
    f.process("r", request("INVITE", 1).encode().hex())
    f.take()
    f.answer("INVITE", 1, "fail")
    f.answer("INVITE", 1)
    f.process("l")
    f.receive(36, "short")
    f.close()
    f.close()

    for kind in ["fail", "ended", "refused"]:
        f = connected()
        f.process("orl", "eof", frames=kind)
    f = connected()
    f.process("r", "fail")
    f = connected()
    f.process("l", candidate="fail")
    f = connected()
    f.receive(101, "failed")
    f = connected()
    f.process("r", b"malformed\r\n\r\n".hex())
    f.process("l")
    f.process("r", (request("OPTIONS", 3)*32).encode().hex())
    f.process("r", request("OPTIONS", 4).encode().hex())
    f.process("l")
    f.process("r", (request("OPTIONS", 5)*33).encode().hex())
    f.close()
    f = connected()
    f.process("r", request("NOTIFY", 1).encode().hex())
    f.take()
    f.answer("NOTIFY", 1, frames="fail")

    f = connected()
    for seq in ("0", "0000000001", "4294967295"):
        f.process("r", request("OPTIONS", seq).encode().hex())
        f.take()
        f.answer("OPTIONS", seq)
        f.answer("NOTIFY", seq)
    for old, new in [("branch=b0", "branch=b1"), ("Call-ID: c0", "Call-ID: c2"),
                     ("CSeq: 0", "CSeq: 1"), ("CSeq: 0 ", "CSeq: 0  "),
                     ("Via:", "v:"), ("Call-ID:", "i:")]:
        msg = reply("OPTIONS", "0").replace(old,new)
        result = f.stream.answer(msg, f)
        f.log("key", [msg.encode().hex()], int(result))
    for op, old, new in [
            ("invalid-answer", "Call-ID: c0", "Subject: c0"),
            ("invalid-answer", "CSeq: 0 OPTIONS", "CSeq: 4294967296 OPTIONS"),
            ("ambiguous-answer", "Call-ID: c0", "Call-ID: c0\r\nCall-ID: c1"),
            ("ambiguous-answer", "CSeq: 0 OPTIONS", "CSeq: 0 OPTIONS\r\nCSeq: 1 OPTIONS")]:
        msg = reply("OPTIONS", "0").replace(old, new)
        result = f.stream.answer(msg, f)
        expected = op == "ambiguous-answer"
        assert result is expected
        assert trace == ([f"reply-250-{msg.encode().hex()}", "out", "reply-200"] if expected else [])
        f.log(op, [msg.encode().hex()], int(result))
    for cseq in ["4294967296 OPTIONS", "00000000001 OPTIONS", "0 INVITE"]:
        msg = request("OPTIONS", "8").replace("CSeq: 8 OPTIONS", "CSeq: "+cseq)
        f.process("r", msg.encode().hex())
        channel, returned = f.stream.take()
        assert channel == 3 and returned == msg and trace == ["rx-OPTIONS"]
        assert not hasattr(returned, "timing")
        f.log("invalid-take", [msg.encode().hex()], "accepted")
    f.close()

    # 256 distinct replies. A duplicate refreshes recency before eviction.
    f = connected()
    for i in [*range(1, 257), 1, 257]:
        f.process("r", request("OPTIONS", i).encode().hex())
        f.take()
    for i in (1, 2, 3, 257):
        f.answer("OPTIONS", i)
    f.close()


if __name__ == "__main__":
    source = Path(sys.argv[1])
    module = load(source)
    clocks(module)
    delivery(module)
    streams(module)
