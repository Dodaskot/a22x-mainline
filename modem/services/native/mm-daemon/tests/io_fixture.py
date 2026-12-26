"""An inert n084 peer. Only explicit test responses can complete commands."""
from contextlib import contextmanager
import os
from pathlib import Path
import select
import socket
import struct
from gi.repository import GLib

from staged import prepare, wait, fixture, MM, PROGRAM
from private_fixture import MSG, VOICE, CALL, SMS

USSD = MM + ".Modem.Modem3gpp.Ussd"
NUMBER = "00000001"
CENTRE = bytes.fromhex("03 91 21 f3") + bytes(8)


def pump():
    context = GLib.MainContext.default()
    while context.pending():
        context.iteration(False)


class Deferred:
    def __init__(self, f, path, interface, method, signature="", *args, name=MM):
        self.rows = []
        self.pending = f.bus.call_async(name, path, interface, method, signature, args,
                                        lambda *values:self.rows.append(values),
                                        lambda e:self.rows.append(e.get_dbus_name()), timeout=6)
        f.bus.flush()

    def end(self, expected=()):
        wait(lambda: pump() or self.rows)
        assert self.pending.get_completed() and self.rows == [expected], self.rows
        return self.rows[0]

    def waiting(self):
        pump()
        assert not self.rows and not self.pending.get_completed(), self.rows


class Peer:
    def __init__(self, channel, directory):
        self.sock, self.root = channel, directory
        self.log = []
        self.seq = [0,0,0]
        self.sec = 0
        target, = self.root.glob("mm-*.sock")
        self.target, self.tag, self.slot, self.generation, self.stamp = str(target), 0, 1, 1, 0

    def markers(self):
        return list(self.root.glob("pending.*"))

    def quiet(self, duration=0.07):
        assert not select.select([self.sock], [], [], duration)[0], "unexpected request"

    def read(self, opcode, slot, *, generation=1, part=0, total=0):
        data, path = self.sock.recvfrom(1025)
        assert 32 <= len(data) <= 1024
        header = struct.unpack_from("<8sBBBBQQI", data)
        magic, op, line, n, size, gen, tag, stamp = header
        assert magic == b"A22TX001" and (op,line,n,size,gen) == (opcode,slot,part,total,generation), header
        assert Path(path).parent == self.root and Path(path).name.startswith("mm-")
        self.target, self.tag, self.slot, self.generation, self.stamp = path, tag, slot, gen, stamp
        assert tag not in [tx for *_, tx in self.log]
        self.log.append((op,slot,n,tag))
        if opcode in (7, 8):  # Inventory and tones complete on local submission.
            return data[32:]
        marker = self.root / f"pending.{tag:016x}"
        assert marker.stat().st_mode & 0o777 == 0o600 and marker.stat().st_size == 40
        assert marker.read_bytes()[:8] == b"MMIO02" + bytes([slot, part or int(opcode == 4)])
        assert marker.read_bytes()[8] != 0
        return data[32:]

    def event(self, kind, cmd=0, data=b"", seq=0, *, slot=None, gen=None, tag=None):
        header = struct.pack("<8sBBHQQII", b"A22RX001", kind, slot or self.slot, cmd,
                             gen or self.generation, self.tag if tag is None else tag, seq, self.stamp)
        self.sock.sendto(header+data, self.target)

    def ack(self, outcome=1):
        self.event(outcome)

    def lookup(self, slot):
        assert self.read(4,slot) == b""
        self.seq[slot] += 1
        self.event(2, 0x040a, CENTRE, self.seq[slot])

    def sms(self, *, reject=False):
        self.seq[self.slot] += 1
        self.event(3, 0x0401, bytes([0,int(reject),0,45]), self.seq[self.slot])

    def ussd(self, menu=True):
        self.sec += 1
        data = bytes([2 if menu else 1, 0x44, 4]) + (b"Menu" if menu else b"Done")
        self.event(3, 0x0c08, data, self.sec, tag=0)


@contextmanager
def pair(program=PROGRAM, *, voice=False):
    with fixture(start=False) as f, socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as channel:
        root = prepare(f,program)
        path = f.socket.parent/"peer.sock"
        channel.bind(str(path))
        os.chmod(path,0o600)
        channel.settimeout(4)
        f.command.append({"groups": "--voice-groups-fixture", True: "--voice-fixture"}.get(voice, "--stage-io"))
        f.start()
        yield f,Peer(channel,f.socket.parent),root
