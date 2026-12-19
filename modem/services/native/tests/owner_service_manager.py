"""Minimal systemd replies on the isolated test bus. No start/stop methods."""
import argparse
from pathlib import Path

from gi.repository import Gio, GLib

from d18_provider import address, DBUS, V

SYSTEMD = "org.freedesktop.systemd1"
ROOT = "/org/freedesktop/systemd1"
UNIT = ROOT + "/unit/a22x_2dmodemd_2eservice"
STOCK = ROOT + "/unit/ModemManager_2eservice"
ALIAS = ROOT + "/unit/alias"
BUS = ROOT + "/unit/dbus_2eservice"
MANAGER = SYSTEMD + ".Manager"
PROPS = DBUS + ".Properties"


def main(args):
    bus = Gio.DBusConnection.new_for_address_sync(
        address(args.private_socket), Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
        Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
    mode = args.activation
    units = {"a22x-modemd.service": UNIT}
    props = {UNIT: {(SYSTEMD + ".Service", "MainPID"): V("u", args.pid),
                    (SYSTEMD + ".Unit", "ActiveState"): V("s", args.state)}}
    if mode != "none":
        pid, = bus.call_sync(DBUS, "/org/freedesktop/DBus", DBUS, "GetConnectionUnixProcessID",
                             V("(s)", (DBUS,)), GLib.VariantType.new("(u)"),
                             Gio.DBusCallFlags.NO_AUTO_START, 2000, None).unpack()

        def fields(load, state, path):
            return {(SYSTEMD + ".Unit", "LoadState"): V("s", load),
                    (SYSTEMD + ".Unit", "ActiveState"): V("s", state),
                    (SYSTEMD + ".Unit", "FragmentPath"): V("s", path),
                    (SYSTEMD + ".Unit", "DropInPaths"): V("as", ["/other"] if mode == "dropin" else [])}

        units["dbus.service"] = BUS
        props[BUS] = fields("loaded", "active", "/usr/lib/systemd/system/dbus.service")
        props[BUS][SYSTEMD + ".Service", "MainPID"] = V("u", pid + int(mode == "badpid"))
        props[BUS][SYSTEMD + ".Service", "Type"] = V("s", "simple" if mode == "badtype" else "notify")
        if mode != "collected":
            units["ModemManager.service"] = STOCK
            units["dbus-org.freedesktop.ModemManager1.service"] = ALIAS
            props[STOCK] = fields("masked", "active" if mode == "active" else "inactive",
                                  "/etc/systemd/system/ModemManager.service")
            props[ALIAS] = fields("loaded" if mode == "alias" else "not-found", "inactive", "")

    mm_unit = getattr(args, "mm_unit", None)
    if mm_unit:
        # A separate, already skipped writer must have no PID or queued job.
        store = ROOT + "/unit/a22x_2dsms_2dstore_2eservice"
        marker = "/run/a22x-selected/mm.inbox.native"
        old = SYSTEMD + ".Unit"
        job = (17, "/some/job") if mm_unit == "store-job" else (0, "/")
        if mm_unit != "store-missing":
            units["a22x-sms-store.service"] = store
            props[store] = {
                (old, "LoadState"): V("s", "masked" if mm_unit == "store-load" else "loaded"),
                (old, "FragmentPath"): V("s", "/run/systemd/system/a22x-sms-store.service"),
                (old, "DropInPaths"): V("as", ["/other"] if mm_unit == "store-drop" else []),
                (old, "ActiveState"): V("s", "active" if mm_unit == "store-active" else "inactive"),
                (old, "SubState"): V("s", "running" if mm_unit == "store-running" else "dead"),
                (old, "Job"): V("(uo)", job),
                (old, "ConditionResult"): V("b", mm_unit == "store-result"),
                (old, "Conditions"): V("a(sbbsi)", [("ConditionPathExists",
                    mm_unit == "store-trigger", mm_unit != "store-positive",
                    "/other" if mm_unit == "store-other" else marker,
                    0 if mm_unit == "store-untested" else -1)]),
                (SYSTEMD + ".Service", "MainPID"): V("u", int(mm_unit == "store-pid")),
                (SYSTEMD + ".Service", "ControlPID"): V("u", int(mm_unit == "store-control")),
            }
        unit = "/run/systemd/system/a22x-modemd.service"
        drop = unit + ".d/00-a22x-boot-layout.conf"
        argv = ["/usr/bin/python3", "-IB", "/run/a22x/libexec/a22x-runtime.py", "mm-exec"]
        if mm_unit == "old-exec":
            argv[-1] = "start-legacy"
        props[UNIT].update({
            (SYSTEMD + ".Service", "Type"): V("s", "dbus"),
            (SYSTEMD + ".Service", "BusName"): V("s", "invalid" if mm_unit == "wrong-name"
                                                  else "org.freedesktop.ModemManager1"),
            (SYSTEMD + ".Service", "Restart"): V("s", "on-failure" if mm_unit == "retry" else "no"),
            (SYSTEMD + ".Service", "ExecStart"): V("a(sasbttttuii)",
                                                  [(argv[0], argv, False, 0, 0, 0, 0, 0, 0, 0)]),
            (SYSTEMD + ".Unit", "FragmentPath"): V("s", unit),
            (SYSTEMD + ".Unit", "LoadState"): V("s", "loaded"),
            (SYSTEMD + ".Unit", "DropInPaths"): V("as", [drop, "/other"] if mm_unit == "foreign-drop" else [drop]),
        })

    def serve(_connection, _sender, path, interface, method, values, invocation):
        if mode != "none" or mm_unit:
            message = invocation.get_message()
            if (message.get_destination() != bus.get_unique_name() or
                    not message.get_flags() & Gio.DBusMessageFlags.NO_AUTO_START):
                return invocation.return_dbus_error(DBUS + ".Error.AccessDenied", "pinned reads only")
        if path == ROOT and interface == MANAGER:
            name, = values.unpack()
            if method == "GetUnit":
                if name in units:
                    return invocation.return_value(V("(o)", (units[name],)))
                return invocation.return_dbus_error(SYSTEMD + ".NoSuchUnit", "inactive")
            if method == "GetUnitFileState" and name == "ModemManager.service" and mode != "none":
                return invocation.return_value(V("(s)", ("enabled" if mode == "enabled" else "masked",)))
        if path in props and interface == PROPS and method == "Get" and values.unpack() in props[path]:
            if (mm_unit == "store-pause" and path == store and values.unpack() == (old, "Conditions")
                    and (args.private_socket.parent/"var/lib/a22x-sms/confirming.v1").is_file()
                    and (args.private_socket.parent/"hold").is_file()):
                # Pause precisely after persistence and before the ACK. This
                # fixture accepts only a guarded ephemeral private bus.
                import time
                (args.private_socket.parent/"rechecking").touch(exist_ok=False)
                end=time.monotonic()+1.5
                while (args.private_socket.parent/"hold").exists() and time.monotonic()<end:
                    time.sleep(.002)
                if (args.private_socket.parent/"hold").exists():
                    return invocation.return_dbus_error(DBUS + ".Error.Failed", "test gate")
            if mm_unit and path == UNIT and values.unpack() == (SYSTEMD + ".Service", "MainPID"):
                pid, = bus.call_sync(DBUS, "/org/freedesktop/DBus", DBUS, "GetConnectionUnixProcessID",
                                     V("(s)", (_sender,)), GLib.VariantType.new("(u)"),
                                     Gio.DBusCallFlags.NO_AUTO_START, 2000, None).unpack()
                return invocation.return_value(V("(v)", (V("u", pid + int(mm_unit == "pid")),)))
            return invocation.return_value(V("(v)", (props[path][values.unpack()],)))
        invocation.return_dbus_error(DBUS + ".Error.AccessDenied", "not a service query")

    for path, interface, methods in [
            (ROOT, MANAGER, [("GetUnit", "s", "o"), ("GetUnitFileState", "s", "s")]),
            *((path, PROPS, [("Get", "ss", "v")]) for path in props)]:
        xml = f'<node><interface name="{interface}">'
        for method, inputs, output in methods:
            fields = "".join(f'<arg type="{key}" direction="in"/>' for key in inputs)
            xml += f'<method name="{method}">{fields}<arg type="{output}" direction="out"/></method>'
        info = Gio.DBusNodeInfo.new_for_xml(xml + "</interface></node>")
        assert bus.register_object(path, info.interfaces[0], serve, None, None)
    reply = bus.call_sync(DBUS, "/org/freedesktop/DBus", DBUS, "RequestName",
                          V("(su)", (SYSTEMD, 4)), GLib.VariantType.new("(u)"),
                          Gio.DBusCallFlags.NO_AUTO_START, 2000, None)
    assert reply.unpack() == (1,)
    print("READY", flush=True)
    GLib.MainLoop().run()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test assertions are required")
    parser = argparse.ArgumentParser()
    parser.add_argument("--private-socket", required=True, type=Path)
    parser.add_argument("--pid", required=True, type=int)
    parser.add_argument("--state", choices=("active", "inactive"), default="active")
    parser.add_argument("--activation", default="none", choices=(
        "none", "masked", "collected", "active", "alias", "enabled", "dropin", "badpid", "badtype"))
    parser.add_argument("--mm-unit", choices=("ok", "pid", "retry", "old-exec", "wrong-name", "foreign-drop",
        "store-missing", "store-load", "store-drop", "store-active", "store-running", "store-job",
        "store-result", "store-trigger", "store-positive", "store-other", "store-untested",
        "store-pid", "store-control", "store-pause"))
    main(parser.parse_args())
