"""Independent paired MM/oFono clients, no real device or system bus."""
from contextlib import contextmanager
import json
import os
import select
import socket
import subprocess
from xml.etree import ElementTree

import dbus

from owner_mm_pair import (ARCHIVE_SHA256, Deferred, ERR, EXT, FDO, M1, M2, MM, MODEM,
                           MODEMS, MROOT, OF, SIMS, SYSROOT, VC, arguments, bridge,
                           card, changes, discovery, fixture, names, owner_args, pair,
                           prepare, properties, refused, secondary, sha, snapshot, take,
                           upstream, wait)
from private_fixture import INTROSPECT, MSG, SMS
from io_fixture import NUMBER
from operations import draft
from sim_links import hidden, visible

MESSAGES = "MessageManager"


def describe(f, extended):
    xml = ElementTree.fromstring(f.mm(MROOT, INTROSPECT, "Introspect"))
    auth = xml.find(f"./interface[@name='{EXT}']")
    assert auth is not None
    signatures = {}
    for member in auth.findall("method"):
        def args(direction):
            return "".join(a.attrib["type"] for a in member.findall("arg")
                           if a.attrib.get("direction", "in") == direction)
        signatures[member.attrib["name"]] = [args("in"), args("out")]
    expected = {"GetSnapshot": ["", "ua{o(outu)}a{o(utb)}"], "Invoke": ["otosav", "av"]}
    if extended:
        expected["VoiceOperations"] = ["", "(uu)"]
    assert signatures == expected, signatures
    return signatures


def invalidated(f, stale):
    refused(f, FDO + "UnknownObject", stale, VC, "Dial", "ss", NUMBER, "default")
    refused(f, FDO + "UnknownObject", stale, MESSAGES, "SendMessage", "ss", NUMBER, "synthetic")
    refused(f, FDO + "UnknownObject", stale, "SupplementaryServices", "Initiate", "s", "*123#")
    refused(f, FDO + "UnknownObject", stale, "SimManager", "GetProperties")


def set_report(f, path):
    f.of(path, MESSAGES, "SetProperty", "sv", "UseDeliveryReports",
         dbus.Boolean(True, variant_level=1))
    assert properties(f, path, MESSAGES)["UseDeliveryReports"]


def check_peer(f, other, ref, expected):
    lines, children = snapshot(f)
    assert not children and lines[MODEMS[other]] == ref
    assert names(f)[other] == expected
    assert properties(f, expected, MESSAGES)["UseDeliveryReports"]
    visible(f, MODEMS[other], SIMS[other])
    return lines


def paths(options, slot, extended):
    modem, sim, other = MODEMS[slot], SIMS[slot], 3-slot
    with pair(options, profile=extended, nr=False) as (f, peer, root):
        signatures = describe(f, extended)
        origin = discovery(f)
        initial = snapshot(f)[0]
        fixed = initial[MODEMS[other]]
        assert initial[modem] == (sim, slot, 1, 0x47)
        for path in origin.values():
            set_report(f, path)
        take(f)
        try:
            f.mm(MROOT, EXT, "Invoke", "otosav", modem, 1, modem, "Cancel", [])
        except dbus.DBusException as error:
            assert error.get_dbus_name() == MM + ".Error.Core.Unauthorized"
        else:
            raise AssertionError("independent MM client obtained Invoke")

        def transition(step, status):
            if slot == 1:
                card(root, event=2+step, status=status)
            else:
                secondary(root, epoch=5+step, boundary=9+3*step, status=status)
            return check_peer(f, other, fixed, origin[other])

        assert set(transition(1, "CARD_NOT_PRESENT")) == {MODEMS[other]}
        hidden(f, modem, sim)
        wait(lambda: names(f) == {other: origin[other]})
        assert changes(f) == [("ModemRemoved", origin[slot])]
        invalidated(f, origin[slot])
        assert set(upstream(f, options.scripts, "list-modems", names(f))) == {origin[other]}
        lock, state, pin = ("PUK_REQUIRED", 4, "puk") if slot == 1 else ("PIN_REQUIRED", 2, "pin")
        assert set(transition(2, lock)) == {MODEMS[other]}
        visible(f, modem, sim)
        assert f.get(modem, MODEM, "UnlockRequired") == state
        wait(lambda: slot in names(f))
        locked = names(f)[slot]
        assert locked.endswith("_g0") and properties(f, locked, "SimManager")["PinRequired"] == pin
        interfaces = properties(f, locked, "Modem")["Interfaces"]
        assert all(OF + "." + iface not in interfaces for iface in (VC, MESSAGES, "SupplementaryServices"))
        assert changes(f) == [("ModemAdded", locked)]
        invalidated(f, origin[slot])
        current = locked
        generations = [1, 0]
        for step in (3, 4):
            radio = transition(step, "READY")[modem]
            assert radio[:2] == (sim, slot) and radio[3] == 0x47
            generation = int(radio[2])
            assert generation > max(generations)
            wait(lambda: names(f).get(slot, "").endswith(f"_g{generation}"))
            fresh = discovery(f)[slot]
            assert changes(f) == [("ModemRemoved", current), ("ModemAdded", fresh)]
            invalidated(f, current)
            assert not properties(f, fresh, MESSAGES)["UseDeliveryReports"]
            set_report(f, fresh)
            visible(f, modem, sim)
            listing = f.cli("-m", modem, "-K")
            assert any(line.partition(":")[2].strip() == sim for line in listing.splitlines())
            assert set(upstream(f, options.scripts, "list-modems", names(f))) == {fresh, origin[other]}
            assert check_peer(f, other, fixed, origin[other])[modem] == radio
            generations.append(generation)
            current = fresh
        peer.quiet()
        assert not peer.log and not peer.markers()
        return dict(slot=slot, extended=extended, authority=signatures, generations=generations,
                    stale_refusals=16, invoke_refusals=1, locked=pin, mmcli_reads=2, list_modems=3,
                    neighbor_unchanged=True, frames=0)


def messages(options, direct, wrapped_first, reject):
    """The ordinary MM queue and the typed authority share the same two lines."""
    wrapped = 3-direct
    with pair(options, profile=False, nr=False) as (f, peer, _):
        radios = discovery(f)
        radio = radios[wrapped]
        set_report(f, radio)
        path_direct = draft(f, MODEMS[direct])
        assert snapshot(f)[1][path_direct] == (direct, 1, False)
        assert not f.mm(MODEMS[wrapped], MSG, "List")
        assert not f.of(radio, MESSAGES, "GetMessages")
        if not wrapped_first:
            a = Deferred(f, path_direct, SMS, "Send")
            peer.lookup(direct)
            peer.read(5, direct, part=1, total=1)
            assert snapshot(f)[1][path_direct] == (direct, 1, True)
            refused(f, ERR + "InProgress", radio, MESSAGES, "SendMessage", "ss", NUMBER, "busy")
            assert not f.mm(MODEMS[wrapped], MSG, "List")
            peer.quiet()
            peer.sms()
            a.end()
            assert f.get(path_direct, SMS, "State") == 5
        take(f)
        queued = f.of(radio, MESSAGES, "SendMessage", "ss", NUMBER, "synthetic")
        assert queued.startswith(radio + "/message_")
        peer.lookup(wrapped)
        peer.read(5, wrapped, part=1, total=1)
        path_wrapped, = f.mm(MODEMS[wrapped], MSG, "List")
        assert path_wrapped != path_direct and f.get(path_wrapped, SMS, "DeliveryReportRequest")
        assert f.get(path_wrapped, SMS, "State") == 4
        assert snapshot(f)[1][path_wrapped] == (wrapped, 1, True)
        assert f.of(radio, MESSAGES, "GetMessages")[0][0] == queued
        assert not f.of(radios[direct], MESSAGES, "GetMessages")
        if wrapped_first:
            a = Deferred(f, path_direct, SMS, "Send")
            wait(lambda: f.get(path_direct, SMS, "State") == 4)
            assert snapshot(f)[1] == {path_direct: (direct, 1, True),
                                      path_wrapped: (wrapped, 1, True)}
            a.waiting()
        peer.quiet()
        peer.sms(reject=reject)
        if wrapped_first:
            peer.lookup(direct)
            peer.read(5, direct, part=1, total=1)
            peer.sms()
            a.end()
        wait(lambda: not f.of(radio, MESSAGES, "GetMessages"))
        wait(lambda: not peer.markers())
        events = take(f)
        terminal = [str(args[1]) for path, iface, name, _, args in events
                    if path == queued and iface == OF + ".Message" and name == "PropertyChanged"
                    and args[0] == "State"]
        assert terminal == ["failed" if reject else "sent"], terminal
        assert f.get(path_wrapped, SMS, "State") == (0 if reject else 5)
        assert f.get(path_direct, SMS, "State") == 5
        assert snapshot(f)[1] == {path_direct: (direct, 1, False),
                                  path_wrapped: (wrapped, 1, False)}
        order = [wrapped, direct] if wrapped_first else [direct, wrapped]
        assert [(op, lane) for op, lane, _, _ in peer.log] == [(op, i) for i in order for op in (4, 5)]
        assert all(row[3] == 0x47 for row in snapshot(f)[0].values())
        peer.quiet()
        return dict(mm=direct, ofono=wrapped, order=order, mm_busy_refusal=not wrapped_first,
                    ofono_state=terminal[0], mm_state="sent", repeats=0, frames=len(peer.log))


def lost_sms(options, slot, replacement):
    """Late success cannot transfer a pending message or clear the uncertainty marker."""
    with pair(options, profile=False, nr=False) as (f, peer, root):
        radios = discovery(f)
        initial = radios[slot]
        modem, other = MODEMS[slot], 3-slot
        take(f)
        queued = f.of(initial, MESSAGES, "SendMessage", "ss", NUMBER, "synthetic")
        peer.lookup(slot)
        peer.read(5, slot, part=1, total=1)
        message, = f.mm(modem, MSG, "List")
        assert snapshot(f)[1][message] == (slot, 1, True)
        assert properties(f, queued, "Message")["State"] == "pending"
        marker, = peer.markers()
        original = marker.read_bytes()
        if replacement:
            if slot == 1:
                card(root, event=9)
            else:
                secondary(root, epoch=8, boundary=21)
            peer.sms()
            wait(lambda: names(f).get(slot, "").endswith("_g2"))
            lines, children = snapshot(f)
            assert lines[modem][2] == 2 and not children
            assert not f.mm(modem, MSG, "List")
            invalidated(f, initial)
        else:
            peer.ack(3)
            wait(lambda: not f.of(initial, MESSAGES, "GetMessages"))
            assert snapshot(f)[0][modem][3] == 0x47 | 32
            assert f.get(message, SMS, "State") == 0
            refused(f, ERR + "NotAvailable", initial, MESSAGES, "SendMessage", "ss", NUMBER, "new")
            peer.sms()
        assert names(f)[other] == radios[other]
        for radio in names(f).values():
            assert not f.of(radio, MESSAGES, "GetMessages")
        refused(f, FDO + "UnknownObject", queued, "Message", "GetProperties")
        peer.quiet()
        events = take(f)
        terminal = [str(args[1]) for path, iface, name, _, args in events
                    if path == queued and iface == OF + ".Message" and name == "PropertyChanged"
                    and args[0] == "State"]
        assert terminal == ["failed"], terminal
        removed = [(str(path), str(args[0])) for path, iface, name, _, args in events
                   if iface == OF + ".MessageManager" and name == "MessageRemoved"]
        assert removed == [(initial, queued)]
        assert peer.markers() == [marker] and marker.read_bytes() == original
        assert [(op, lane) for op, lane, _, _ in peer.log] == [(4, slot), (5, slot)]
        return dict(slot=slot, replacement=replacement, marker_retained=True,
                    late_success_ignored=True, result=terminal[0], frames=2, repeats=0)


@contextmanager
def stopping_owner(f, args):
    # The normal, intentional MM owner loss must be the sole reason for exit.
    with subprocess.Popen(args, env=f.environment, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True) as worker:
        try:
            assert select.select([worker.stdout], [], [], 10)[0]
            assert worker.stdout.readline() == "READY\n"
            assert f.bus.name_has_owner(OF)
            yield worker
            assert worker.returncode != 0
            out, err = worker.communicate(timeout=2)
            assert not out and err == "Error: Owner\n", err
        finally:
            if worker.poll() is None:
                worker.terminate()


def restart(options):
    """Reusing generation 1 after the MM peer exits must not reuse an old oFono path."""
    with fixture(start=False) as f, socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as channel:
        prepare(f, options.mm)
        sock = f.socket.parent / "peer.sock"
        channel.bind(str(sock))
        os.chmod(sock, 0o600)
        f.command.append("--stage-io")
        previous = {}
        identities = set()
        for iteration in range(2):
            # Keep prior sockets intact. A replacement gets a distinct source.
            existing = set(f.socket.parent.glob("mm-*.sock"))
            f.start()
            assert len(set(f.socket.parent.glob("mm-*.sock")) - existing) == 1
            front = stopping_owner if iteration == 0 else bridge
            with front(f, owner_args(f, options.owner)) as worker:
                identities.add(f.bus.get_name_owner(MM))
                radios = discovery(f)
                assert [snapshot(f)[0][m][2] for m in (M1, M2)] == [1, 1]
                for slot, path in radios.items():
                    assert not properties(f, path, MESSAGES)["UseDeliveryReports"]
                    if previous:
                        assert path not in previous.values()
                        invalidated(f, previous[slot])
                    else:
                        set_report(f, path)
                assert not select.select([channel], [], [], 0.1)[0]
                assert not list(f.socket.parent.glob("pending.*"))
                if iteration == 0:
                    previous = radios
                    f.shutdown()
                    assert worker.wait(timeout=5) != 0
                    wait(lambda: not f.bus.name_has_owner(OF))
                    assert not f.bus.name_has_owner(MM)
                    assert not select.select([channel], [], [], 0.1)[0]
        assert len(identities) == 2
        return dict(mm_peers=2, reused_generation=1, stale_refusals=8, frames=0)


def run(opt):
    assert opt.mm6 and not opt.previous
    checks = [paths(opt, s, profile) for s in (1, 2) for profile in (False, True)]
    sms = [messages(opt, s, first, fail) for s in (1, 2)
           for first in (False, True) for fail in (False, True)]
    lost = [lost_sms(opt, s, changed) for s in (1, 2) for changed in (False, True)]
    identities = restart(opt)
    assert sha(opt.mm) == opt.mm_sha256 and sha(opt.owner) == opt.owner_sha256
    print(json.dumps(dict(result="OFFLINE_PASS", bus="private dbus-daemon", qemu=bool(SYSROOT),
                          mm=opt.mm_sha256, owner=opt.owner_sha256, upstream=ARCHIVE_SHA256,
                          physical="NOT_RUN", service="NOT_RUN", paths=checks, paired_sms=sms,
                          lost_sms=lost, restart=identities), sort_keys=True))


if __name__ == "__main__":
    run(arguments())
