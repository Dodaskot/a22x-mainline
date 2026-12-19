"""Black-box tests of the separately built oFono owner on a private D-Bus."""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from unittest.mock import patch

import dbus

import bridge_ussd
import ofono_bridge as common
from authority_provider import arguments, reference
from external_ofono import OFONO_VOICE_ACK_SHA, process, wait
from ofono_bridge import (ERR, FDO, NUMBER, bridge, control, messages, modems, names, plan,
                          properties, refused, stats, take, voice)
from ofono_client import ARCHIVE_SHA256, clients
from private_fixture import CALL, MM, MROOT, OF, fixture, launch, stop
from reference import Source
from runner import SYSROOT, command, executable


PROVIDER = Path(__file__).with_name("authority_provider.py")
PROGRAM = executable("a22x-ofono-owner")
AUTHORITY = "org.a22x.ModemAuthority1"
DBUS = "org.freedesktop.DBus"


def owner_args(f, program=PROGRAM):
    assert f.address == "unix:path=" + str(f.socket)
    assert f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    assert f.environment.get("DBUS_SYSTEM_BUS_ADDRESS") == f.address
    name = str(f.bus.get_name_owner(MM))
    pid = f.call(DBUS, "/org/freedesktop/DBus", DBUS, "GetConnectionUnixProcessID", "s", name)
    return command(program) + ["--bus-socket", str(f.socket), "--mm-owner", name,
                               "--mm-pid", str(pid), "--client-uid", str(os.getuid())]


@contextlib.contextmanager
def provider(f, options, *, legacy=False):
    args = [sys.executable, "-B", PROVIDER, "--private-socket", str(f.socket),
            "--daemon-sha256", options.daemon_sha256]
    args += ["--commit", options.commit] if options.commit else ["--tree", options.tree]
    proc, ready = launch(args + (["--legacy"] if legacy else []), f.environment)
    try:
        assert ready == "READY"
        params = owner_args(f, options.program)
        assert int(params[-3]) == proc.pid
        yield proc, params
    finally:
        stop(proc)


@contextlib.contextmanager
def pair(options, activation=None, *, legacy=False):
    with fixture(start=False, activatable=activation) as f, provider(
            f, options, legacy=legacy) as (proc, params):
        yield f, proc, params


def discover(options):
    # This independent GLib client starts before org.ofono. It follows
    # standard owner changes and manager signals without inspecting any
    # Authority metadata or interpreting MM/oFono object path suffixes.
    from gi.repository import Gio, GLib

    with pair(options) as (f, _, args):
        connection = Gio.DBusConnection.new_for_address_sync(
            f.address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
            Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        manager = OF + ".Manager"
        names_seen, removed, added, failures = [], [], [], []
        radios = {}
        context = GLib.MainContext.default()

        def run_until(test):
            while context.pending():
                context.iteration(False)
            assert not failures
            return test()

        def appeared(bus, _, unique):
            names_seen.append(unique)
            try:
                reply = bus.call_sync(unique, "/", manager, "GetModems", None,
                                      GLib.VariantType.new("(a(oa{sv}))"),
                                      Gio.DBusCallFlags.NO_AUTO_START, 3000, None)
                radios.update(reply.unpack()[0])
            except GLib.Error as error:
                failures.append(error.code)

        def vanished(*_):
            radios.clear()

        def changed(_, sender, path, iface, member, payload):
            if not names_seen or sender != names_seen[-1]:
                return
            assert path == "/" and iface == manager
            if member == "ModemRemoved":
                old, = payload.unpack()
                radios.pop(old, None)
                removed.append(old)
            if member == "ModemAdded":
                new, props = payload.unpack()
                radios[new] = props
                added.append(new)

        subscription = connection.signal_subscribe(None, manager, None, "/", None,
                                                   Gio.DBusSignalFlags.NONE, changed)
        watch = Gio.bus_watch_name_on_connection(connection, OF, Gio.BusNameWatcherFlags.NONE,
                                                  appeared, vanished)
        try:
            for i in range(2):
                with bridge(f, args):
                    wait(lambda: run_until(lambda: len(radios) == 2))
                    assert all(OF + ".MessageManager" in fields["Interfaces"]
                               for fields in radios.values())
                    assert names_seen[-1] == f.bus.get_name_owner(OF)
                    if i == 0:
                        first = set(radios)
                        plan(f, "replace2")
                        wait(lambda: run_until(lambda: len(removed) == len(added) == 1))
                        assert first - set(radios) == set(removed)
                        assert set(radios) - first == set(added)
                    else:
                        assert set(radios) - first == set(added)
                wait(lambda: run_until(lambda: not radios))
            assert len(set(names_seen)) == 2 and not bridge_ussd.actions(f)
            return dict(client="Gio", adapters=len(names_seen), removed=len(removed),
                        added=len(added), unsolicited_writes=0)
        finally:
            Gio.bus_unwatch_name(watch)
            connection.signal_unsubscribe(subscription)
            connection.close_sync(None)


def settings_clients(options, scripts):
    with pair(options) as (f, _, args), bridge(f, args):
        radios = names(f)
        listed = common.client(f, scripts, "list-operators")
        for path in radios.values():
            assert path in listed
            for verb in ("enable-modem", "online-modem"):
                assert path in common.client(f, scripts, verb, path)
        assert not bridge_ussd.actions(f)
        assert not control(f, "Reads").get("Invoke")
        return dict(clients=3, executions=5, writes=0)


def owner_epoch(options):
    with fixture(start=False) as f:
        previous = None
        for iteration in range(2):
            with provider(f, options) as (proc, args), bridge(f, args) as adapter:
                current = names(f)
                authority = f.mm(MROOT, AUTHORITY, "GetSnapshot")[1]
                assert sorted(row[2] for row in authority.values()) == [1, 1]
                if previous is not None:
                    assert set(current.values()).isdisjoint(previous.values())
                    for radio in previous.values():
                        refused(f, FDO + "UnknownObject", radio, "VoiceCallManager",
                                "Dial", "ss", NUMBER, "default")
                        refused(f, FDO + "UnknownObject", radio, "MessageManager",
                                "SendMessage", "ss", NUMBER, "synthetic")
                    assert not control(f, "Reads").get("Invoke")
                previous = current
                if iteration == 0:
                    proc.terminate()
                    proc.wait(timeout=5)
                    assert adapter.wait(timeout=5) != 0
                    assert not f.bus.name_has_owner(OF)
        return dict(mm_connections=2, generation_reused=True, old_requests_rejected=4, writes=0)


def api_shape(options):
    from private_fixture import INTROSPECT
    from xml.etree import ElementTree

    def members(f, path):
        xml = f.call(OF, path, INTROSPECT, "Introspect")
        methods = set()
        for interface in ElementTree.fromstring(xml).findall("interface"):
            name = interface.get("name")
            if not name.startswith(OF + "."):
                continue
            for item in interface:
                assert item.tag in ("method", "signal")
                args = tuple((arg.get("type"), arg.get("direction", "out" if item.tag == "signal" else "in"))
                             for arg in item.findall("arg"))
                methods.add((name, item.tag, item.get("name"), args))
        return methods

    def exercise(legacy):
        with pair(options, legacy=legacy) as (f, _, args), (original(f) if legacy else bridge(f, args)):
            expected = members(f, "/")
            for slot, radio in sorted(names(f).items()):
                expected.update(members(f, radio))
                before = bridge_ussd.actions(f)
                for prop in ("Online", "Powered"):
                    f.of(radio, "Modem", "SetProperty", "sv", prop, dbus.Boolean(True))
                    refused(f, ERR + "NotImplemented", radio, "Modem", "SetProperty", "sv",
                            prop, dbus.Boolean(False))
                    refused(f, ERR + "InvalidArguments", radio, "Modem", "SetProperty", "sv",
                            prop, "true")
                refused(f, ERR + "InvalidArguments", radio, "Modem", "SetProperty", "sv",
                        "Name", "Other")
                refused(f, ERR + "NotImplemented", radio, "Modem", "SetProperty", "sv",
                        "Lockdown", dbus.Boolean(False))
                operators = f.of(radio, "NetworkRegistration", "GetOperators")
                assert not operators and operators.signature == "(oa{sv})"
                for member in ("DialLast", "ReleaseAndSwap"):
                    refused(f, ERR + "NotImplemented", radio, "VoiceCallManager", member)
                assert bridge_ussd.actions(f) == before
                dial = f.of(radio, "VoiceCallManager", "Dial", "ss", NUMBER, "default")
                expected.update(members(f, dial))
                f.of(dial, "VoiceCall", "Hangup")
                wait(lambda: not f.of(radio, "VoiceCallManager", "GetCalls"))
                queued = f.of(radio, "MessageManager", "SendMessage", "ss", NUMBER, "synthetic")
                common.submitted(f, slot, 1)
                expected.update(members(f, queued))
                common.resolve(f, "ok")
                wait(lambda: not f.of(radio, "MessageManager", "GetMessages"))
            return expected

    python = exercise(True)
    native = exercise(False)
    assert native == python, (python - native, native - python)
    return dict(interfaces=len({item[0] for item in native}),
                methods=sum(item[1] == "method" for item in native),
                signals=sum(item[1] == "signal" for item in native))


def connection_churn(options):
    # Exceed the live-client limit sequentially. Every closed connection
    # must leave the set, and no unrelated peer is an automatic subscriber.
    with pair(options) as (f, _, args), bridge(f, args):
        baseline = names(f)
        for _ in range(140):
            client = dbus.bus.BusConnection(f.address)
            try:
                assert len(client.call_blocking(OF, "/", OF + ".Manager", "GetModems",
                                                "", (), timeout=3)) == 2
            finally:
                client.close()
        assert names(f) == baseline and not bridge_ussd.actions(f)
    return 140


def admission(options):
    rejected = 0

    def deny(f, args, expected):
        before = f.bus.name_has_owner(OF)
        called = subprocess.run(args, env=f.environment, capture_output=True, timeout=10, text=True)
        assert not called.stdout and called.returncode and expected in called.stderr, called.stderr
        assert f.bus.name_has_owner(OF) == before and not stats(f)

    with common.pair(common.Recipe(reference="release-ack")) as (f, _, _):
        # The old test-only interface and a working standard MM are insufficient.
        deny(f, owner_args(f, options.program), "Read")
        rejected += 1
    with pair(options) as (f, proc, args):
        for fault in ("wrong-version", "bad-slot", "bad-generation", "bad-flag", "bad-card",
                      "bad-release", "bad-ussd", "both-ussd", "zero-generation"):
            plan(f, fault)
            deny(f, args, "Shape")
            rejected += 1
        plan(f, "")
        for variant, reason in [(args[:-1], "Usage"), (args[:-1] + ["-1"], "Usage"),
                                (args[:-3] + [str(proc.pid + 1)] + args[-2:], "Owner"),
                                (args[:-5] + [str(f.bus.get_unique_name())] + args[-4:], "Owner")]:
            deny(f, variant, reason)
            rejected += 1
        assert f.bus.request_name(OF, 4) == 1
        deny(f, args, "Conflict")
        assert f.bus.get_name_owner(OF) == f.bus.get_unique_name()
        rejected += 1
    for activatable in (MM, OF):
        with pair(options, activation=activatable) as (f, _, args):
            deny(f, args, "Conflict")
            rejected += 1
    with pair(options) as (f, _, args):
        plan(f, "bad-uid")
        deny(f, args, "Read")
        rejected += 1
    with pair(options) as (f, _, args), bridge(f, args[:-1] + [str(os.getuid() + 1)]):
        refused(f, FDO + "AccessDenied", "/", "Manager", "GetModems")
        epoch = str(f.bus.get_name_owner(MM)).split(".")[-1]
        refused(f, FDO + "AccessDenied", "/a22x_sim1_m" + epoch + "_g1", "MessageManager",
                "SendMessage", "ss", NUMBER, "synthetic")
        assert not control(f, "Reads").get("Invoke")
        rejected += 2
    return rejected


def privacy(options):
    with pair(options) as (f, _, args), bridge(f, args):
        observer = dbus.bus.BusConnection(f.address)
        traffic = []
        received = 0

        def observe(_, message):
            if (message.get_type() == dbus.lowlevel.MESSAGE_TYPE_SIGNAL and
                    (message.get_interface() or "").startswith(OF + ".")):
                traffic.append(message.get_destination())

        try:
            observer.add_message_filter(observe)
            observer.add_match_string("type='signal'")
            radios = names(f)
            assert "SYNTHETIC_PRIVATE_FIELD" not in repr(modems(f))
            for slot, radio in sorted(radios.items()):
                fields = properties(f, radio, "SimManager")
                assert not ({"SubscriberIdentity", "CardIdentifier", "SubscriberNumbers"} & set(fields))
                control(f, "Incoming", "ys", slot, "sms")
                rows = wait(lambda: take(f))
                assert [(p, v[0]) for p, _, event, _, v in rows if event == "IncomingMessage"] == [
                    (radio, "synthetic")]
                received += 1
                incoming = control(f, "Incoming", "ys", slot, "call")
                wait(lambda: f.of(radio, "VoiceCallManager", "GetCalls"))
                control(f, "Step", "os", incoming, "ended")
                wait(lambda: not f.of(radio, "VoiceCallManager", "GetCalls"))
                bridge_ussd.event(f, slot, "network-notification")
                notification = []
                def notified():
                    notification.extend(bridge_ussd.signals(f, radio))
                    return notification
                assert wait(notified)[-1][0] == "NotificationReceived"
                received += 1
            observer.get_name_owner(OF)
            take(f)
            assert received == 4 and not traffic
            # A new authorized peer must discover the service independently.
            observer.call_blocking(OF, "/", OF + ".Manager", "GetModems", "", (), timeout=3)
            control(f, "Incoming", "ys", 1, "sms")
            wait(lambda: take(f))
            observer.get_name_owner(OF)
            take(f)
            assert traffic == [observer.get_unique_name()]
            return dict(primary_sms_ussd=received, unrelated=0, after_discovery=len(traffic))
        finally:
            observer.close()


def locks(options):
    with pair(options) as (f, _, args), bridge(f, args):
        before = names(f)
        for choice, pin in (("primary-pin", "pin"), ("primary-puk", "puk"),
                            ("secondary-pin", "pin2"), ("secondary-puk", "puk2"),
                            ("unlocked", "none")):
            plan(f, choice)
            wait(lambda: properties(f, names(f)[2], "SimManager").get("PinRequired") == pin)
            radio = names(f)[2]
            assert names(f)[1] == before[1]
            assert properties(f, radio, "SimManager")["Present"]
            interfaces = properties(f, radio, "Modem")["Interfaces"]
            if pin in ("pin", "puk"):
                assert radio.endswith("_g0") and list(interfaces) == [OF + ".SimManager"]
                refused(f, FDO + "UnknownInterface", radio, "MessageManager",
                        "SendMessage", "ss", NUMBER, "synthetic")
                refused(f, FDO + "UnknownObject", before[2], "VoiceCallManager",
                        "Dial", "ss", NUMBER, "default")
            else:
                assert radio != before[2] and not radio.endswith("_g0")
                assert OF + ".VoiceCallManager" in interfaces and OF + ".MessageManager" in interfaces
                if pin != "none":
                    path = f.of(radio, "VoiceCallManager", "Dial", "ss", NUMBER, "default")
                    f.of(path, "VoiceCall", "Hangup")
        plan(f, "legacy-sms")
        wait(lambda: all(OF + ".MessageManager" not in row["Interfaces"] for row in modems(f).values()))
        assert stats(f)["dial2"] == stats(f)["hangup2"] == 2 and not stats(f).get("Send")
        return dict(primary_blocked=2, secondary_usable=2, legacy_sms_withdrawn=2)


def crossing(options):
    count = 0
    for slot in (1, 2):
        for transition in ("before-invoke", "during-handler"):
            for action in (("MessageManager", "SendMessage", "ss", NUMBER, "synthetic"),
                           ("VoiceCallManager", "Dial", "ss", NUMBER, "default")):
                with pair(options) as (f, _, args), bridge(f, args):
                    old = names(f)
                    plan(f, transition)
                    refused(f, ERR + "NotAvailable", old[slot], *action)
                    wait(lambda: names(f)[slot] != old[slot])
                    assert names(f)[3-slot] == old[3-slot]
                    assert control(f, "Reads")["Invoke"] == 1
                    assert not {"Start", "Send", "disallowed", "dial1", "dial2",
                                "submit1", "submit2"}.intersection(stats(f))
                    count += 1
    return count


def release(options):
    for slot in (1, 2):
        with pair(options) as (f, _, args):
            with bridge(f, args) as first:
                radio = names(f)[slot]
                current = control(f, "Incoming", "ys", slot, "call")
                path = wait(lambda: f.of(radio, "VoiceCallManager", "GetCalls"))[0][0]
                f.of(path, "VoiceCall", "Answer")
                assert f.get(current, CALL, "State") == 3
                first.kill()
                first.wait(timeout=5)
            with bridge(f, args):
                path, fields = f.of(radio, "VoiceCallManager", "GetCalls")[0]
                assert fields["State"] == "incoming"
                refused(f, ERR + "InProgress", path, "VoiceCall", "Answer")
                plan(f, "uncertain-hangup")
                refused(f, ERR + "Failed", radio, "VoiceCallManager", "HangupAll")
                refused(f, ERR + "InProgress", path, "VoiceCall", "Hangup")
                assert stats(f)["answer" + str(slot)] == stats(f)["hangup" + str(slot)] == 1
            with bridge(f, args):
                path, fields = f.of(radio, "VoiceCallManager", "GetCalls")[0]
                assert fields["State"] == "incoming"
                refused(f, ERR + "InProgress", path, "VoiceCall", "Hangup")
                assert stats(f)["hangup" + str(slot)] == 1
                control(f, "Step", "os", current, "ended")
                wait(lambda: not f.of(radio, "VoiceCallManager", "GetCalls"))
    return dict(pending_answer=2, uncertain_hangup=2, duplicate_writes=0)


@contextlib.contextmanager
def original(f):
    with process(f, Source("release-ack", git_snapshot=True),
                 expect_empty=False, expected_sha=OFONO_VOICE_ACK_SHA) as (proc, _):
        wait(lambda: len(modems(f)) == 2)
        yield proc


def rollback(options):
    from measure_bridge import query
    with pair(options, legacy=True) as (f, _, args):
        peer = f.bus.get_name_owner(MM)
        adapters = set()
        for phase in ("original", "native", "rollback"):
            assert not f.bus.name_has_owner(OF)
            before = bridge_ussd.actions(f)
            with (bridge(f, args) if phase == "native" else original(f)):
                assert f.bus.get_name_owner(MM) == peer
                adapters.add(f.bus.get_name_owner(OF))
                radios = names(f)
                query(f, radios, True)
                assert bridge_ussd.actions(f) == before
                if phase != "native":
                    rejected = subprocess.run(args, env=f.environment, capture_output=True, timeout=10)
                    assert rejected.returncode and b"Conflict" in rejected.stderr
                for slot, radio in sorted(radios.items()):
                    call = f.of(radio, "VoiceCallManager", "Dial", "ss", NUMBER, "default")
                    f.of(call, "VoiceCall", "Hangup")
                    wait(lambda: not f.of(radio, "VoiceCallManager", "GetCalls"))
                assert f.bus.get_name_owner(MM) == peer
            wait(lambda: not f.bus.name_has_owner(OF))
        assert len(adapters) == 3
        assert all(stats(f)[verb + str(i)] == 3 for verb in ("dial", "hangup") for i in (1, 2))
        return dict(mm_owners=1, sequential_adapters=3, unsolicited_writes=0, python=OFONO_VOICE_ACK_SHA)


def run(options):
    scripts = clients(options.archive, ussd=True, settings=True)
    reference(options)
    report = dict(clients=sorted(scripts), settings=settings_clients(options, scripts))
    for test in (messages, voice, bridge_ussd.normal):
        with pair(options) as (f, _, args), bridge(f, args):
            report[test.__name__] = test(f, scripts)
            assert "disallowed" not in stats(f)
            assert control(f, "Reads")["Invoke"] > 0
    # Reuse the same black-box lifecycle checks against the new authority.
    # Only the test startup context changes. No request or response is mocked.
    with patch.object(common, "pair", pair), patch.object(bridge_ussd, "pair", pair):
        with pair(options) as (f, _, args), bridge(f, args):
            common.generation(f)
        common.restart(options)
        common.voice_generation(options)
        common.voice_restart(options)
        bridge_ussd.retire(options, scripts)
        bridge_ussd.restart(options, scripts)
    report["restart"] = dict(voice=True, sms=True, ussd=True, stale_replies=0, resubmissions=0)
    for check in (admission, privacy, locks, crossing, release, rollback, api_shape, connection_churn, owner_epoch, discover):
        report[check.__name__] = check(options)
    return report


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test assertions are required")
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("archive", type=Path)
    parser.add_argument("--program", type=Path, default=PROGRAM)
    options = parser.parse_args()
    print(json.dumps(dict(result="OFFLINE_PASS", bus="private", physical="NOT_RUN",
                          qemu=bool(SYSROOT), authority=options.daemon_sha256,
                          upstream=ARCHIVE_SHA256, program=hashlib.sha256(options.program.read_bytes()).hexdigest(),
                          results=run(options)), sort_keys=True))
