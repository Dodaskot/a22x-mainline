"""Independent, read-only empty-slot provider. No SIM objects or transport.

The real MM fixture withdraws an absent modem entirely. This separate
boundary exercises the legacy Sim="/" contract on both unmodified adapters.
"""
from collections import Counter
import json
import os
from pathlib import Path
import sys

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

from d18_provider import address
from ofono_owner import AUTHORITY, ERR, bridge, names, owner_args, properties, refused, wait
from owner_diff import legacy
from private_fixture import MM, MODEM, MROOT, OF, fixture, launch, stop
from reference import Source


class Inventory(dbus.service.Object):
    @dbus.service.method("org.freedesktop.DBus.ObjectManager", out_signature="a{oa{sa{sv}}}")
    def GetManagedObjects(self):
        slots = [(42, "a22x-modem", "a22x"), (17, "a22x-slot2", "a22x-observer")]
        return {
            f"{MROOT}/Modem/{index}": {MODEM: dict(
                DeviceIdentifier=identity, Plugin=plugin, Sim=dbus.ObjectPath("/"),
                State=dbus.Int32(-1), PowerState=dbus.UInt32(0), CurrentCapabilities=dbus.UInt32(0))}
            for index, identity, plugin in slots
        }

    @dbus.service.method(AUTHORITY, out_signature="ua{o(outu)}a{o(utb)}")
    def GetSnapshot(self):
        return 1, {}, {}


def serve(path):
    endpoint = address(path)
    assert os.environ["DBUS_SYSTEM_BUS_ADDRESS"] == os.environ["DBUS_SESSION_BUS_ADDRESS"] == endpoint
    DBusGMainLoop(set_as_default=True)
    bus = dbus.bus.BusConnection(endpoint)
    assert bus.request_name(MM, dbus.bus.NAME_FLAG_DO_NOT_QUEUE) == 1
    inventory = Inventory(bus, MROOT)
    print("READY", flush=True)
    GLib.MainLoop().run()
    inventory.remove_from_connection()


def unbound(owner):
    with fixture(start=False) as f:
        proc, state = launch([sys.executable, "-B", __file__, str(f.socket)], f.environment)
        try:
            assert state == "READY"
            args = owner_args(f, owner)
            assert int(args[-3]) == proc.pid
            results = []
            for implementation in (legacy(f, Source()), bridge(f, args)):
                with implementation:
                    radios = names(f)
                    assert set(radios) == {1, 2}
                    checks = Counter()
                    for path in radios.values():
                        assert properties(f, path, "SimManager") == {"Present": False}
                        for method, kind, signature in (
                                ("EnterPin", "pin", "ss"), ("ResetPin", "puk", "sss"),
                                ("ChangePin", "pin", "sss"), ("LockPin", "pin", "ss"),
                                ("UnlockPin", "pin", "ss")):
                            for label in (kind, "unsupported"):
                                refused(f, ERR + "NotImplemented", path, "SimManager", method,
                                        signature, label, *([""] * (len(signature) - 1)))
                                checks[method] += 1
                    assert names(f) == radios
                    results.append(dict(checks))
                wait(lambda: not f.bus.name_has_owner(OF))
            assert results[0] == results[1]
            trace = json.loads((f.socket.parent / "trace.json").read_text())
            focus = {677: 10, 686: 4, 692: 4, 698: 4, 704: 4, 710: 4}
            assert all(trace["calls"][str(k)] == v for k, v in focus.items())
            lines = {n for k in focus for n in range(k, k + 5)}
            return dict(transport=False, grants=0, slots=2, result="NotImplemented",
                        per_adapter=results[0], calls=focus,
                        observed=sorted(lines.intersection(trace["lines"])))
        finally:
            stop(proc)


if __name__ == "__main__":
    if not __debug__ or os.getuid() == 0 or len(sys.argv) != 2:
        raise SystemExit(2)
    serve(Path(sys.argv[1]))
