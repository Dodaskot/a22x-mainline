"""Isolated D18 MM dictionaries, without the modem constructor or hardware.

The transport has a fixed read-only allowlist. Fixture messages are local
to the ephemeral bus. No control request reaches an actual D18 handler.
"""
import argparse
from pathlib import Path
import re
import stat
from types import SimpleNamespace

from gi.repository import Gio, GLib

from differential import frame
from reference import options, oracle, selection

CONTROL = "org.a22x.ProviderFixture"
CONTROL_XML = """
 <method name="Stats"><arg type="u" direction="out"/><arg type="u" direction="out"/>
 <arg type="u" direction="out"/><arg type="u" direction="out"/></method>
 <method name="Set"><arg type="s" direction="in"/></method>"""
PROPS_XML = """
 <method name="Get"><arg type="s" direction="in"/><arg type="s" direction="in"/>
 <arg type="v" direction="out"/></method>
 <method name="GetAll"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method>"""
DBUS = "org.freedesktop.DBus"
V = GLib.Variant
MARKER = "SYNTHETIC_PRIVATE_FIELD"


def address(path):
    if (not re.fullmatch(r"/tmp/a22x-v5-bus-[a-zA-Z0-9_]{6,}/bus", str(path))
            or path.resolve(strict=True) != path or not path.is_socket()
            or stat.S_IMODE(path.parent.stat().st_mode) != 0o700):
        raise ValueError("private socket required")
    return "unix:path=" + str(path)


class Provider:
    def __init__(self, source, socket):
        m, _ = oracle(source)
        self.m = m
        self.d = d = object.__new__(m.Modemd)
        d.present, d.persim, d._sms2, d.data2 = True, None, None, None
        d.sim2 = SimpleNamespace(objects={})
        self.counts = [0, 0, 0, 0]  # Managed, SIM.Active, bulk SIM, rejected
        self.set("both", initial=True)
        self.bus = Gio.DBusConnection.new_for_address_sync(
            address(socket), Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
            Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        for path, iface, methods in [
                (m.ROOT, m.DBUS_OM, m.OM), (m.ROOT, CONTROL, CONTROL_XML),
                (m.SIM, m.DBUS_PROPS, PROPS_XML), (m.SIM2, m.DBUS_PROPS, PROPS_XML)]:
            if not self.bus.register_object(path, m.info(iface, methods), self.call, None, None):
                raise RuntimeError("object registration failed")
        result = self.bus.call_sync(DBUS, "/org/freedesktop/DBus", DBUS, "RequestName",
                                    V("(su)", (m.I, 4)), GLib.VariantType.new("(u)"),
                                    Gio.DBusCallFlags.NO_AUTO_START, 2000, None)
        if result.unpack() != (1,):
            raise RuntimeError("MM name conflict")

    def emit(self, path, interface, name, args):
        self.bus.emit_signal(None, path, interface, name, args)

    def set(self, choice, initial=False):
        m, d = self.m, self.d
        old = d.sim2.objects
        if choice not in {"both", "locked", "absent", "slot2", "refresh", "search",
                          "stale", "foreign", "bad-plugin", "duplicate", "alias",
                          "nonboolean", "bad-state", "malformed", "none", "replug",
                          "missing", "no-card", "inactive", "ipc1"}:
            raise ValueError("unexpected test case")
        self.choice = choice
        d.present = choice not in {"slot2", "none"}
        d.sim2.objects = {}
        if choice not in {"absent", "none"}:
            data = frame()
            if choice == "locked":
                data = frame(status="PIN_REQUIRED", cs=-1, ps=-1, cs_act=-1, ps_act=-1,
                             cs_event=0, ps_event=0)
            d.sim2.objects = m.slot2_objects(m.slot2_v2(data.decode()).sample)
        modem = m.PROPS[m.MODEM][m.MM_MODEM]
        modem.update(State=V("i",8), AccessTechnologies=V("u",1 << 14),
                     SignalQuality=V("(ub)", (64, True)), Sim=V("o",m.SIM),
                     EquipmentIdentifier=V("s",MARKER), OwnNumbers=V("as",[MARKER]))
        m.PROPS[m.MODEM][m.MM_3GPP].update(
            RegistrationState=V("u",1), Imei=V("s",MARKER), OperatorName=V("s","Synthetic"))
        m.PROPS[m.SIM][m.MM_SIM].update(
            SimIdentifier=V("s",MARKER), Imsi=V("s",MARKER), Active=V("b",True))
        if d.sim2.objects:
            card = d.sim2.objects[m.SIM2][m.MM_SIM]
            md = d.sim2.objects[m.MODEM2][m.MM_MODEM]
            if choice == "foreign":
                md.update(DeviceIdentifier=V("s","independent-usb"),Plugin=V("s","usb"))
            elif choice == "bad-plugin":
                md.update(Plugin=V("s","other-driver"))
            elif choice == "ipc1":
                md.update(Plugin=V("s","a22x-ipc1"))
            elif choice == "duplicate":
                md.update(DeviceIdentifier=V("s","a22x-modem"),Plugin=V("s","a22x"))
            elif choice == "alias":
                md.update(Sim=V("o",m.SIM))
            elif choice == "nonboolean":
                card["Active"] = V("u",1)
            elif choice == "bad-state":
                md["State"] = V("u",8)
            elif choice == "no-card":
                md.update(Sim=V("o","/"),State=V("i",2))
            elif choice == "inactive":
                card["Active"] = V("b",False)
        if choice == "refresh":
            modem["SignalQuality"] = V("(ub)",(81,True))
        elif choice == "stale":
            modem["SignalQuality"] = V("(ub)",(81,False))
        elif choice == "malformed":
            modem["SignalQuality"] = V("(ub)",(101,True))
        elif choice == "search":
            modem.update(State=V("i",7),AccessTechnologies=V("u",0))
            m.PROPS[m.MODEM][m.MM_3GPP]["RegistrationState"] = V("u",2)
        if initial:
            return
        if old and (not d.sim2.objects or choice == "replug"):
            self.emit(m.ROOT,m.DBUS_OM,"InterfacesRemoved",V("(oas)",(m.MODEM2,list(old[m.MODEM2]))))
        if d.sim2.objects and (not old or choice == "replug"):
            self.emit(m.ROOT,m.DBUS_OM,"InterfacesAdded",
                      V("(oa{sa{sv}})",(m.MODEM2,d.sim2.objects[m.MODEM2])))
        # Invalidation deliberately forces a fresh read of a coherent view.
        self.emit(m.MODEM,m.DBUS_PROPS,"PropertiesChanged",V("(sa{sv}as)",(m.MM_MODEM,{},["State"])))

    def call(self, bus, sender, path, iface, method, args, invocation):
        m, d = self.m, self.d
        if iface == CONTROL:
            if method == "Stats":
                invocation.return_value(V("(uuuu)",tuple(self.counts)))
                return
            if method == "Set":
                self.set(args.unpack()[0])
                invocation.return_value(None)
                return
        if iface == m.DBUS_OM and method == "GetManagedObjects":
            self.counts[0] += 1
            invocation.return_value(V("(a{oa{sa{sv}}})",(d.managed(),)))
            return
        if iface == m.DBUS_PROPS:
            parts = args.unpack()
            cards = m.PROPS if path == m.SIM else d.sim2.objects
            if (self.choice != "missing" or path != m.SIM2) and path in cards:
                props = cards[path][m.MM_SIM]
                if method == "Get" and parts == (m.MM_SIM, "Active"):
                    self.counts[1] += 1
                    invocation.return_value(V("(v)",(props["Active"],)))
                    return
                if method == "GetAll" and parts == (m.MM_SIM,):
                    self.counts[2] += 1
                    invocation.return_value(V("(a{sv})",(props,)))
                    return
        self.counts[3] += 1
        invocation.return_dbus_error("org.freedesktop.DBus.Error.UnknownObject", MARKER)


if __name__ == "__main__":
    parser = options(argparse.ArgumentParser())
    parser.add_argument("--private-socket", type=Path, required=True)
    args = parser.parse_args()
    provider = Provider(selection(args), args.private_socket)
    print("READY",flush=True)
    GLib.MainLoop().run()
