"""Identical, ordered D-Bus requests to pinned Python D18 and native MM.

The private Python fixture accepts direct creation only from the name it
reserves for the adapter. No transport, Start or Send is involved.
"""
import argparse
import json
from collections import Counter

from gi.repository import Gio, GLib

from staged import EXT, M1, M2, MM, MROOT, OF, PROGRAM, SYSROOT, fixture, sha, snapshot
from io_fixture import CALL, MSG, SMS, VOICE, pair
from ofono_owner import provider
from authority_provider import arguments, reference
from ofono_bridge import stats

V = GLib.Variant
CORE = MM + ".Error.Core."
BAD = "InvalidArgs"
UNSUPPORTED = "Unsupported"
NUMBER = ("number", "s", "(000) 000-01")
TEXT = ("text", "s", "synthetic")
EMPTY = ("text", "s", "")
BYTES = ("data", "ay", b"\x01")
EMPTY_BYTES = ("data", "ay", b"")
UNKNOWN = ("unavailable", "v", V("u", 1))
OTHER = ("unknown", "s", "value")
WRONG = ("number", "u", 1)


def validity(kind, signature="u", value=1):
    return ("validity", "(uv)", (kind, V(signature, value)))


def requests(voice):
    yield [], BAD
    yield [WRONG], BAD
    yield [NUMBER, NUMBER], BAD
    yield [NUMBER, UNKNOWN, NUMBER], BAD
    yield [UNKNOWN, NUMBER, UNKNOWN], BAD
    yield [UNKNOWN, OTHER, UNKNOWN], BAD
    yield [UNKNOWN, WRONG], BAD
    yield [WRONG, UNKNOWN], BAD
    yield [NUMBER, UNKNOWN], UNSUPPORTED
    yield [UNKNOWN], UNSUPPORTED
    yield [("number", "s", "")], BAD
    yield [("number", "s", "x")], BAD
    if voice:
        yield [NUMBER, TEXT], UNSUPPORTED
        yield [NUMBER, TEXT, TEXT], BAD
        yield [("number", "s", "0" * 81)], BAD
        yield [NUMBER], "OK"
        return
    yield [NUMBER], BAD
    yield [NUMBER, EMPTY], BAD
    yield [NUMBER, EMPTY, EMPTY_BYTES], BAD
    yield [NUMBER, EMPTY, BYTES], UNSUPPORTED
    yield [NUMBER, BYTES], UNSUPPORTED
    yield [NUMBER, TEXT, BYTES], BAD
    yield [NUMBER, TEXT, TEXT], BAD
    yield [NUMBER, UNKNOWN, ("text", "u", 1)], BAD
    yield [NUMBER, TEXT, UNKNOWN], UNSUPPORTED
    yield [NUMBER, EMPTY, validity(2)], BAD
    yield [NUMBER, TEXT, validity(2)], UNSUPPORTED
    yield [NUMBER, TEXT, validity(1, "i")], BAD
    yield [NUMBER, TEXT, validity(0)], BAD
    yield [NUMBER, TEXT, validity(1, value=0)], BAD
    yield [NUMBER, TEXT, validity(1, value=635041)], BAD
    yield [NUMBER, TEXT, validity(1), validity(1)], BAD
    yield [NUMBER, TEXT, ("delivery-report-request", "u", 1)], BAD
    yield [NUMBER, TEXT, ("data", "s", "")], BAD
    yield [NUMBER, ("text", "s", "x" * (255 * 153 + 1)), validity(2)], BAD
    yield [("number", "s", "x"), EMPTY, BYTES], BAD
    yield [("number", "s", "1" * 21), TEXT], BAD
    yield [NUMBER, TEXT, EMPTY_BYTES, validity(1, value=635040),
           ("delivery-report-request", "b", True)], "OK"


def wire(rows):
    # A dict or dbus.Dictionary cannot represent a repeated key.
    builder = GLib.VariantBuilder.new(GLib.VariantType.new("a{sv}"))
    for name, signature, value in rows:
        builder.add_value(V.new_dict_entry(V("s", name), V("v", V(signature, value))))
    fields = builder.end()
    assert fields.n_children() == len(rows)
    return V.new_tuple(fields)


def probe(f, modem, python, wrapped):
    assert f.address == "unix:path=" + str(f.socket)
    assert f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
    conn = Gio.DBusConnection.new_for_address_sync(f.address, flags, None, None)
    destination = str(f.bus.get_name_owner(MM))
    calls = Gio.DBusCallFlags.NO_AUTO_START
    results = []
    try:
        if python or wrapped:
            result = conn.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus",
                                    "org.freedesktop.DBus", "RequestName", V("(su)", (OF, 4)),
                                    GLib.VariantType.new("(u)"), calls, 3000, None)
            assert result.unpack() == (1,)
        if wrapped:
            generation = int(snapshot(f)[0][modem][2])
            assert generation > 0
        for voice in (False, True):
            iface, method, listing, child = ((VOICE, "CreateCall", "ListCalls", CALL) if voice
                                              else (MSG, "Create", "List", SMS))
            for index, (rows, expected) in enumerate(requests(voice)):
                params = wire(rows)
                route = modem, iface, method
                if wrapped:
                    route = MROOT, EXT, "Invoke"
                    # Keep the dictionary as a variant through the envelope.
                    params = V("(otosav)", (modem, generation, modem, method,
                                               [params.get_child_value(0)]))
                response = GLib.VariantType.new("(av)" if wrapped else "(o)")
                try:
                    value, = conn.call_sync(destination, *route, params, response,
                                            calls, 5000, None).unpack()
                except GLib.Error as error:
                    remote = Gio.DBusError.get_remote_error(error)
                    assert remote and remote.startswith(CORE), (method, index, remote)
                    actual = remote[len(CORE):]
                else:
                    path, = value if wrapped else [value]
                    actual = "OK"
                assert actual == expected, (method, index, python, wrapped, expected, actual)
                if actual == "OK":
                    assert f.mm(modem, iface, listing) == [path]
                    assert f.get(path, child, "Number") == "00000001"
                    assert f.get(path, child, "State") == 0
                    if not voice:
                        assert f.get(path, child, "Storage") == 0
                        assert f.get(path, child, "Validity") == (1, 635040)
                        assert f.get(path, child, "DeliveryReportRequest")
                else:
                    assert not f.mm(modem, iface, listing)
                results.append((method, index, actual))
        assert f.bus.get_name_owner(MM) == destination
        return results
    finally:
        conn.close_sync(None)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    opts = arguments(argparse.ArgumentParser()).parse_args()
    opts.program = PROGRAM
    src = reference(opts)
    counts = Counter()
    for wrapped in (False, True):
        for modem in (M1, M2):
            with fixture(start=False) as f, provider(f, opts, legacy=not wrapped):
                expected = probe(f, modem, True, wrapped)
                activity = stats(f)
                assert not any(activity.get(k, 0) for k in ("Start", "Send", "disallowed"))
            with pair() as (f, peer, _):
                actual = probe(f, modem, False, wrapped)
                assert expected == actual
                assert len(snapshot(f)[1]) == 2
                assert not peer.markers()
                peer.quiet()
            counts.update(row[2] for row in actual)
    print(json.dumps(dict(program=sha(PROGRAM), reference=src.evidence()["daemon"],
                          qemu=bool(SYSROOT), slots=2, result="OFFLINE_PASS",
                          exact=sum(counts.values()), direct=sum(counts.values())//2,
                          authority=sum(counts.values())//2, responses=counts, commands=0,
                          physical="NOT_RUN"), sort_keys=True))
