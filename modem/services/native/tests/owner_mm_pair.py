"""Independent, private-MM oFono qualification. Synthetic datagrams only."""
import argparse
from collections import Counter
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import select
import socket
import struct
import subprocess
import sys
import time

import dbus

from ofono_bridge import client
from owner_diff import OFONO_VOICE_ACK_SHA, legacy as python_owner
from owner_mm_unbound import unbound
from reference import Source
from ofono_client import ARCHIVE_SHA256, clients
from runner import command
from ofono_owner import (ERR, FDO, PROGRAM, SYSROOT, bridge, fixture, names,
                         owner_args, properties, refused, take)
from private_fixture import CALL, MM, MODEM, MROOT, OF, REG, SIM, VOICE

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE / "mm-daemon/tests"))
from staged import EXT, M1, M2, S1, S2, card, prepare, secondary, sha, snapshot, state, wait
from io_fixture import Deferred, Peer, USSD, pump

LTE = 1 << 14
NR = 1 << 15
VC = "VoiceCallManager"
SUP = "SupplementaryServices"
MODEMS = {1: M1, 2: M2}
SIMS = {1: S1, 2: S2}


def indication(root, scg, *, mismatch=False, stale=False, replace=False):
    """Update the optional node without changing its pinned file identity."""
    text = (root / "sim2_v2").read_text().strip().replace("version=2", "version=1", 1)
    if mismatch:
        text = text.replace("channel=195", "channel=193")
    boot = 1 if stale else time.clock_gettime_ns(time.CLOCK_BOOTTIME)
    node = root / "sim2_nr_v1"
    if replace:
        node.rename(root / "retired-nr")
    fd = os.open(node, os.O_CREAT | os.O_WRONLY | os.O_TRUNC | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "w", encoding="ascii") as stream:
        stream.write(f"{text} observed_boot_ns={boot} scg={scg}\n")


@contextmanager
def pair(options, *, profile=True, nr=True, python=False):
    with fixture(start=False) as f, socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as channel:
        root = prepare(f, options.mm)
        if nr:
            indication(root, 0)
        sock = f.socket.parent / "peer.sock"
        channel.bind(str(sock))
        os.chmod(sock, 0o600)
        channel.settimeout(4)
        f.command.append("--voice-fixture" if profile else "--stage-io")
        f.start()
        mm = f.bus.get_name_owner(MM)
        args = owner_args(f, options.owner)
        assert args[-5] == mm and int(args[-3]) == f.service.pid
        implementation = python_owner(f, Source()) if python else bridge(f, args)
        with implementation as owner:
            ofono = f.bus.get_name_owner(OF)
            if profile:
                try:
                    f.mm(MROOT, EXT, "VoiceOperations")
                except dbus.DBusException as error:
                    assert error.get_dbus_name() == MM + ".Error.Core.Unauthorized"
                else:
                    raise AssertionError("an independent client obtained the private profile")
            yield f, Peer(channel, f.socket.parent), root
            assert owner.poll() is None and f.service.poll() is None
            assert mm == f.bus.get_name_owner(MM) and ofono == f.bus.get_name_owner(OF)
        if python:
            options.traces.append(json.loads((f.socket.parent / "trace.json").read_text()))


def upstream(f, scripts, name, radios):
    """Treat the unmodified oFono client's output as a separate observation."""
    sections = {}
    for line in client(f, scripts, name).splitlines():
        if line.startswith("[ "):
            path = line.split()[1]
            assert path not in sections
            sections[path] = []
        elif line.strip():
            sections[path].append(line.strip())
    assert set(sections) == set(radios.values())
    return sections


def discovery(f):
    lines, children = snapshot(f)
    assert not children and set(lines) == set(MODEMS.values())
    radios = names(f)
    assert set(radios) == {1, 2} and len(set(radios.values())) == 2
    for slot, modem in MODEMS.items():
        radio = radios[slot]
        sim, actual, generation, flags = lines[modem]
        assert actual == slot and sim == SIMS[slot] and generation > 0
        assert radio.endswith(f"_g{generation}")
        assert f.get(modem, MODEM, "Sim") == sim and f.get(sim, SIM, "Active")
        info = properties(f, radio, "Modem")
        assert info["Name"] == f"A22x SIM {slot}" and info["Online"] and info["Powered"]
        assert info["Model"] == f.get(modem, MODEM, "Model")
        assert all(OF + "." + iface in info["Interfaces"] for iface in
                   ("SimManager", "NetworkRegistration", VC, "MessageManager"))
        assert flags & 1 and not f.of(radio, VC, "GetCalls")
        fields = properties(f, radio, "SimManager")
        assert fields["Present"] and fields["PinRequired"] == "none"
        assert not {"SubscriberIdentity", "CardIdentifier"}.intersection(fields)
    return radios


def report(f, radios):
    out = []
    for slot, modem in MODEMS.items():
        net = properties(f, radios[slot], "NetworkRegistration")
        fields = properties(f, radios[slot], "Modem")
        out.append(dict(slot=slot, bits=int(f.get(modem, MODEM, "AccessTechnologies")),
                        registration=int(f.get(modem, REG, "RegistrationState")),
                        status=str(net.get("Status")), technology=net.get("Technology"),
                        strength=net.get("Strength"), capabilities=fields.get("Capabilities"),
                        current=int(f.get(modem, MODEM, "CurrentCapabilities")),
                        signal=f.get(modem, MODEM, "SignalQuality")))
    return out


def changes(f):
    return [(member, str(args[0])) for _, iface, member, _, args in take(f)
            if iface == OF + ".Manager"]


def turnover(options, rapid, profile):
    with pair(options, profile=profile) as (f, peer, root):
        initial = discovery(f)
        take(f)
        rows = []
        for i in range(3):
            previous = names(f)
            indication(root, 1)
            wait(lambda: f.get(M2, MODEM, "AccessTechnologies") == (LTE | NR))
            secondary(root, epoch=8 + i, boundary=21 + 5*i)
            lines, children = snapshot(f)
            assert not children and lines[M1][2] == 1 and lines[M2][2] == 2 + i
            wait(lambda: names(f).get(2, previous[2]) != previous[2])
            current = discovery(f)
            assert current[1] == initial[1]
            assert f.get(M2, MODEM, "AccessTechnologies") == LTE
            refused(f, FDO + "UnknownObject", previous[2], VC, "GetCalls")
            assert changes(f) == [("ModemRemoved", previous[2]), ("ModemAdded", current[2])]
            rows.append(int(lines[M2][2]))
        card(root, status="CARD_NOT_PRESENT", event=3)
        assert set(snapshot(f)[0]) == {M2}
        if not rapid:
            wait(lambda: names(f) == {2: current[2]})
        card(root, status="PUK_REQUIRED", event=4)
        assert set(snapshot(f)[0]) == {M2}
        assert f.get(M1, MODEM, "UnlockRequired") == 4
        if not rapid:
            wait(lambda: 1 in names(f))
            locked = names(f)[1]
            assert properties(f, locked, "SimManager")["PinRequired"] == "puk"
            assert OF + "." + VC not in properties(f, locked, "Modem")["Interfaces"]
        card(root, event=5)
        # A bracketing read can observe withdrawal independently. Always
        # compare against the live authority, never a guessed path suffix.
        generation = int(snapshot(f)[0][M1][2])
        assert generation >= 4
        wait(lambda: names(f).get(1, "").endswith(f"_g{generation}"))
        final = discovery(f)
        assert final[1] != initial[1] and final[2] == current[2]
        refused(f, FDO + "UnknownObject", initial[1], VC, "GetCalls")
        if not rapid:
            refused(f, FDO + "UnknownObject", locked, "SimManager", "GetProperties")
        transitions = changes(f)
        assert transitions[0] == ("ModemRemoved", initial[1])
        assert transitions[-1] == ("ModemAdded", final[1])
        assert not any(row[1] == current[2] for row in transitions)
        peer.quiet()
        assert not peer.log and not peer.markers()
        return dict(rapid=rapid, profile=profile, secondary=rows, primary=generation,
                    primary_events=len(transitions), tx=0)


def radio_matrix(options):
    results = []
    with pair(options) as (f, peer, root):
        radios = discovery(f)
        take(f)

        def check(name, first, second, *, roaming=True):
            def current():
                data = report(f, radios)
                if [x["bits"] for x in data] != [first, second]:
                    return False
                return data[1]["technology"] == ("gsm" if second == 8 else "lte") and (
                    data[1]["status"] == ("roaming" if roaming else "registered"))
            wait(current)
            data = report(f, radios)
            assert [x["bits"] for x in data] == [first, second]
            assert [x["registration"] for x in data] == [1, 5 if roaming else 1]
            assert [x["status"] for x in data] == ["registered", "roaming" if roaming else "registered"]
            assert [x["technology"] for x in data] == ["lte", "gsm" if second == 8 else "lte"]
            # oFono 2.19 network-api has no 5g string. LTE remains the NSA
            # anchor and only MM AccessTechnologies carries its NR flag.
            assert all(x["capabilities"] == (["lte"] if x["bits"] & LTE or x["current"] & 8 else None)
                       for x in data), data
            assert [x["signal"] for x in data] == [(70, True), (0, False)]
            assert [x["strength"] for x in data] == [70, None]
            assert radios == names(f)
            if name in ("sim2-nr", "both-nr", "sim2-gsm", "sim2-home", "node-replaced"):
                views = upstream(f, options.scripts, "list-modems", radios)
                for slot, path in radios.items():
                    lines = views[path]
                    row = data[slot-1]
                    assert f"Name = A22x SIM {slot}" in lines
                    assert f"Status = {row['status']}" in lines
                    assert [line for line in lines if line.startswith("Technology = ")] == [
                        f"Technology = {row['technology']}"]
            results.append([name, first, second])

        check("both-lte", LTE, LTE)
        indication(root, 1)
        check("sim2-nr", LTE, LTE | NR)
        state(root, scg=1)
        check("both-nr", LTE | NR, LTE | NR)
        indication(root, 1, mismatch=True)
        check("wrong-channel", LTE | NR, LTE)
        indication(root, 1)
        check("channel-restored", LTE | NR, LTE | NR)
        indication(root, 1, stale=True)
        check("stale", LTE | NR, LTE)
        indication(root, 1)
        check("fresh", LTE | NR, LTE | NR)
        indication(root, 0)
        check("sim1-nr", LTE | NR, LTE)
        secondary(root, event=13, act=2)
        indication(root, 1)
        check("sim2-gsm", LTE | NR, 8)
        secondary(root, event=15, cs=2, ps=2)
        indication(root, 1)
        check("sim2-home", LTE | NR, LTE | NR, roaming=False)
        secondary(root, event=17)
        check("old-indication", LTE | NR, LTE)
        indication(root, 1)
        check("sim2-roaming", LTE | NR, LTE | NR)
        indication(root, 1, replace=True)
        check("node-replaced", LTE | NR, LTE)
        assert not changes(f)
        state(root)
        check("both-lte-again", LTE, LTE)
        peer.quiet()
        assert not peer.markers() and not peer.log
    with pair(options, nr=False) as (f, peer, root):
        radios = discovery(f)
        indication(root, 1)
        state(root, scg=1)
        check("node-created-late", LTE | NR, LTE)
        peer.quiet()
        assert not peer.markers() and not peer.log
    return results


def transport_tone(peer, slot, generation, key):
    """Tone packets do not have a pending call marker or a remote ack."""
    for kind, body in ((1, key), (2, 0)):
        raw, sender = peer.sock.recvfrom(1025)
        assert sender == peer.target and len(raw) == 37
        magic, code, lane, part, total, gen, tag, _ = struct.unpack_from("<8sBBBBQQI", raw)
        assert (magic, code, lane, part, total, gen) == (b"A22TX001", 8, slot, 0, 0, generation)
        assert tag not in [row[-1] for row in peer.log]
        assert raw[32:] == bytes([2, 8, 3, kind, body])
        peer.log.append((code, lane, 0, tag))


def roster(number, direction, phase, label=b""):
    return bytes([0, 0, number, direction, phase, 0, len(label), 0]) + label


def observe_call_pair(f, modem, active, target):
    """Check observable types and clients, independently of GetSnapshot."""
    listed = f.get(modem, VOICE, "Calls")
    assert listed.signature == "o" and sorted(listed) == sorted((active, target))
    listing = f.cli("-m", modem, "--voice-list-calls")
    assert all(listing.count(path) == 1 for path in (active, target))
    assert f.get(modem, VOICE, "A22xCallManagement")
    for path, state, direction, label in ((active, 4, 2, "active"), (target, 6, 1, "waiting")):
        fields = [f.get(path, CALL, field) for field in ("State", "Direction", "StateReason")]
        assert all(isinstance(value, dbus.Int32) for value in fields)
        assert fields[:2] == [state, direction]
        assert not f.get(path, CALL, "A22xCanHold")
        record = f.cli("-o", path, "--output-keyvalue")
        values = {k.strip(): v.strip() for line in record.splitlines()
                  for k, sep, v in (line.partition(":"),) if sep}
        assert values["call.properties.state"] == label, tuple(values)
    pump()
    added = [(p, sig, args[0]) for p, iface, member, sig, args in f.signals
             if iface == VOICE and member == "CallAdded"]
    assert added == [(modem, "o", active), (modem, "o", target)], added
    transitions = [(p, sig, args[0], args[1]) for p, iface, member, sig, args in f.signals
                   if iface == CALL and member == "StateChanged"]
    assert all(sig == "iiu" and p in (active, target) for p, sig, _, _ in transitions)
    assert (active, "iiu", 1, 4) in transitions, transitions


def interrupted_voice(f, peer, root, slot, radios, request, origin, waiting, mode):
    """Withdraw a SIM before its receipt, or let a command expire without one."""
    modem = MODEMS[slot]
    other = 3 - slot
    radio = radios[slot]
    outcome = mode.removeprefix("release-")
    started = time.monotonic()
    if outcome == "swap":
        if slot == 2:
            secondary(root, epoch=8, boundary=21)
        else:
            card(root, event=9)
        lines, children = snapshot(f)
        assert not children and lines[modem][2] == 2
        request.end(ERR + "NotAvailable")
        wait(lambda: names(f).get(slot, radio) != radio)
        current = names(f)
        assert current[other] == radios[other] and current[slot].endswith("_g2")
        refused(f, FDO + "UnknownObject", radio, VC, "GetCalls")
        for path in (origin, waiting):
            refused(f, FDO + "UnknownObject", path, "VoiceCall", "GetProperties")
        reply = "NotAvailable"
    else:
        if outcome == "silent":
            # WAIT=2s at the owner is shorter than the MM transaction's 3s.
            # No local reply is distinct from an explicit MM Core.Timeout.
            request.end(ERR + "Failed")
            assert time.monotonic() - started > 1.5
            reply = "Failed"
        else:
            assert outcome == "unconfirmed"
            peer.ack()
            request.end()
            reply = "accepted"
        children = snapshot(f)[1]
        assert len(children) == 2 and all(row == (slot, 1, True) for row in children.values())
        time.sleep(max(0, 3.25 - (time.monotonic() - started)))
        current = names(f)
        assert current == radios
    peer.ack()  # The same late receipt, never a repeated action.
    # Bounded read-only inventory queries are distinct from opcode 9.
    reads = 0
    while select.select([peer.sock], [], [], .08)[0]:
        assert outcome != "swap" and reads < 2, (slot, mode, reads)
        assert not peer.read(7, slot)
        reads += 1
    peer.quiet(.15)
    assert len(peer.markers()) == 2
    assert not f.mm(MODEMS[other], VOICE, "ListCalls")
    assert not f.of(current[other], VC, "GetCalls")
    if outcome == "swap":
        assert not f.mm(modem, VOICE, "ListCalls")
        assert not f.of(current[slot], VC, "GetCalls")
    else:
        states = {path: data["State"] for path, data in f.of(radio, VC, "GetCalls")}
        assert states == {origin: "active", waiting: "waiting"}
    codes = [1, 8, 8, 8, 8, 7, 9] + [7] * reads
    assert [(op, lane) for op, lane, _, _ in peer.log] == [(op, slot) for op in codes]
    return dict(slot=slot, mode=mode, reply=reply, tx=codes, markers=2,
                generation=int(snapshot(f)[0][modem][2]), late_receipt=True, inventory=reads)


def voice(options, slot, mode):
    """Use only the public oFono API for mutations. Inspect both views."""
    legacy = mode == "legacy"
    release = mode.startswith("release")
    outcome = mode.removeprefix("release-")
    action = "ReleaseAndAnswer" if release else "HoldAndAnswer"
    other_slot = 3 - slot
    modem, other_modem = MODEMS[slot], MODEMS[other_slot]
    with pair(options, profile=not legacy) as (f, peer, root):
        radios = discovery(f)
        generation = 1
        if mode == "fresh":
            assert slot == 2
            old = radios.copy()
            secondary(root, epoch=8, boundary=21)
            assert snapshot(f)[0][M2][2] == 2
            wait(lambda: names(f).get(2, old[2]) != old[2])
            radios = discovery(f)
            assert old[1] == radios[1]
            refused(f, FDO + "UnknownObject", old[2], VC, "GetCalls")
            generation = 2
        radio, other = radios[slot], radios[other_slot]

        def send(method, signature="", *args):
            return Deferred(f, radio, OF + "." + VC, method, signature, *args, name=OF)

        def calls():
            return {str(path): str(data["State"]) for path, data in f.of(radio, VC, "GetCalls")}

        def ownership(*paths, pending):
            children = snapshot(f)[1]
            assert all(children[path] == (slot, generation, pending) for path in paths)
            assert not f.mm(other_modem, VOICE, "ListCalls")
            assert not f.of(other, VC, "GetCalls")

        number = f"0000000{slot}"
        if options.has_ussd and not legacy:
            refused(f, ERR + "InvalidFormat", radio, VC, "SendTones", "s", "Q")
            refused(f, ERR + "NotAvailable", radio, VC, "SendTones", "s", "1")
            refused(f, ERR + "NotAvailable", radio, VC, action)
        take(f)
        dial = send("Dial", "ss", number, "default")
        assert peer.read(1, slot, generation=generation) == number.encode()
        dial.waiting()
        peer.ack()
        wait(lambda: pump() or dial.rows)
        assert len(dial.rows) == 1 and isinstance(dial.rows[0], tuple)
        origin, = dial.rows[0]
        assert origin.startswith(radio + "/voicecall") and calls() == {origin: "dialing"}
        active, = f.mm(modem, VOICE, "ListCalls")
        assert f.get(active, CALL, "State") == 1 and f.get(active, CALL, "Direction") == 2
        ownership(active, pending=True)
        refused(f, ERR + "InProgress", other, VC, "Dial", "ss", number, "default")
        peer.event(2, 0x0206, b"\x01" + roster(1, 1, 1), seq=1, tag=0)
        wait(lambda: calls() == {origin: "active"})
        assert f.get(active, CALL, "State") == 4
        ownership(active, pending=False)
        initial_markers = peer.markers()
        assert len(initial_markers) == 1
        if legacy:
            for method, signature, args in (("SendTones", "s", ("1",)),
                                             ("HoldAndAnswer", "", ()), ("ReleaseAndAnswer", "", ())):
                refused(f, ERR + "NotImplemented", radio, VC, method, signature, *args)
            peer.quiet()
            peer.event(3, 0x0205, b"\x00\x00\x01\x04", seq=2, tag=0)
            wait(lambda: not calls() and not peer.markers())
            assert [row[0] for row in peer.log] == [1]
            return dict(slot=slot, mode=mode, generation=generation, tx=[1])

        # An action issued on the other line must never select this call.
        refused(f, ERR + "NotAvailable", other, VC, "SendTones", "s", "1")
        refused(f, ERR + "InvalidFormat", radio, VC, "SendTones", "s", "w")
        peer.quiet()
        # Reuse the reference's case-conversion probe on a single active call.
        sequence = "1a" if options.has_ussd and mode == "hold" else "b*"
        tones = send("SendTones", "s", sequence)
        for key in sequence.upper().encode("ascii"):
            transport_tone(peer, slot, generation, key)
        tones.end()
        # Reading the datagram alone does not serialize the sender's local
        # cleanup. The MM reply must leave exactly the original call marker.
        ownership(active, pending=False)
        assert peer.markers() == initial_markers, len(peer.markers())
        peer.event(3, 0x0202, seq=2, tag=0)
        assert peer.read(7, slot, generation=generation) == b""
        incoming = b"00000009"
        table = roster(1, 1, 1) + roster(2, 0, 6, incoming)
        peer.event(2, 0x0206, b"\x02" + table, seq=3, tag=0)
        wait(lambda: sorted(calls().values()) == ["active", "waiting"])
        waiting, = [path for path in calls() if path != origin]
        assert waiting.startswith(radio + "/voicecall")
        target, = [p for p in f.mm(modem, VOICE, "ListCalls") if p != active]
        assert f.get(target, CALL, "State") == 6 and f.get(target, CALL, "Direction") == 1
        ownership(active, target, pending=False)
        if options.mm6 and mode in ("hold", "release"):
            observe_call_pair(f, modem, active, target)
        views = upstream(f, options.scripts, "list-calls", radios)
        assert not views[other] and f"[ {origin} ]" in views[radio] and f"[ {waiting} ]" in views[radio]
        assert sorted(line for line in views[radio] if line.startswith("State = ")) == [
            "State = active", "State = waiting"]
        refused(f, ERR + "NotAvailable", other, VC, action)
        refused(f, ERR + "NotAvailable", radio, VC, "SendTones", "s", "1")
        peer.quiet()
        request = send(action)
        assert peer.read(9, slot, generation=generation) == bytes([2 if release else 4, 255]) + bytes(83)
        # The owner synchronously awaits Invoke. Inspect MM directly here.
        # A second synchronous request to the owner would block our own ack.
        children = snapshot(f)[1]
        assert all(children[path] == (slot, generation, True) for path in (active, target))
        request.waiting()
        if outcome in ("silent", "swap", "unconfirmed"):
            return interrupted_voice(f, peer, root, slot, radios, request, origin, waiting, mode)
        if outcome == "unknown":
            peer.ack(3)
            request.end(ERR + "Timedout")
            peer.ack()
            refused(f, ERR + "NotImplemented", radio, VC, action)
            assert len(peer.markers()) == 2
        elif outcome == "reject":
            peer.ack(2)
            request.end(ERR + "Failed")
            assert peer.read(7, slot, generation=generation) == b""
            assert len(peer.markers()) == 1
        else:
            peer.ack()
            request.end()
            assert calls() == {origin: "active", waiting: "waiting"}
            refused(f, ERR + "InProgress", radio, VC, action)
            surviving = roster(2, 0, 1, incoming)
            table = b"\x01" + surviving if release else b"\x02" + roster(1, 1, 2) + surviving
            peer.event(2, 0x0206, table, seq=4, tag=0)
            expected = {waiting: "active"}
            if not release:
                expected[origin] = "held"
            wait(lambda: calls() == expected)
            assert f.get(target, CALL, "State") == 4
            assert f.get(active, CALL, "State") == (7 if release else 5)
            ownership(active, target, pending=False)
            if options.mm6 and mode in ("hold", "release"):
                pump()
                transitions = [(p, sig, args[0], args[1]) for p, iface, member, sig, args in f.signals
                               if iface == CALL and member == "StateChanged"]
                assert transitions.count((active, "iiu", 4, 7 if release else 5)) == 1, transitions
                assert transitions.count((target, "iiu", 6, 4)) == 1, transitions
            peer.event(3, 0x0205, b"\x00\x00\x02\x04", seq=5, tag=0)
            wait(lambda: f.get(target, CALL, "State") == 7)
            if not release:
                assert peer.read(7, slot, generation=generation) == b""
                peer.event(3, 0x0205, b"\x00\x00\x01\x04", seq=6, tag=0)
            wait(lambda: not calls() and not peer.markers())
            for path in (origin, waiting):
                refused(f, FDO + "UnknownObject", path, "VoiceCall", "GetProperties")
        peer.quiet()
        events = [(str(path), member) for path, iface, member, _, _ in take(f)
                  if iface == OF + "." + VC and member in ("CallAdded", "CallRemoved")]
        assert events.count((radio, "CallAdded")) == 2 and all(path == radio for path, _ in events)
        if outcome not in ("unknown", "reject"):
            assert events.count((radio, "CallRemoved")) == 2
        codes = [row[0] for row in peer.log]
        reread = outcome == "reject" or (not release and outcome != "unknown")
        assert codes == [1, 8, 8, 8, 8, 7, 9] + ([7] if reread else [])
        result = dict(slot=slot, mode=mode, generation=generation, tx=codes, call_events=len(events))
        if options.has_ussd:
            result.update(idle="NotAvailable", invalid="InvalidFormat", active="ok", operation=action,
                          reply={"unknown": "Timedout", "reject": "Failed"}.get(outcome, "ok"))
        return result


def sim_refusals(options, *, python=False):
    """No card control capability exists. Empty sentinels must not reach IO."""
    rows = []
    with pair(options, python=python) as (f, peer, _):
        radios = names(f) if python else discovery(f)
        assert set(radios) == {1, 2}
        initial = snapshot(f)
        for slot, path in radios.items():
            for method, kind, signature in (
                    ("EnterPin", "pin", "ss"), ("ResetPin", "puk", "sss"),
                    ("ChangePin", "pin", "sss"), ("LockPin", "pin", "ss"),
                    ("UnlockPin", "pin", "ss")):
                refused(f, ERR + "NotImplemented", path, "SimManager", method, signature,
                        kind, *([""] * (len(signature) - 1)))
                rows.append([int(slot), method, "NotImplemented"])
        assert snapshot(f) == initial and names(f) == radios
        peer.quiet()
        assert not peer.log and not peer.markers()
    return sorted(rows)


def dialogue(options, slot, mode):
    """All requests originate on org.ofono. No direct MM mutations."""
    other = 3 - slot
    modem, opposite = MODEMS[slot], MODEMS[other]
    with pair(options, profile=mode != "legacy") as (f, peer, root):
        radios = discovery(f)
        radio = radios[slot]
        states, requests, replies = [], [], []

        def observe(expected):
            label = {1: "idle", 2: "active", 3: "user-response"}[expected]
            wait(lambda: f.get(modem, USSD, "State") == expected)
            wait(lambda: properties(f, radio, SUP)["State"] == label)
            assert f.get(opposite, USSD, "State") == 1
            assert properties(f, radios[other], SUP)["State"] == "idle"
            lines, _ = snapshot(f)
            assert bool(lines[modem][3] & 8) == (expected != 1)
            assert not lines[opposite][3] & 8
            states.append(label)

        def request(method, value=None):
            args = ("s", value) if value is not None else ()
            msg = Deferred(f, radio, OF + "." + SUP, method, *args, name=OF)
            data = peer.read(6, slot)
            assert len(data) == 185 and data[0] == {"Initiate": 1, "Respond": 2, "Cancel": 3}[method]
            if method == "Cancel":
                assert data[1:] == bytes(184)
            else:
                assert data[1] == 15 and 0 < data[2] <= 160 and not any(data[3+data[2]:])
            requests.append(method)
            msg.waiting()
            return msg

        def finish(msg, want=()):
            msg.end(want)
            replies.append(want.removeprefix(ERR) if isinstance(want, str) else "ok")

        observe(1)
        first = request("Initiate", "*123#")
        first_tag = peer.tag
        # The network reply and mismatched receipts cannot authorize this request.
        peer.ussd()
        peer.event(1, gen=99)
        peer.event(1, slot=other)
        peer.event(1, tag=first_tag + 1)
        peer.quiet()
        assert f.get(modem, USSD, "State") == 1 and not snapshot(f)[0][modem][3] & 8
        first.waiting()
        peer.ack()
        observe(2)
        assert len(peer.markers()) == 1
        refused(f, ERR + "NotActive", radios[other], SUP, "Cancel")
        refused(f, ERR + "NotActive", radios[other], SUP, "Respond", "s", "1")
        refused(f, ERR + "InProgress", radios[other], SUP, "Initiate", "s", "*123#")
        first.waiting()

        pending = first
        if mode in ("normal", "legacy", "cancel-response"):
            peer.ussd(True)
            finish(first, ("USSD", "Menu"))
            observe(3)
            assert f.get(modem, USSD, "NetworkRequest") == "Menu"
            pending = request("Respond", "1")
            peer.ack()
            observe(2)
            pending.waiting()
            assert len(peer.markers()) == 1
        if mode in ("normal", "legacy"):
            peer.ussd(False)
            finish(pending, ("Done",))
            observe(1)
        else:
            cancel = request("Cancel")
            # Cancel is synchronous inside the owner. During the MM round
            # trip only inspect MM, with no second call to the blocked owner.
            peer.event(1, tag=first_tag)
            peer.event(1, slot=other)
            peer.event(1, gen=99)
            peer.quiet()
            pending.waiting()
            cancel.waiting()
            assert snapshot(f)[0][modem][3] & 8 and len(peer.markers()) == 2
            if mode in ("cancel", "cancel-response"):
                peer.ack()
                finish(cancel)
                finish(pending, ERR + "Terminated")
                observe(1)
            elif mode == "reject":
                peer.ack(2)
                finish(cancel, ERR + "Failed")
                pending.waiting()
                observe(2)
                marker, = peer.markers()
                assert marker.name == f"pending.{first_tag:016x}"
                peer.ack()
                peer.ussd(False)
                finish(pending, ("USSD", "Done"))
                observe(1)
            elif mode == "unknown":
                peer.ack(3)
                finish(cancel, ERR + "Failed")
                finish(pending, ERR + "Failed")
            else:
                assert mode == "swap"
                if slot == 1:
                    card(root, event=9)
                else:
                    secondary(root, epoch=8, boundary=21)
                peer.ack()
                finish(cancel, ERR + "NotAvailable")
                finish(pending, ERR + "Terminated")
                lines, _ = snapshot(f)
                generation = int(lines[modem][2])
                assert generation > 1 and lines[opposite][2] == 1
                wait(lambda: names(f).get(slot, "").endswith(f"_g{generation}"))
                assert names(f)[other] == radios[other]
                refused(f, FDO + "UnknownObject", radio, SUP, "GetProperties")
            if mode in ("unknown", "swap"):
                # Late data cannot release an unresolved reservation, start
                # another dialogue or move the earlier reply to a new card.
                peer.ack()
                peer.ussd(False)
                peer.quiet()
                assert len(peer.markers()) == 2
                assert not any(line[3] & 8 for line in snapshot(f)[0].values())
            pump()
            assert len(cancel.rows) == 1
        peer.quiet()
        pump()
        assert len(first.rows) == len(pending.rows) == 1
        assert [(op, lane) for op, lane, _, _ in peer.log] == [(6, slot)] * len(requests)
        assert len(peer.markers()) == (2 if mode in ("unknown", "swap") else 0)
        return dict(slot=slot, mode=mode, states=states, tx=requests, replies=replies,
                    retained=len(peer.markers()))


def direct_voice(f, peer, slot, modem, radio, active, mode, calls):
    """Python reaches public MM methods. They require state evidence beyond an ACK."""
    release = mode.startswith("release")
    outcome = mode.removeprefix("release-")
    method = "ReleaseAndAnswer" if release else "HoldAndAnswer"
    waiting, = [p for p in f.mm(modem, VOICE, "ListCalls") if p != active]
    request = Deferred(f, radio, OF + "." + VC, method, name=OF)
    assert peer.read(9, slot) == bytes([2 if release else 4, 255]) + bytes(83)
    for path in (active, waiting):
        assert snapshot(f)[1][path] == (slot, 1, True)
    request.waiting()
    if outcome == "unknown":
        peer.ack(3)
        request.end(ERR + "Failed")
        peer.ack()  # A late receipt must not publish the requested states.
        assert len(peer.markers()) == 2
    elif outcome == "reject":
        peer.ack(2)
        request.end(ERR + "Failed")
        assert peer.read(7, slot) == b""
        assert len(peer.markers()) == 1
    else:
        peer.ack()
        peer.quiet(.06)
        request.waiting()
        assert calls() == ["active", "waiting"]
        for path in (active, waiting):
            assert snapshot(f)[1][path] == (slot, 1, True)
        survivor = roster(2, 0, 1, b"00000009")
        table = b"\x01" + survivor if release else b"\x02" + roster(1, 1, 2) + survivor
        peer.event(2, 0x0206, table, seq=4, tag=0)
        request.end()
    failed = outcome in ("reject", "unknown")
    expected = ["active", "waiting"] if failed else (["active"] if release else ["active", "held"])
    wait(lambda: calls() == expected)
    assert f.get(active, CALL, "State") == (4 if failed else 7 if release else 5)
    assert f.get(waiting, CALL, "State") == (6 if failed else 4)
    assert not f.mm(MODEMS[3 - slot], VOICE, "ListCalls")
    peer.quiet()
    codes = [1, 7, 9] + ([7] if outcome == "reject" else [])
    assert [(op, lane) for op, lane, _, _ in peer.log] == [(op, slot) for op in codes]
    return dict(slot=slot, idle="Failed", invalid="InvalidFormat", active="NotImplemented",
                mode=mode, operation=method, reply="Failed" if failed else "ok",
                states=expected, tx=codes)


def legacy_voice(options, slot, mode=None):
    """Same pinned MM, same public oFono inputs. Python uses direct MM methods."""
    with pair(options, python=True) as (f, peer, _):
        radio = names(f)[slot]
        modem = MODEMS[slot]

        def calls():
            return sorted(str(data["State"]) for _, data in f.of(radio, VC, "GetCalls"))

        refused(f, ERR + "InvalidFormat", radio, VC, "SendTones", "s", "Q")
        refused(f, ERR + "Failed", radio, VC, "SendTones", "s", "1")
        number = f"0000000{slot}"
        dial = Deferred(f, radio, OF + "." + VC, "Dial", "ss", number, "default", name=OF)
        assert peer.read(1, slot) == number.encode()
        peer.ack()
        wait(lambda: pump() or dial.rows)
        assert len(dial.rows) == 1 and isinstance(dial.rows[0], tuple)
        active, = f.mm(modem, VOICE, "ListCalls")
        peer.event(2, 0x0206, b"\x01" + roster(1, 1, 1), seq=1, tag=0)
        wait(lambda: calls() == ["active"])
        assert snapshot(f)[1][active] == (slot, 1, False)
        refused(f, ERR + "NotImplemented", radio, VC, "SendTones", "s", "1a")
        peer.event(3, 0x0202, seq=2, tag=0)
        assert peer.read(7, slot) == b""
        table = roster(1, 1, 1) + roster(2, 0, 6, b"00000009")
        peer.event(2, 0x0206, b"\x02" + table, seq=3, tag=0)
        wait(lambda: calls() == ["active", "waiting"])
        if mode is not None:
            return direct_voice(f, peer, slot, modem, radio, active, mode, calls)
        for method in ("HoldAndAnswer", "ReleaseAndAnswer"):
            refused(f, ERR + "NotImplemented", radio, VC, method)
        peer.quiet()
        assert calls() == ["active", "waiting"]
        assert [(op, lane) for op, lane, _, _ in peer.log] == [(1, slot), (7, slot)]
        return dict(slot=slot, idle="Failed", invalid="InvalidFormat", active="NotImplemented",
                    hold="NotImplemented", release="NotImplemented", tx=[1, 7])


def dialogue_deadlines(options):
    """MM's real 30 s network timeout and a missing Cancel receipt, both slots."""
    results = []
    with ExitStack() as stack:
        cases = []
        for slot in (1, 2):
            for cancel in (False, True):
                f, peer, _ = stack.enter_context(pair(options))
                path = discovery(f)[slot]
                modem = MODEMS[slot]
                started = time.monotonic()
                initial = []
                request = f.bus.call_async(
                    OF, path, OF + "." + SUP, "Initiate", "s", ("*123#",),
                    lambda *values, out=initial: out.append((time.monotonic(), values)),
                    lambda e, out=initial: out.append((time.monotonic(), e.get_dbus_name())), timeout=52)
                f.bus.flush()
                assert peer.read(6, slot)[0] == 1
                peer.ack()
                wait(lambda: properties(f, path, SUP)["State"] == "active")
                assert f.get(modem, USSD, "State") == 2
                stop = None
                if cancel:
                    stop = Deferred(f, path, OF + "." + SUP, "Cancel", name=OF)
                    assert peer.read(6, slot) == bytes([3]) + bytes(184)
                    stop.waiting()
                cases.append((f, peer, slot, path, started, initial, request, stop))
        wait(lambda: pump() or all(row[5] and (not row[7] or row[7].rows) for row in cases), timeout=46)
        for f, peer, slot, path, started, initial, request, stop in cases:
            assert request.get_completed() and len(initial) == 1
            received, result = initial[0]
            assert result == ERR + "Failed", result
            # The core rounds the network deadline to a millisecond.
            assert 29.999 <= received - started < 46, received - started
            if stop is not None:
                stop.end(ERR + "Failed")
                peer.ack()  # deliberately late
            wait(lambda: properties(f, path, SUP)["State"] == "idle")
            assert f.get(MODEMS[slot], USSD, "State") == 1
            assert not any(line[3] & 8 for line in snapshot(f)[0].values())
            peer.quiet()
            pump()
            assert len(initial) == 1
            assert len(peer.markers()) == (2 if stop else 0)
            assert [(op, lane) for op, lane, _, _ in peer.log] == [(6, slot)] * (2 if stop else 1)
            results.append(dict(slot=slot, missing="cancel" if stop else "network",
                                replies=["Failed"] * len(peer.log), tx=len(peer.log),
                                retained=len(peer.markers()), elapsed_ms=int((received - started) * 1000)))
    return results


def reference_trace(groups, mm6):
    """Count only the nine OfModem methods in the previous source-map gap."""
    expected = {677: 10, 686: 2, 692: 2, 698: 2, 704: 2, 710: 2, 770: 2, 773: 2, 776: 6}
    if mm6:
        expected.update({770: 6, 773: 6, 776: 36})
    assert len(groups) == (13 if mm6 else 3)  # one SIM probe and a fresh bus per voice case
    calls = Counter()
    visited = set()
    for group in groups:
        calls.update({int(k): n for k, n in group["calls"].items() if int(k) in expected})
        visited.update(group["lines"])
    assert calls == expected, calls
    focus = set(range(770, 772)) | set(range(773, 775)) | set(range(776, 785))
    for start in (677, 686, 692, 698, 704, 710):
        focus.update(range(start, start + 5))
    assert len(focus) == 43
    return dict(calls=expected, observed=sorted(visited & focus), unvisited=sorted(focus - visited))


def run(options):
    additions = {}
    if options.mm6:
        additions["mm_client"] = dict(slots=2, pairs=4, mmcli_reads=12, calls="ao",
                                      call_property_types="iii", state_changed="iiu", call_added="o")
        additions["voice_extra"] = [voice(options, slot, mode) for slot in (1, 2)
                                    for mode in ("swap", "release-swap", "silent", "release-silent",
                                                 "unconfirmed", "release-unconfirmed")]
    if options.has_ussd:
        additions["empty_slots"] = unbound(options.owner)
        additions["empty_probe"] = sha(Path(__file__).with_name("owner_mm_unbound.py"))
        options.traces = []
        additions["sim_refusals"] = sim_refusals(options)
        additions["python_sim_refusals"] = sim_refusals(options, python=True)
        assert additions["python_sim_refusals"] == additions["sim_refusals"]
        additions["probe"] = sha(Path(__file__))
        additions["python"] = OFONO_VOICE_ACK_SHA
        modes = (("hold", "release", "reject", "release-reject", "unknown", "release-unknown")
                 if options.mm6 else (None,))
        additions["python_voice"] = [legacy_voice(options, slot, mode)
                                     for slot in (1, 2) for mode in modes]
        additions["reference_trace"] = reference_trace(options.traces, options.mm6)
        additions["ussd_deadlines"] = dialogue_deadlines(options)
        additions["ussd"] = [dialogue(options, slot, mode) for slot in (1, 2)
                             for mode in ("normal", "legacy", "cancel", "cancel-response",
                                          "reject", "unknown", "swap")]
    sessions = [voice(options, slot, mode) for slot in (1, 2)
                for mode in ("hold", "release", "unknown", "reject", "legacy")]
    sessions.append(voice(options, 2, "fresh"))
    if options.has_ussd:
        sessions.extend(voice(options, slot, mode) for slot in (1, 2)
                        for mode in ("release-unknown", "release-reject"))
    radio = radio_matrix(options)
    lifecycle = [turnover(options, rapid, profile)
                 for rapid in (False, True) for profile in (False, True)]
    assert sha(options.mm) == options.mm_sha256 and sha(options.owner) == options.owner_sha256
    summary = dict(result="OFFLINE_PASS", bus="private dbus-daemon", qemu=bool(SYSROOT),
                   mm=options.mm_sha256, owner=options.owner_sha256, upstream=ARCHIVE_SHA256,
                   profile="private voice-fixture v1", physical="NOT_RUN", service="NOT_RUN",
                   audio="NOT_RUN", voice=sessions, access=radio, generation=lifecycle,
                   clients=["list-modems", "list-calls"], retries=0, wrong_slot_frames=0, **additions)
    print(json.dumps(summary, sort_keys=True))


def arguments():
    if not __debug__ or os.getuid() == 0:
        raise SystemExit(2)
    parser = argparse.ArgumentParser()
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--mm", type=Path, required=True)
    parser.add_argument("--mm-sha256", required=True)
    parser.add_argument("--owner", type=Path, default=PROGRAM)
    parser.add_argument("--owner-sha256", required=True)
    options = parser.parse_args()
    for binary, expected in ((options.mm, options.mm_sha256), (options.owner, options.owner_sha256)):
        path = binary.resolve(strict=True)
        assert any(path.is_relative_to(base) for base in (HERE / "target", HERE / "mm-daemon/target"))
        assert sha(binary) == expected
    options.scripts = clients(options.archive)
    for binary, expected in ((options.mm, (b"a22x-modemd 0.1.4", b"a22x-modemd 0.1.5",
                                      b"a22x-modemd 0.1.6", b"a22x-modemd 0.1.7")),
                             (options.owner, (b"a22x-ofono-owner 0.1.5", b"a22x-ofono-owner 0.1.6"))):
        result = subprocess.run(command(binary) + ["--version"], capture_output=True, timeout=5, check=True)
        assert result.stdout.strip() in expected and not result.stderr
        if binary == options.mm:
            options.mm6 = result.stdout.strip() in (b"a22x-modemd 0.1.6", b"a22x-modemd 0.1.7")
            options.has_ussd = options.mm6 or result.stdout.strip() == b"a22x-modemd 0.1.5"
        else:
            options.previous = result.stdout.strip() == b"a22x-ofono-owner 0.1.5"
    return options


if __name__ == "__main__":
    run(arguments())
