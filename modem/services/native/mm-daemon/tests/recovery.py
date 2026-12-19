"""Exercise the selected Rust MM and a private NM on synthetic HOME and PDN events."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import select
import struct
import time

import dbus
import dbus.lowlevel as wire

from adapters import primary_reply
from audio import pair
from data import (A, ACTIVE, BEARER, BEARERS, DEVICE, IDS, Network, NM, P, PATH, PORTS,
                  ROOT, U, UUID, counts, spin)
from profiles import inputs, markers, received, update
from staged import (M1, M2, MM, MODEM, PROGRAM, RUN, SIMPLE, SYSROOT, refused, secondary, sha,
                    snapshot, write)

OTHER = ROOT + "/Settings/8"
SETTINGS = NM + ".Settings.Connection"


class PrivateNM(Network):
    """No mutation is accepted except one exact, journaled SIM1 activation."""
    def __init__(self, fixture, root):
        self.root = root
        self.fault = ""
        self.reads = 0
        self.directed = []
        self.after = None
        super().__init__(fixture, 0)

    def handler(self, conn, msg):
        if msg.get_type() != wire.MESSAGE_TYPE_METHOD_CALL:
            return
        path, method = msg.get_path(), msg.get_member()
        args = msg.get_args_list()
        reply = wire.MethodReturnMessage(msg)
        try:
            assert msg.get_sender() == self.f.bus.get_name_owner(MM)
            assert msg.get_destination() == conn.get_unique_name() and not msg.get_auto_start()
            if method == "ListConnections":
                paths = [] if self.fault == "missing" else [PATH]
                if self.fault == "duplicate":
                    paths.append(OTHER)
                reply.append(A(paths), signature="ao")
            elif method == "GetSettings":
                assert path in (PATH, OTHER) and msg.get_interface() == SETTINGS
                self.reads += 1
                con = {"type": "gsm", "uuid": UUID, "autoconnect": self.fault != "disabled",
                       "interface-name": PORTS[int(self.fault == "port")]}
                gsm = {"device-id": IDS[int(self.fault == "foreign")], "home-only": True}
                reply.append({"connection": con, "gsm": gsm,
                              "ipv4": {"route-metric": dbus.Int64(1040)}}, signature="a{sa{sv}}")
                if self.after is not None:
                    effect, self.after = self.after, None
                    effect()
            elif method == "GetAll" and path in (PATH, OTHER):
                assert args == [SETTINGS]
                changed = self.fault == "version" or self.fault == "edit" and self.reads >= 2
                reply.append({"VersionId": dbus.UInt64(11 + changed)}, signature="a{sv}")
            elif method == "GetAll" and path == DEVICE and args == [NM + ".Device"]:
                active = self.state != 30
                paths = [PATH]
                if self.fault == "ambiguous" or self.fault == "last" and self.reads >= 3:
                    paths.append(OTHER)
                if self.fault == "unavailable":
                    paths = []
                fields = dict(Managed=self.fault != "unmanaged", Autoconnect=self.fault != "device-off",
                              DeviceType=U(8), State=U(self.state),
                              StateReason=dbus.Struct([U(self.state), U(0)], signature="uu"),
                              Udi=M1, Interface=PORTS[0], IpInterface="a22x0",
                              ActiveConnection=P(ACTIVE if active else "/"), AvailableConnections=A(paths))
                reply.append(fields, signature="a{sv}")
            elif method in ("ActivateConnection", "DeactivateConnection", "Disconnect"):
                self.directed.append(str(method))
                assert self.directed == ["ActivateConnection"]
                assert path == ROOT and msg.get_interface() == NM
                assert args == [PATH, DEVICE, "/"] and self.state == 30
                outstanding, = markers(self.root)
                data = outstanding.read_bytes()
                assert len(data) == 40 and data[:9] == b"MMIO02\x01\x00\x01"
                assert all(struct.unpack_from("<3Q", data, 16))
                if self.fault == "lost":
                    return wire.HANDLER_RESULT_HANDLED
                if self.fault == "refused":
                    reply = wire.ErrorMessage(msg, NM + ".Error.Failed", "synthetic")
                else:
                    reply.append(P(ACTIVE), signature="o")
            else:
                return super().handler(conn, msg)
            self.calls.append(str(method))
            conn.send_message(reply)
        except Exception as exc:
            self.errors.append(type(exc).__name__)
            conn.send_message(wire.ErrorMessage(msg, NM + ".Error.Failed", "synthetic refusal"))
        return wire.HANDLER_RESULT_HANDLED


@contextlib.contextmanager
def selected(options, enabled=True):
    with contextlib.ExitStack() as stack:
        readers = []

        def configure(root):
            inputs(root, failure=True)
            (root / "run").chmod(0o700)
            (root / "etc/a22x/data-sim").write_text("1\n")
            fd = os.open(root / "n084/home_request_v1", os.O_RDWR | os.O_NONBLOCK | os.O_CLOEXEC)
            stack.callback(os.close, fd)
            readers.append(fd)

        with pair(options, prepare_inputs=configure, adapters=enabled) as (f, n, root):
            nm = PrivateNM(f, root)
            stack.callback(nm.close)
            yield f, nm, root, readers[0]
            assert not nm.writes and not received(readers[0])
            n.quiet(.01)


def steady(seconds=.65):
    end = time.monotonic() + seconds
    spin(lambda: time.monotonic() >= end)


def pdn(root, up):
    path = root / "n084/state"
    data = path.read_bytes()
    old, new = (b"pdn=0", b"pdn=5") if up else (b"pdn=5", b"pdn=0")
    assert data.count(old) == 1
    update(path, data.replace(old, new))


def cue(f):
    spin(lambda: select.select([f.service.stdout], [], [], 0)[0], 7)
    return f.service.stdout.readline().strip()


def connect(nm):
    nm.state = 40
    ok, response = nm.request(M1, SIMPLE, "Connect", "a{sv}", {"ip-type": U(4)})
    assert ok and list(response) == [BEARERS[0]], (ok, response)
    nm.state = 100


def connected(f, active):
    return (bool(f.get(BEARERS[0], BEARER, "Connected")) == active
            and f.get(M1, MODEM, "State") == (11 if active else 8)
            and not f.get(M2, MODEM, "Bearers"))


def watched(f, nm, root, fd, delay):
    spin(lambda: received(fd), 7)
    packet = os.read(fd, 4096)
    assert len(packet) == 168 and struct.unpack_from("<3Q", packet) == (1, 193, RUN)
    primary_reply(root / "n084")
    spin(lambda: not markers(root), 6)
    spin(lambda: "GetSettings" in nm.calls)
    if delay:
        nm.after = lambda: time.sleep(.22)
    nm.state = 100
    ok, response = nm.request(M1, SIMPLE, "Connect", "a{sv}", {"ip-type": U(4)})
    assert ok and list(response) == [BEARERS[0]], (ok, response)
    assert connected(f, True)
    try:
        line = cue(f)
    except RuntimeError as err:
        raise AssertionError((nm.calls, nm.errors, f.service.poll())) from err
    assert line == "WATCH_CONFIRMED", (line, nm.calls)
    assert not markers(root) and not nm.directed
    assert set(counts(root)) == {"ip", "iptables", "ip6tables"}
    return snapshot(f)[0]

def run(options, fault):
    with selected(options, fault != "no-authority") as (f, nm, root, reader):
        if fault == "no-authority":
            spin(lambda: "GetSettings" in nm.calls)
            nm.state = 100
            ok, _ = nm.request(M1, SIMPLE, "Connect", "a{sv}", {"ip-type": U(4)})
            assert ok and connected(f, True)
            before = snapshot(f)[0]
        else:
            before = watched(f, nm, root, reader, fault == "slow")
        start = len(nm.calls)
        count = len(counts(root))
        nm.state = 30
        if fault == "manual":
            ok, _ = nm.request(M1, SIMPLE, "Disconnect", "o", "/")
            assert ok
        pdn(root, False)
        spin(lambda: connected(f, False))
        assert not nm.directed and not markers(root)
        nm.fault = fault
        nm.reads = 0
        if fault == "slow":
            nm.after = lambda: time.sleep(.22)
        elif fault == "slow-loss":
            def withdraw():
                time.sleep(.22)
                pdn(root, False)
            nm.after = withdraw
        elif fault == "card":
            def change_query():
                path = root / "n084/sim-card-status"
                before = path.read_text()
                after = before.replace("query=READY", "query=OTHER", 1)
                assert before != after
                write(path, after)
            nm.after = change_query
        elif fault == "peer":
            nm.after = lambda: secondary(root / "n084", epoch=6, boundary=12)
        elif fault == "owner":
            nm.after = lambda: nm.bus.release_name(NM)
        elif fault == "active":
            nm.state = 100
        elif fault == "home":
            # A user override invalidates automatic APN selection.
            path = root / "etc/a22x/apn"
            path.touch(mode=0o600)
        elif fault == "sealed":
            # Changing a pinned input invalidates the entire selected process.
            path = root / "run/a22x-selected/lib/a22x-volte/media-stock.json"
            path.write_bytes(b'{"data_profiles_v1":{}}\n')
        pdn(root, True)
        if fault == "sealed":
            spin(lambda: f.service.poll() is not None, 6)
            assert f.service.returncode == 73 and not nm.directed and not markers(root)
            f.shutdown()
            assert not f.bus.name_has_owner(MM)
        elif fault in ("ok", "slow", "lost", "refused"):
            try:
                spin(lambda: bool(nm.directed) or f.service.poll() is not None, 6)
            except RuntimeError as err:
                raise AssertionError((nm.calls[start:], nm.errors, f.service.poll())) from err
            assert nm.directed == ["ActivateConnection"], (nm.calls[start:], f.service.poll())
            if fault == "lost":
                spin(lambda: f.service.poll() is not None, 6)
                assert f.service.returncode == 73 and len(markers(root)) == 1
                retained, = markers(root)
                receipt = retained.read_bytes()
                f.shutdown()
                assert not f.bus.name_has_owner(MM)
                refused(f)
                assert retained.read_bytes() == receipt and markers(root) == [retained]
            else:
                spin(lambda: not markers(root), 6)
                # The directed NM reply does not publish an MM bearer.
                assert connected(f, False)
                if fault in ("ok", "slow"):
                    connect(nm)
                    assert connected(f, True)
                    assert len(counts(root)) == 2 * count
                    assert snapshot(f)[0][M2] == before[M2]
                else:
                    assert len(counts(root)) == count
                steady()
                assert not markers(root)
        else:
            if fault not in ("manual", "no-authority", "home"):
                spin(lambda: "ListConnections" in nm.calls[start:])
            steady()
            assert f.service.poll() is None, (fault, f.service.poll())
            assert not nm.directed and not markers(root) and connected(f, False)
            assert len(counts(root)) == count and nm.after is None
            if fault == "peer":
                assert snapshot(f)[0][M2][2] > before[M2][2]
        assert len(nm.directed) <= 1
        return dict(case=fault, writes=nm.directed, reads=nm.reads, markers=len(markers(root)),
                    publications=len(counts(root)) // count)


CASES = ("ok", "slow", "slow-loss", "missing", "duplicate", "ambiguous", "last", "unavailable", "disabled",
         "device-off", "unmanaged", "port", "foreign", "version", "edit", "active", "manual",
         "owner", "card", "peer", "home", "sealed", "no-authority", "refused", "lost")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    parser.add_argument("--case", choices=CASES, action="append")
    options = parser.parse_args()
    outcomes = [run(options, name) for name in options.case or CASES]
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), result="OFFLINE_PASS",
                          outcomes=outcomes, physical="NOT_RUN"), sort_keys=True))
