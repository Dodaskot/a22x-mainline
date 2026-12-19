"""CS USSD with the D18 provider, private datagrams, n084 FIFOs and real oFono owner."""
import argparse
from collections import Counter
import json
from pathlib import Path

import dbus

from staged import (EXT, M1, M2, MM, MROOT, OF, PROGRAM, SYSROOT, card, fixture, secondary,
                    sha, snapshot, wait)
from io_fixture import Deferred, USSD, pair, pump
from authority_provider import arguments, reference
from ofono_owner import bridge, names, owner_args, properties, provider
from ofono_bridge import stats, ERR
from bridge_ussd import event
from voice_owner import PIN
from refusals import closed, own
from n084 import pair as wire_pair

CORE = MM + ".Error.Core."
SLOTS = [(1, M1, M2), (2, M2, M1)]
FRAME = {"Initiate": 1, "Respond": 2, "Cancel": 3}


class Invocation:
    """Capture the exact error name and sanitized cause on terminal failures."""

    def __init__(self, f, modem, wrapped, method, value=None, generation=None, *, timeout=6):
        self.rows = []
        self.reason = None

        def failed(error):
            self.reason = error.get_dbus_message()
            self.rows.append(error.get_dbus_name())

        def done(*args):
            if wrapped:
                result, = args
                assert isinstance(result, dbus.Array) and str(result.signature) == "v"
                args = tuple(result)
            assert all(isinstance(s, dbus.String) for s in args)
            self.rows.append(tuple(map(str, args)))

        if wrapped:
            current = snapshot(f)[0][modem][2] if generation is None else generation
            params = modem, current, modem, method, ([] if value is None else [value])
            route = MROOT, EXT, "Invoke", "otosav", params
        else:
            route = modem, USSD, method, ("" if value is None else "s"), (() if value is None else (value,))
        self.pending = f.bus.call_async(MM, *route, done, failed, timeout=timeout)
        f.bus.flush()

    def waiting(self):
        pump()
        assert not self.pending.get_completed() and not self.rows, self.rows

    def end(self, expected, reason=None):
        wait(lambda: pump() or self.rows)
        assert self.pending.get_completed() and self.rows == [expected], (expected, self.rows)
        if reason is not None:
            assert self.reason == reason, self.reason
        return self.rows[0]


def check_frame(data, method):
    assert len(data) == 185 and data[0] == FRAME[method]
    if method == "Cancel":
        assert data == b"\x03" + bytes(184)
    else:
        assert data[1] == 15 and 0 < data[2] <= 160 and not any(data[3+data[2]:])


def differential(f, slot, modem, peer, wrapped, channel=None):
    assert f.bus.request_name(OF, dbus.bus.NAME_FLAG_DO_NOT_QUEUE) == 1
    results = []
    writes = Counter()

    def observe(state, menu=None):
        wait(lambda: f.get(modem, USSD, "State") == state)
        assert f.get(peer, USSD, "State") == 1
        if menu is not None:
            assert f.get(modem, USSD, "NetworkRequest") == menu
        lines = snapshot(f)[0]
        bit = bool(lines[modem][3] & 8)
        assert bit == (state != 1) and not lines[peer][3] & 8
        results.append(("state", state, bit, menu))

    def request(method, value=None, target=modem, generation=None):
        return Invocation(f, target, wrapped, method, value, generation)

    def complete(call, expected=(), reason=None):
        results.append((call.end(expected, reason), reason))

    def sent(method, value=None):
        call = request(method, value)
        key = method.lower() + str(slot)
        writes[key] += 1
        if channel is None:
            wait(lambda: stats(f).get(key, 0) == writes[key])
        else:
            check_frame(channel.read(6, slot), method)
            call.waiting()
            channel.ack()
        if method != "Cancel":
            observe(2)
            call.waiting()
        return call

    def network(menu):
        if channel is None:
            event(f, slot, "request" if menu else "end")
        else:
            text = b"synthetic-prompt" if menu else b"synthetic-end"
            channel.sec += 1
            channel.event(3, 0x0c08, bytes([2 if menu else 1, 0x44, len(text)]) + text,
                          channel.sec, tag=0)

    failed, wrong = CORE + "Failed", CORE + "WrongState"
    observe(1, "")
    complete(request("Cancel"), wrong if wrapped else ())
    complete(request("Respond", "1"), wrong if wrapped else failed)
    if wrapped:
        complete(request("Initiate", "*123#", generation=99), wrong)
    for invalid in ("", "a" * 183, "€" * 92, "🙂"):
        complete(request("Initiate", invalid), failed)
    first = sent("Initiate", "*123#")
    complete(request("Initiate", "*123#"), failed)
    complete(request("Respond", "1"), failed)
    complete(request("Initiate", "*123#", peer), wrong)
    complete(request("Respond", "1", peer), wrong)
    complete(request("Cancel", target=peer), wrong if wrapped else ())
    first.waiting()
    cancel = sent("Cancel")
    complete(first, failed, "USSD: cancelled")
    complete(cancel)
    observe(1, "")

    first = sent("Initiate", "*123#")
    network(True)
    complete(first, ("synthetic-prompt",))
    observe(3, "synthetic-prompt")
    complete(request("Initiate", "*123#"), failed)
    complete(sent("Cancel"))
    observe(1, "")

    first = sent("Initiate", "*123#")
    network(True)
    complete(first, ("synthetic-prompt",))
    answer = sent("Respond", "1")
    cancel = sent("Cancel")
    complete(answer, failed, "USSD: cancelled")
    complete(cancel)
    observe(1, "")

    first = sent("Initiate", "a" * 182)
    network(True)
    complete(first, ("synthetic-prompt",))
    answer = sent("Respond", "€" * 91)
    network(False)
    complete(answer, ("synthetic-end",))
    observe(1)
    assert f.get(modem, USSD, "NetworkNotification") == "synthetic-end"
    if channel is None:
        actual = {k: v for k, v in stats(f).items() if k.startswith(("initiate", "cancel", "respond"))}
        assert actual == writes and stats(f).get("disallowed", 0) == 0
    else:
        assert not channel.markers() and len(channel.log) == sum(writes.values())
        channel.quiet()
    return results, writes


def cancel_fault(slot, modem, peer, fault):
    with pair() as (f, channel, root):
        start = Invocation(f, modem, False, "Initiate", "*123#")
        check_frame(channel.read(6, slot), "Initiate")
        first_tag = channel.tag
        # A reply cannot stand in for admission or a matching receipt.
        channel.ussd()
        channel.event(1, gen=99)
        channel.event(1, slot=3-slot)
        channel.event(1, tag=first_tag+1)
        channel.quiet()
        assert f.get(modem, USSD, "State") == 1
        assert not snapshot(f)[0][modem][3] & 8
        start.waiting()
        channel.ack()
        wait(lambda: f.get(modem, USSD, "State") == 2)
        assert len(channel.markers()) == 1
        cancel = Invocation(f, modem, False, "Cancel")
        check_frame(channel.read(6, slot), "Cancel")
        channel.event(1, tag=first_tag)
        channel.event(1, gen=99)
        channel.event(1, slot=3-slot)
        own(f, modem, USSD, "Cancel", CORE+"InProgress")
        assert snapshot(f)[0][modem][3] & 8
        assert len(channel.markers()) == 2
        start.waiting()
        cancel.waiting()
        if fault == "rejected":
            channel.ack(2)
            cancel.end(CORE+"Failed")
            assert f.get(modem, USSD, "State") == 2
            assert snapshot(f)[0][modem][3] & 8
            marker, = channel.markers()
            assert marker.name == f"pending.{first_tag:016x}"
            # Even a late success for the rejected Cancel cannot withdraw
            # the earlier dialogue. Only its network result completes it.
            channel.ack()
            channel.ussd(False)
            start.end(("Done",))
            assert not channel.markers()
        else:
            if fault == "unknown":
                channel.ack(3)
                for call in (start, cancel):
                    call.end(CORE+"Failed")
                assert f.get(modem, USSD, "State") == 1
                assert not snapshot(f)[0][modem][3] & 8
            else:
                assert fault == "swap"
                if slot == 1:
                    card(root, event=9)
                else:
                    secondary(root, epoch=8, boundary=21)
                channel.ack()
                for call in (start, cancel):
                    call.end(CORE+"WrongState")
                lines = snapshot(f)[0]
                assert lines[modem][2] > 1 and lines[peer][2] == 1
            channel.ack()
            channel.ussd()
            for path in (modem, peer):
                own(f, path, USSD, "Initiate", CORE+"InProgress", "s", "*123#")
            own(f, modem, USSD, "Cancel", CORE+"InProgress")
            closed(f, channel, count=2)
        pump()
        assert len(start.rows) == len(cancel.rows) == 1
        assert len(channel.log) == 2
        channel.quiet()


def response_fault(slot, modem, fault):
    with pair() as (f, channel, _):
        first = Invocation(f, modem, False, "Initiate", "*123#")
        check_frame(channel.read(6, slot), "Initiate")
        channel.ack()
        wait(lambda: f.get(modem, USSD, "State") == 2)
        channel.ussd()
        first.end(("Menu",))
        answer = Invocation(f, modem, False, "Respond", "1")
        check_frame(channel.read(6, slot), "Respond")
        channel.ack(2 if fault == "rejected" else 3)
        answer.end(CORE+"Failed")
        if fault == "rejected":
            assert f.get(modem, USSD, "State") == 3 and snapshot(f)[0][modem][3] & 8
            assert len(channel.markers()) == 1
            cancel = Invocation(f, modem, False, "Cancel")
            check_frame(channel.read(6, slot), "Cancel")
            channel.ack()
            cancel.end(())
            assert len(channel.log) == 3 and not channel.markers()
        else:
            assert f.get(modem, USSD, "State") == 1 and not snapshot(f)[0][modem][3] & 8
            channel.ack()
            channel.ussd()
            own(f, modem, USSD, "Cancel", CORE+"InProgress")
            assert len(channel.log) == 2
            closed(f, channel, count=2)
        channel.quiet()


def via_owner(binary, slot, modem):
    with pair() as (f, channel, _), bridge(f, owner_args(f, binary)) as process:
        radio = names(f)[slot]
        interface = OF + ".SupplementaryServices"
        first = Deferred(f, radio, interface, "Initiate", "s", "*123#", name=OF)
        check_frame(channel.read(6, slot), "Initiate")
        channel.ack()
        wait(lambda: properties(f, radio, "SupplementaryServices")["State"] == "active")
        assert f.get(modem, USSD, "State") == 2
        cancel = Deferred(f, radio, interface, "Cancel", name=OF)
        check_frame(channel.read(6, slot), "Cancel")
        first.waiting()
        cancel.waiting()
        channel.ack()
        cancel.end()
        first.end(ERR+"Terminated")
        wait(lambda: properties(f, radio, "SupplementaryServices")["State"] == "idle")
        assert f.get(modem, USSD, "State") == 1 and not snapshot(f)[0][modem][3] & 8
        assert process.poll() is None and len(channel.log) == 2 and not channel.markers()
        channel.quiet()


def network_results(slot, modem):
    with wire_pair() as (f, nodes):
        assert not f.get(modem, USSD, "NetworkRequest")
        endings = [
            ("8001/2", "0c08032481", "refused by the modem (8124)"),
            ("0c08/3", "034400", "ended by the network"),
            ("0c08/3", "044400", "answered elsewhere"),
            ("0c08/3", "054400", "not supported"),
            ("0c08/3", "064400", "network timeout"),
            ("0c08/3", "074400", "status 7"),
        ]
        for kind, body, reason in endings:
            first = Invocation(f, modem, False, "Initiate", "*123#")
            check_frame(nodes.read(slot, "0c0801"), "Initiate")
            wait(lambda: f.get(modem, USSD, "State") == 2)
            nodes.sec(3-slot, "0c08/3", "0244044d656e75")
            nodes.sec(slot, "8001/2", "0c07032481")
            nodes.sec(slot, "8001/2", "0c08030080")
            nodes.quiet(.05)
            first.waiting()
            nodes.sec(slot, kind, body)
            first.end(CORE+"Failed", "USSD: "+reason)
            assert f.get(modem, USSD, "State") == 1 and not nodes.marker()
        assert nodes.count == len(endings)
        nodes.quiet()
        return len(endings)


def run(opts):
    opts.program = PROGRAM
    reference_source = reference(opts)
    total = 0
    writes = Counter()
    binary = opts.owner_dir / ("arm64" if SYSROOT else "") / "a22x-ofono-owner"
    assert sha(binary) == PIN[int(bool(SYSROOT))]
    network = 0
    for slot, modem, peer in SLOTS:
        for fault in ("rejected", "unknown", "swap"):
            cancel_fault(slot, modem, peer, fault)
        for fault in ("rejected", "unknown"):
            response_fault(slot, modem, fault)
        via_owner(binary, slot, modem)
        network += network_results(slot, modem)
        for wrapped in (False, True):
            with fixture(start=False) as f, provider(f, opts, legacy=not wrapped):
                expected = differential(f, slot, modem, peer, wrapped)
            with pair() as (f, channel, _):
                actual = differential(f, slot, modem, peer, wrapped, channel)
            assert actual == expected
            total += len(actual[0])
            writes.update(actual[1])
    print(json.dumps(dict(program=sha(PROGRAM), reference=reference_source.evidence()["daemon"],
                          qemu=bool(SYSROOT), slots=2, result="OFFLINE_PASS",
                          exact=total, sends=writes, physical="NOT_RUN", ofono=sha(binary),
                          cancelled_via_owner=2, network=network, unknown=4, rejected=4, swapped=2,
                          refused_restarts=6, retries=0), sort_keys=True))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--owner-dir", type=Path, required=True)
    run(parser.parse_args())
