"""Differential Authority1 client for disposable, independent local test buses."""
import argparse
from collections import Counter
import contextlib
import hashlib
import json
import os
from pathlib import Path
import sys
import xml.etree.ElementTree as ET

import dbus

HERE = Path(__file__).resolve().parent
DAEMON = Path("packaging/a22x/modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py")
ACTIONS = "org.a22x.ProviderFixture.Actions"
BASE = "3ab839e41b5e48821bbceb79a0ca005595fe5503"
FIX = "36898722d7742d4e90cddc0d25fcf69bb8ab1d86"
ORACLE = "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9"
ORIGINAL = "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"
RESULTS = []
TOTAL = Counter()
FRAMES = Counter()


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def fields(**props):
    return dbus.Dictionary(props, signature="sv")


def invoke(bus, modem, epoch, target, method, args=()):
    try:
        answer = bus.mm(MROOT, EXT, "Invoke", "otosav", modem, epoch, target, method, args)
    except dbus.DBusException as error:
        return error.get_dbus_name().removeprefix(MM + ".Error.Core.")
    assert str(answer.signature) == "v"
    if not answer:
        return "ok"
    assert len(answer) == 1 and answer[0].variant_level == 1
    assert isinstance(answer[0], dbus.ObjectPath)
    return str(answer[0])


def pending(bus, modem, target, method, args=()):
    return Deferred(bus, MROOT, EXT, "Invoke", "otosav", modem, 1, target, method, args)


def resolved(call):
    wait(lambda: pump() or call.rows)
    assert call.pending.get_completed() and len(call.rows) == 1
    reply, = call.rows
    if isinstance(reply, str):
        return reply.removeprefix(MM + ".Error.Core.")
    values, = reply
    assert str(values.signature) == "v"
    if not values:
        return "ok"
    assert len(values) == 1 and type(values[0]) is dbus.String and values[0].variant_level == 1
    return str(values[0])


def snap(bus):
    lines, children = snapshot(bus)
    for modem, (card_path, slot, epoch, flags) in lines.items():
        assert type(epoch) is dbus.UInt64 and type(slot) is dbus.UInt32 and type(flags) is dbus.UInt32
        assert slot in (1, 2) and modem == (M1, M2)[slot - 1] and card_path == (S1, S2)[slot - 1]
        assert epoch > 0
    for target, (slot, epoch, busy) in children.items():
        assert target.startswith((MROOT + "/SMS/", MROOT + "/Call/"))
        assert type(busy) is dbus.Boolean and lines[(M1, M2)[slot - 1]][2] == epoch
    return ({str(slot): [int(epoch), int(flags)] for _, slot, epoch, flags in lines.values()},
            {str(path): [int(slot), int(epoch), bool(busy)] for path, (slot, epoch, busy) in children.items()})


def signatures(bus):
    doc = ET.fromstring(bus.mm(MROOT, "org.freedesktop.DBus.Introspectable", "Introspect"))
    auth, = doc.findall("interface[@name='" + EXT + "']")
    assert [s.attrib["name"] for s in auth.findall("signal")] == ["Changed"]
    return {method.attrib["name"]: [[v.attrib["direction"], v.attrib["type"]]
                                     for v in method.findall("arg")] for method in auth.findall("method")}


def changes(bus):
    # A reply from the same owner is the barrier for its previous signals.
    snap(bus)
    pump()
    observed = [kind for path, iface, kind, sig, _ in bus.signals
                if path == MROOT and iface == EXT and kind == "Changed" and sig == ""]
    bus.signals.clear()
    return len(observed)


class Twins:
    def __init__(self, oracle, native, peer, root):
        self.py, self.rs, self.peer, self.root = oracle, native, peer, root
        self.both = (oracle, native)
        self.trace = Counter()

    def control(self, method, signature="", *args):
        return self.py.mm(MROOT, ACTIONS, method, signature, *args)

    def plan(self, action):
        self.control("Plan", "s", action)

    def record(self, name, python, rust, *, scope="Authority1", reason="",
               observation=False):
        now = Counter({str(k): int(v) for k, v in self.control("Reads").items()})
        calls = now - self.trace
        TOTAL.update(calls)
        self.trace = now
        same = python == rust
        status = "OFFLINE_PASS" if same else "DIFFERENCE"
        if observation:
            status = "REFERENCE_ONLY"
        if not same and not reason:
            raise AssertionError((name, python, rust))
        RESULTS.append(dict(name=name, scope=scope, python=python, rust=rust, status=status,
                            reason=reason, calls=dict(calls)))

    def expect(self, name, expected, method, *, modem=None, epoch=1, target=None, args=()):
        modem = modem or M1
        before = len(self.peer.log)
        actual = [invoke(f, modem, epoch, target or modem, method, args) for f in self.both]
        assert actual == [expected, expected], (name, actual)
        self.peer.quiet(0)
        assert before == len(self.peer.log)
        self.record(name, *actual)

    def draft(self, name, modem, method="Create"):
        values = {"number": NUMBER}
        if method == "Create":
            values.update(text="synthetic", validity=dbus.Struct(
                (dbus.UInt32(1), dbus.UInt32(5, variant_level=1)), signature="uv"))
        paths = []
        rows = []
        for f in self.both:
            target = invoke(f, modem, 1, modem, method, [fields(**values)])
            assert target.startswith(MROOT + ("/SMS/" if method == "Create" else "/Call/")), target
            paths.append(target)
            lines, children = snap(f)
            rows.append(children[target])
            assert lines[str(1 if modem == M1 else 2)] == [1, 71]
        assert rows[0] == [1 if modem == M1 else 2, 1, False]
        self.record(name, *rows)
        return paths

    def paired(self, name, expected, paths, method, modem=None, epochs=(1, 1), reason=""):
        modem = modem or M1
        rows = [invoke(f, modem, gen, path, method)
                for f, gen, path in zip(self.both, epochs, paths, strict=True)]
        assert rows[0] == expected, (name, rows)
        self.record(name, *rows, reason=reason)
        self.peer.quiet(0)
        return rows

    def claim(self):
        for bus in self.both:
            assert bus.bus.request_name(OF, dbus.bus.NAME_FLAG_DO_NOT_QUEUE) == 1


@contextlib.contextmanager
def hosts(config):
    with fixture(start=False) as py, pair(config.program) as (rust, peer, root):
        assert py.address != rust.address
        for bus in (py, rust):
            assert bus.environment["DBUS_SESSION_BUS_ADDRESS"] == bus.address
            assert bus.environment["DBUS_SYSTEM_BUS_ADDRESS"] == bus.address
            assert bus.address == "unix:path=" + str(bus.socket)
            assert bus.address.startswith("unix:path=/tmp/a22x-v5-bus-")
        py.command = [sys.executable, "-IB", str(HERE / "reference_service.py"),
                      "--root", str(config.reference), "--socket", str(py.socket),
                      "--reference", config.digest, "--fixtures", str(config.stage)]
        py.start()
        twins = Twins(py, rust, peer, root)
        assert all(f.bus.name_has_owner(MM) and not f.bus.name_has_owner(OF) for f in twins.both)
        yield twins
        peer.quiet(.01)
        assert not peer.markers()
        FRAMES.update(str(op) for op, _, _, _ in peer.log)


def admission(config):
    with hosts(config) as t:
        t.record("authority-interface", *[signatures(f) for f in t.both])
        first = [snap(f) for f in t.both]
        assert first[0] == ({"1": [1, 71], "2": [1, 71]}, {})
        t.record("two-initial-lines", *first)
        t.record("stable-refresh", *[snap(f) for f in t.both])
        t.record("no-initial-change", *[changes(f) for f in t.both])
        t.expect("reader-cannot-mutate", "Unauthorized", "Cancel")
        t.claim()
        for name, effect, method, opts in (
            ("unsupported-inner-route", "Unsupported", "Delete", {}),
            ("unknown-modem", "NotFound", "Cancel", {"modem": MROOT + "/Modem/9"}),
            ("no-generation", "WrongState", "Cancel", {"epoch": 0}),
            ("future-generation", "WrongState", "CreateCall", {"epoch": 2, "args": [fields(number=NUMBER)]}),
            ("foreign-parent-target", "InvalidArgs", "Cancel", {"target": M2}),
            ("unknown-child", "NotFound", "Start", {"target": MROOT + "/Call/999"}),
            ("extra-input", "InvalidArgs", "Cancel", {"args": [dbus.Boolean(True)]}),
            ("missing-dictionary", "InvalidArgs", "CreateCall", {}),
            ("wrong-signature", "InvalidArgs", "Create", {"args": [dbus.String("synthetic")]}),
            ("wrong-nested-type", "InvalidArgs", "Create", {"args": [fields(number=dbus.UInt32(7))]}),
            ("wrong-voice-number-type", "InvalidArgs", "CreateCall", {"args": [fields(number=dbus.Boolean(False))]}),
            ("signed-validity", "InvalidArgs", "Create", {"args": [fields(number=NUMBER, text="synthetic",
               validity=dbus.Struct((dbus.UInt32(1), dbus.Int32(5, variant_level=1)), signature="uv"))]}),
            ("unsupported-voice-key", "Unsupported", "CreateCall", {"args": [fields(number=NUMBER, other=True)]}),
            ("unsupported-sms-key", "Unsupported", "Create", {"args": [fields(number=NUMBER, text="synthetic", other=True)]}),
            ("malformed-destination", "InvalidArgs", "CreateCall", {"args": [fields(number="invalid")]}),
            ("sms-empty", "InvalidArgs", "Create", {"args": [fields(number=NUMBER, text="")]}),
            ("binary-only-draft", "Unsupported", "Create", {"args": [fields(number=NUMBER, data=dbus.ByteArray(b"x"))]}),
            ("cancel-unbound", "WrongState", "Cancel", {}),
            ("respond-unbound", "WrongState", "Respond", {"args": [dbus.String("1")]}),
        ):
            t.expect(name, effect, method, **opts)
        for f in t.both:
            assert f.bus.release_name(OF) == 1
        t.expect("released-adapter-refused", "Unauthorized", "Cancel")
        assert not t.peer.log


def children(config):
    with hosts(config) as t:
        t.claim()
        first = t.draft("create-sim1-sms", M1)
        second = t.draft("create-sim2-sms", M2)
        call = t.draft("create-sim1-call", M1, "CreateCall")
        t.record("draft-change-count", *[changes(f) for f in t.both],
                 reason="Rust also signals child changes. Python Changed tracks visible line epochs.")
        for i, modem in enumerate((M1, M2)):
            selected = []
            for side, bus in enumerate(t.both):
                sms = bus.mm(modem, MSG, "List")
                voice = bus.mm(modem, VOICE, "ListCalls")
                assert list(sms) == [[first, second][i][side]]
                assert list(voice) == ([] if i else [call[side]])
                selected.append([len(sms), len(voice)])
            t.record("lists-sim" + str(i + 1), *selected, scope="PerSim")
        t.paired("foreign-sms", "WrongState", first, "Send", M2)
        t.paired("foreign-call", "WrongState", call, "Hangup", M2)
        t.paired("sms-as-call", "InvalidArgs", first, "Start")
        t.paired("call-as-sms", "InvalidArgs", call, "Send")
        t.paired("outgoing-cannot-answer", "WrongState", call, "Accept")
        t.plan("first-READY")
        card(t.root, event=3)
        rows = [snap(f) for f in t.both]
        for index, (lines, objects) in enumerate(rows):
            assert lines == {"1": [2, 71], "2": [1, 71]}
            assert objects == {second[index]: [2, 1, False]}
        t.record("primary-fresh-token-and-child-filter", *[(a, list(b.values())) for a, b in rows])
        t.paired("stale-sms-epoch", "WrongState", first, "Send")
        t.paired("stale-call-epoch", "WrongState", call, "Start")
        result = t.paired("retired-primary-child", "WrongState", first, "Send", epochs=(2, 2),
                          reason="Rust removes the old backend child. Python keeps it outside the current snapshot.")
        assert result[1] == "NotFound"
        t.plan("second-READY")
        secondary(t.root, epoch=6, boundary=17)
        t.record("secondary-new-line-and-draft-revocation", *[snap(f) for f in t.both])
        t.paired("retired-secondary-child", "NotFound", second, "Send", modem=M2, epochs=(2, 2))
        assert not t.peer.log


def visibility(config):
    with hosts(config) as t:
        t.claim()
        initial = [snap(f)[0] for f in t.both]
        assert initial[0] == initial[1]
        for f in t.both:
            assert not changes(f)
        for index, (kind, expected) in enumerate((
            ("CARD_NOT_PRESENT", ["2"]), ("PUK_REQUIRED", ["2"]),
            ("PIN_REQUIRED", ["2"]), ("READY", ["1", "2"]),
        )):
            t.plan("first-" + kind)
            card(t.root, status=kind, event=3 + index)
            views = [snap(f)[0] for f in t.both]
            assert all(sorted(v) == expected and v["2"] == [1, 71] for v in views)
            if kind == "READY":
                assert views[0]["1"] == [2, 71] and views[1]["1"] == [5, 71]
            t.record("visibility-" + kind, *views, reason=(
                "Native bindings advance at every replacement, including locked or missing lines. "
                "Python increments the public epoch only on reappearance.") if kind == "READY" else "")
            deltas = [changes(f) for f in t.both]
            t.record("visibility-signal-" + kind, *deltas,
                     reason="Native Changed covers replaced witnesses even while the line is not routable.")
            t.expect("retired-epoch-" + kind, "WrongState", "Cancel")
        t.plan("second-ABSENT")
        write(t.root / "sim2_v2", "version=2\n")
        hidden = [snap(f)[0] for f in t.both]
        assert all(set(v) == {"1"} for v in hidden)
        t.record("secondary-absent", *[sorted(v) for v in hidden])
        t.plan("second-READY")
        secondary(t.root, epoch=7, boundary=25)
        views = [snap(f)[0]["2"] for f in t.both]
        assert all(v[0] > 1 and v[1] == 71 for v in views)
        t.record("secondary-returned", *views, reason="Public serial and backend witness counters advance at different points.")
        t.expect("old-secondary-epoch", "WrongState", "Cancel", modem=M2)
        t.plan("second-PACKET")
        secondary(t.root, epoch=8, boundary=33, cs=-1)
        views = [snap(f)[0]["2"][0] for f in t.both]
        errors = [invoke(bus, M2, epoch, M2, "CreateCall", [fields(number=NUMBER)])
                  for bus, epoch in zip(t.both, views, strict=True)]
        assert errors == ["WrongState", "WrongState"]
        t.record("sim2-packet-only-no-call", *errors)
        assert not t.peer.log


def submissions(config):
    with hosts(config) as t:
        t.claim()
        for slot, modem in enumerate((M1, M2), start=1):
            paths = t.draft(f"queue-draft-{slot}", modem)
            calls = [pending(bus, modem, path, "Send") for bus, path in zip(t.both, paths, strict=True)]
            t.peer.lookup(slot)
            t.peer.read(5, slot, part=1, total=1)
            statuses = []
            for bus, call, path in zip(t.both, calls, paths, strict=True):
                call.waiting()
                lines, objects = snap(bus)
                statuses.append([lines[str(slot)], objects[path]])
            assert statuses[0] == [[1, 87], [slot, 1, True]]
            t.record(f"submission-bound-and-pending-{slot}", *statuses)
            t.control("Resolve", "s", "ok" if slot == 1 else "negative")
            t.peer.sms(reject=slot == 2)
            result = [resolved(call) for call in calls]
            assert result[0] == ("ok" if slot == 1 else "Failed")
            t.record(f"submission-deferred-result-{slot}", *result)
            rows = []
            for bus, path in zip(t.both, paths, strict=True):
                lines, objects = snap(bus)
                rows.append([lines[str(slot)], objects[path]])
            assert rows[0] == [[1, 71], [slot, 1, False]]
            t.record(f"submission-settled-{slot}", *rows)
        stats = t.control("Stats")
        assert stats["submit1"] == 1 and stats["submit2"] == 1
        assert [(op, lane) for op, lane, *_ in t.peer.log] == [(4, 1), (5, 1), (4, 2), (5, 2)]


def voice(config):
    for slot, modem in enumerate((M1, M2), start=1):
        with hosts(config) as t:
            t.claim()
            if slot == 1:
                paths = t.draft("outgoing-call", modem, "CreateCall")
                method, code = "Start", 1
            else:
                first = str(t.control("Incoming", "ys", slot, "call"))
                t.peer.event(3, 0x0202, seq=1, slot=slot, tag=0)
                assert t.peer.read(7, slot) == b""
                sample = bytes([1, 0, 0, 1, 0, 5, 0, len(NUMBER), 0]) + NUMBER.encode()
                t.peer.event(2, 0x0206, sample, seq=2, slot=slot, tag=0)
                wait(lambda: t.rs.mm(modem, VOICE, "ListCalls"))
                second, = t.rs.mm(modem, VOICE, "ListCalls")
                paths = (first, str(second))
                method, code = "Accept", 2
                for bus, selected in zip(t.both, paths, strict=True):
                    assert list(bus.mm(M2, VOICE, "ListCalls")) == [selected]
                    assert not list(bus.mm(M1, VOICE, "ListCalls"))
            calls = [pending(bus, modem, path, method)
                     for bus, path in zip(t.both, paths, strict=True)]
            t.peer.read(code, slot)
            t.peer.ack()
            result = [resolved(call) for call in calls]
            assert result[0] == "ok"
            t.record("invoke-" + method, *result)
            rows = [snap(f)[1][path] for f, path in zip(t.both, paths, strict=True)]
            assert rows[0] == [slot, 1, True]
            t.record("voice-owner-pending-" + method, *rows)
            calls = [pending(bus, modem, path, "Hangup") for bus, path in zip(t.both, paths, strict=True)]
            t.peer.read(3, slot)
            t.peer.ack()
            result = [resolved(call) for call in calls]
            assert result[0] == "ok"
            t.record(f"release-on-same-line-{slot}", *result)
            rows = [snap(f)[1][path] for f, path in zip(t.both, paths, strict=True)]
            assert rows[0] == [slot, 1, False]
            t.record(f"voice-settled-{slot}", *rows)
            assert all(lane == slot for _, lane, *_ in t.peer.log)
            stats = t.control("Stats")
            assert stats[("dial" if slot == 1 else "answer") + str(slot)] == 1
            assert stats["hangup" + str(slot)] == 1


def ussd_fixture(peer, menu):
    # Feed the exact same synthetic string as the private Python provider.
    peer.sec += 1
    text = b"synthetic-prompt" if menu else b"synthetic-end"
    peer.event(3, 0x0c08, bytes([2 if menu else 1, 0x44, len(text)]) + text, peer.sec, tag=0)


def supplementary(config):
    for slot, modem in enumerate((M1, M2), start=1):
        with hosts(config) as t:
            t.claim()
            other = M2 if slot == 1 else M1
            calls = [pending(bus, modem, modem, "Initiate", [dbus.String("*123#")]) for bus in t.both]
            assert t.peer.read(6, slot)[0] == 1
            t.peer.ack()
            wait(lambda: snap(t.rs)[0][str(slot)][1] == 79)
            flags = [snap(bus)[0][str(slot)] for bus in t.both]
            assert flags[0] == [1, 79]
            t.record(f"ussd-initiated-{slot}", *flags)
            t.control("Ussd", "ys", slot, "request")
            ussd_fixture(t.peer, True)
            replies = [resolved(call) for call in calls]
            assert replies[0] == "synthetic-prompt"
            t.record(f"ussd-typed-reply-{slot}", *replies)
            t.expect(f"ussd-other-line-cannot-cancel-{slot}", "WrongState", "Cancel", modem=other)
            if slot == 1:
                calls = [pending(bus, modem, modem, "Respond", [dbus.String("1")]) for bus in t.both]
                assert t.peer.read(6, slot)[0] == 2
                t.peer.ack()
                t.control("Ussd", "ys", slot, "end")
                ussd_fixture(t.peer, False)
                replies = [resolved(call) for call in calls]
                assert replies[0] == "synthetic-end"
                t.record("ussd-respond", *replies)
            else:
                calls = [pending(bus, modem, modem, "Cancel") for bus in t.both]
                assert t.peer.read(6, slot)[0] == 3
                t.peer.ack()
                replies = [resolved(call) for call in calls]
                assert replies[0] == "ok"
                t.record("ussd-cancel", *replies)
            flags = [snap(bus)[0][str(slot)] for bus in t.both]
            assert flags[0] == [1, 71]
            t.record(f"ussd-closed-{slot}", *flags)
            assert [(op, lane) for op, lane, *_ in t.peer.log] == [(6, slot), (6, slot)]


def boundaries(config):
    with hosts(config) as t:
        t.claim()
        snap(t.py)
        t.plan("guard-active")
        out = invoke(t.py, M1, 1, M1, "Create", [fields(number=NUMBER, text="synthetic")])
        assert out == "InProgress"
        t.plan("guard-idle")
        t.record("guard-reentry", out, None, observation=True,
                 reason="The native MM loop serializes dispatch. A nested guard has no external entry point.")
        t.plan("legacy-send")
        lines, _ = snap(t.py)
        assert lines["1"][1] == lines["2"][1] == 69
        out = invoke(t.py, M1, 1, M1, "Create", [fields(number=NUMBER, text="synthetic")])
        assert out == "Unsupported"
        t.plan("legacy-off")
        t.record("legacy-explicit-sms-disabled", [69, out], None, observation=True,
                 reason="The native MM profile uses explicit SMS routing. No legacy fallback is configured.")
        t.plan("status-inactive")
        assert sorted(snap(t.py)[0]) == ["2"]
        t.plan("status-active")
        current = snap(t.py)[0]
        assert current["1"] == [2, 71]
        t.record("inactive-property-restored", current, None, observation=True,
                 reason="Native SIM Active is derived from the accepted line and cannot be changed independently.")
        t.plan("blocked")
        assert snap(t.py) == ({}, {})
        t.plan("unblocked")
        current = snap(t.py)[0]
        assert current == {"1": [3, 71], "2": [2, 71]}
        t.record("radio-gated", current, None, observation=True,
                 reason="A failed native run witness ends the owner instead of reallocating an in-place epoch.")
        t.plan("sms-uncertain")
        uncertain = snap(t.py)[0]["2"][1]
        assert uncertain == 103
        t.record("uncertain-bit", uncertain, None, observation=True,
                 reason="Synthetic local Python uncertainty flag, no physical operation or deliberate timeout.")
        assert not t.peer.log


def freshness(config):
    with hosts(config) as t:
        t.claim()
        assert all(snap(f)[0] == {"1": [1, 71], "2": [1, 71]} for f in t.both)
        for slot, modem in enumerate((M1, M2), start=1):
            t.plan("before-invoke")
            if slot == 1:
                card(t.root, event=3)
            else:
                secondary(t.root, epoch=6, boundary=17)
            t.expect(f"sim{slot}-replacement-before-invoke", "WrongState", "Create", modem=modem,
                     args=[fields(number=NUMBER, text="synthetic")])
            rows = [snap(f) for f in t.both]
            assert rows[0][0][str(slot)] == [2, 71] and rows[0][1] == {}
            t.record(f"sim{slot}-before-invoke-no-draft", *rows)
        assert not t.peer.log
        # The private Rust endpoint is a serialized event loop. There is no
        # external operation to inject a replacement *inside* its handler.
        for slot, modem in enumerate((M1, M2), start=1):
            t.plan("during-handler")
            reply = invoke(t.py, modem, 2, modem, "Create", [fields(number=NUMBER, text="synthetic")])
            lines, objects = snap(t.py)
            assert reply == "WrongState" and lines[str(slot)] == [3, 71] and not objects
            t.record(f"sim{slot}-replacement-inside-handler", reply, None, observation=True,
                     reason="A synthetic nested callback changes the witness after Invoke preflight.")
        t.plan("repeat-row")
        assert list(snap(t.py)[0]) == ["2"]
        reply = invoke(t.py, M1, 3, M1, "Create", [fields(number=NUMBER, text="synthetic")])
        assert reply == "WrongState"
        t.record("sim1-ambiguous-witness", reply, None, observation=True,
                 reason="The Python provider can lose one witness in place. Malformed native input is a source fault.")
        assert not t.peer.log


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage", type=Path, required=True)
    parser.add_argument("--reference", type=Path)
    parser.add_argument("--program", type=Path, required=True)
    options = parser.parse_args()
    options.stage = options.stage.resolve(strict=True)
    options.reference = (options.reference or options.stage).resolve(strict=True)
    options.program = options.program.resolve(strict=True)
    options.digest = digest(options.reference / DAEMON)
    if not __debug__ or options.digest not in (ORACLE, ORIGINAL) or options.program.name != "a22x-modemd":
        raise RuntimeError("pinned synthetic fixtures required")
    sys.path.insert(0, str(options.stage / "packaging/a22x/native/mm-daemon/tests"))
    global M1, M2, S1, S2, MROOT, MM, OF, EXT, wait, snapshot, fixture, card, secondary, write
    global Deferred, MSG, VOICE, NUMBER, pair, pump
    from staged import M1, M2, S1, S2, MROOT, MM, OF, EXT, wait, snapshot, fixture, card, secondary, write
    from io_fixture import Deferred, MSG, VOICE, NUMBER, pair, pump
    for group in (admission, children, visibility, submissions, voice, supplementary, boundaries, freshness):
        group(options)
    print(json.dumps(dict(source_sha256=options.digest, target_revision=BASE, overlay=FIX,
                          platform="arm64-qemu" if os.environ.get("A22X_REPLAY_QEMU_SYSROOT") else "host",
                          binary=digest(options.program), calls=TOTAL, cases=RESULTS, synthetic_frames=FRAMES,
                          activation="NOT_RUN", physical="NOT_RUN"), sort_keys=True))


if __name__ == "__main__":
    main()
