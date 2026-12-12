"""Private ModemManager bus service and observer of the real Calls UI bus."""
import sys
import time
from pathlib import Path

from gi.repository import Gio, GLib


MM = "org.freedesktop.ModemManager1"
ROOT = "/org/freedesktop/ModemManager1"
MODEM = ROOT + "/Modem/0"
BASE = MM + ".Modem"
VOICE = BASE + ".Voice"
CALL = MM + ".Call"
CONTROL = "org.example.CallsFixture"
OBJECTS = "org.freedesktop.DBus.ObjectManager"
PROPERTIES = "org.freedesktop.DBus.Properties"
APP = "org.gnome.Calls"
APP_ROOT = "/org/gnome/Calls"
STALE = ROOT + "/Call/42"
V = GLib.Variant
system = Gio.bus_get_sync(Gio.BusType.SYSTEM)
session = Gio.bus_get_sync(Gio.BusType.SESSION)


def invoke(bus, destination, path, interface, method, params=None):
    value = bus.call_sync(destination, path, interface, method, params, None,
                          Gio.DBusCallFlags.NONE, 3000, None)
    return value.unpack()


def register(path, interface, properties, methods="", handler=None):
    xml = "".join(
        f'<property name="{key}" type="{val.get_type_string()}" access="read"/>'
        for key, val in properties.items()
    )
    node = Gio.DBusNodeInfo.new_for_xml(f'<node><interface name="{interface}">{xml}{methods}</interface></node>')
    return system.register_object(path, node.interfaces[0], handler,
                                  lambda bus, sender, obj, iface, key: properties[key], None)


def serve(scenario):
    paths = [STALE] if scenario == "stale" else []
    calls = {}
    registrations = {}
    pending_deletes = {}
    hangups = []
    voice = {"Calls": V("ao", paths)}
    modem = {
        BASE: {"Manufacturer": V("s", "Fixture"), "Model": V("s", "Modem"),
               "Device": V("s", "fixture"), "Sim": V("o", "/"),
               "State": V("i", 8), "OwnNumbers": V("as", [])},
        BASE + ".Modem3gpp": {"Imei": V("s", "")},
        VOICE: voice,
    }

    def watch(bus, message, incoming, data):
        if incoming and message.get_path() == STALE and message.get_member() == "GetAll":
            print("stale-query", flush=True)
        return message

    def objects(bus, sender, path, interface, name, args, reply):
        reply.return_value(V("(a{oa{sa{sv}}})", ({MODEM: modem},)))

    def voice_method(bus, sender, path, interface, name, args, reply):
        if name == "CallWaitingQuery":
            reply.return_value(V("(b)", (False,)))
        elif name == "DeleteCall":
            pending_deletes[args.unpack()[0]] = reply

    def hangup(bus, sender, path, interface, name, args, reply):
        hangups.append(path)
        reply.return_value(V("()", ()))

    def changed(path, member):
        voice["Calls"] = V("ao", paths)
        system.emit_signal(None, MODEM, PROPERTIES, "PropertiesChanged",
                           V("(sa{sv}as)", (VOICE, voice, [])))
        system.emit_signal(None, MODEM, VOICE, member, V("(o)", (path,)))

    def control(bus, sender, obj, interface, name, args, reply):
        if name == "Status":
            reply.return_value(V("(aoao)", (list(pending_deletes), hangups)))
            return
        if name == "Add":
            path, state, direction = args.unpack()
            props = {"State": V("i", state), "StateReason": V("i", 2 if direction == 1 else 1),
                     "Direction": V("i", direction), "Number": V("s", "")}
            calls[path] = props
            registrations[path] = register(path, CALL, props, '<method name="Hangup"/>', hangup)
            if STALE in paths:
                paths.remove(STALE)
            paths.append(path)
            changed(path, "CallAdded")
        elif name == "End":
            path, = args.unpack()
            previous = calls[path]["State"].unpack()
            update = {"State": V("i", 7), "StateReason": V("i", 4)}
            calls[path].update(update)
            system.emit_signal(None, path, PROPERTIES, "PropertiesChanged", V("(sa{sv}as)", (CALL, update, [])))
            system.emit_signal(None, path, CALL, "StateChanged", V("(iiu)", (previous, 7, 4)))
        elif name == "Clear":
            for path in list(paths):
                paths.remove(path)
                changed(path, "CallDeleted")
                system.unregister_object(registrations.pop(path))
                del calls[path]
                if path in pending_deletes:
                    pending_deletes.pop(path).return_value(V("()", ()))
        reply.return_value(V("()", ()))

    system.add_filter(watch, None)
    register(ROOT, OBJECTS, {}, '<method name="GetManagedObjects"><arg direction="out" type="a{oa{sa{sv}}}"/></method>', objects)
    for iface, props in modem.items():
        methods = ""
        handler = None
        if iface == VOICE:
            methods = ('<method name="CallWaitingQuery"><arg direction="out" type="b"/></method>'
                       '<method name="DeleteCall"><arg direction="in" type="o"/></method>')
            handler = voice_method
        register(MODEM, iface, props, methods, handler)
    methods = ('<method name="Add"><arg direction="in" type="o"/><arg direction="in" type="i"/>'
               '<arg direction="in" type="i"/></method><method name="End"><arg direction="in" type="o"/>'
               '</method><method name="Clear"/><method name="Status"><arg direction="out" type="ao"/>'
               '<arg direction="out" type="ao"/></method>')
    register(ROOT, CONTROL, {}, methods, control)
    name = invoke(system, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                  "RequestName", V("(su)", (MM, 0)))
    if name != (1,):
        raise RuntimeError("The fixture could not own its private ModemManager name")
    print("ready", flush=True)
    GLib.MainLoop().run()


def state():
    objs = invoke(session, APP, APP_ROOT, OBJECTS, "GetManagedObjects")[0]
    return sorted((iface[APP + ".Call"]["State"], iface[APP + ".Call"]["Inbound"])
                  for iface in objs.values() if APP + ".Call" in iface)


def wait_for(predicate, label):
    end = time.monotonic() + 30
    while time.monotonic() < end:
        if predicate():
            return
        time.sleep(.08)
    raise RuntimeError(label)


def control(method, types=None, args=()):
    return invoke(system, MM, ROOT, CONTROL, method, V(types, args) if types else None)


def observe(scenario, mode, log):
    wait_for(lambda: "dial" in invoke(session, APP, APP_ROOT, "org.gtk.Actions", "List")[0],
             "The application did not export its dial action")
    if scenario == "stale":
        wait_for(lambda: "stale-query" in Path(log).read_text(), "Missing-path query not observed")
        if mode == "stock":
            wait_for(lambda: state() == [(3, False)], "Stock did not reproduce the spurious dialing call")
            print("stock: removed MM object appeared as outgoing Dialing")
            return
        # Allow the asynchronous GetAll error to reach the application.
        time.sleep(1)
        if state():
            raise RuntimeError("Missing-path call was exported")
        control("Add", "(oii)", (ROOT + "/Call/43", 3, 1))
        wait_for(lambda: state() == [(5, True)], "Valid incoming call did not reach the UI")
        control("Clear")
        wait_for(lambda: state() == [], "Removed call still exported")
        print("fixed: no stale call, valid incoming call exported and removed")
        return

    for ended, index in ((True, 10), (False, 20)):
        old = ROOT + f"/Call/{index}"
        new = ROOT + f"/Call/{index + 1}"
        control("Add", "(oii)", (old, 4, 2))
        wait_for(lambda: state() == [(1, False)], "First active call not exported")
        if ended:
            control("End", "(o)", (old,))
            wait_for(lambda: control("Status")[0] == [old], "Expected pending DeleteCall")
        control("Add", "(oii)", (new, 3, 1))
        wait_for(lambda: (5, True) in state(), "Second incoming call did not reach the UI")
        if mode == "stock" or not ended:
            wait_for(lambda: new in control("Status")[1], "Expected the explicit Hangup method on the new call")
        control("Clear")
        wait_for(lambda: state() == [], "Call cleanup failed")
    hangups = control("Status")[1]
    expected = [ROOT + "/Call/21"]
    if mode == "stock":
        expected.insert(0, ROOT + "/Call/11")
    if hangups != expected:
        raise RuntimeError("Unexpected Hangup sequence")
    print(f"{mode}: ended-first Hangup={mode == 'stock'}, active-first Hangup=True")


if __name__ == "__main__":
    if sys.argv[1] == "serve":
        serve(sys.argv[2])
    else:
        observe(*sys.argv[2:])
