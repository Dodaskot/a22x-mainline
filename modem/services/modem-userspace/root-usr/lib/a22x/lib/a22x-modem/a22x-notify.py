#!/usr/bin/env python3
"""Deliver a best-effort notification to the active local desktop on the phone."""
import os
from pathlib import Path
import pwd
import stat
import subprocess
import sys

from gi.repository import Gio, GLib


LOGIN = 'org.freedesktop.login1'
PROPERTIES = 'org.freedesktop.DBus.Properties'
STYLES = {
    'modem': ('network-cellular-offline-symbolic', 20000),
    'cell-broadcast': ('dialog-warning-symbolic', 0),
}


def active_target(bus):
    def query(path, interface, method, parameters, reply):
        return bus.call_sync(LOGIN, path, interface, method, parameters, GLib.VariantType.new(reply),
                             Gio.DBusCallFlags.NO_AUTO_START, 1000, None).unpack()[0]

    def prop(path, interface, name):
        return query(path, PROPERTIES, 'Get', GLib.Variant('(ss)', (interface, name)), '(v)')

    try:
        seat = query('/org/freedesktop/login1', LOGIN + '.Manager', 'GetSeat',
                     GLib.Variant('(s)', ('seat0',)), '(o)')
        session_id, path = prop(seat, LOGIN + '.Seat', 'ActiveSession')
        if not session_id or path == '/':
            return None
        fields = query(path, PROPERTIES, 'GetAll', GLib.Variant('(s)', (LOGIN + '.Session',)), '(a{sv})')
        if (fields['Id'] != session_id or fields['Seat'][0] != 'seat0' or not fields['Active'] or fields['Remote']
                or fields['Class'] not in ('user', 'user-early', 'user-light', 'user-early-light')
                or fields['Type'] not in ('wayland', 'x11', 'mir')):
            return None
        uid, user = fields['User']
        if not uid:
            return None
        runtime = prop(user, LOGIN + '.User', 'RuntimePath')
        return (session_id, uid, runtime) if os.path.isabs(runtime) else None
    except (GLib.Error, KeyError, TypeError, ValueError):
        return None


def deliver(system_bus, expected_session, title, text, icon, timeout):
    """Run as the desktop UID, and recheck logind after the credential change."""
    target = active_target(system_bus)
    if not target or target[:2] != (expected_session, os.geteuid()):
        return False
    _, uid, runtime = target
    path = Path(runtime) / 'bus'
    try:
        directory, endpoint = path.parent.lstat(), path.lstat()
        if (not stat.S_ISDIR(directory.st_mode) or directory.st_uid != uid
                or not stat.S_ISSOCK(endpoint.st_mode) or endpoint.st_uid != uid):
            return False
        flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
        address = 'unix:path=' + Gio.dbus_address_escape_value(str(path))
        desktop = Gio.DBusConnection.new_for_address_sync(address, flags, None, None)
        try:
            if active_target(system_bus) != target:
                return False
            args = GLib.Variant('(susssasa{sv}i)', ('A22x', 0, icon, title, text, [],
                                {'urgency': GLib.Variant('y', 2)}, timeout))
            desktop.call_sync('org.freedesktop.Notifications', '/org/freedesktop/Notifications',
                              'org.freedesktop.Notifications', 'Notify', args, GLib.VariantType.new('(u)'),
                              Gio.DBusCallFlags.NONE, 5000, None)
        finally:
            desktop.close_sync(None)
        return True
    except (GLib.Error, OSError):
        return False


def send(system_bus, kind, title, text):
    target = active_target(system_bus)
    if not target:
        return False
    session_id, uid, _ = target
    if os.geteuid() == uid:
        return deliver(system_bus, session_id, title, text, *STYLES[kind])
    if os.geteuid() != 0:
        return False
    # Launch a clean interpreter with the selected user's numeric credentials.
    # No root system-bus connection or service environment enters the child.
    gid = pwd.getpwuid(uid).pw_gid
    # The installer may keep its scripts root-readable. Pass just this public
    # helper as the child's script input, without opening the installation tree.
    with open(__file__, 'rb') as program:
        result = subprocess.run([sys.executable, '-I', '-', '--deliver', session_id, kind, title, text],
                                stdin=program, user=uid, group=gid, extra_groups=(), close_fds=True,
                                env={'PATH': os.defpath}, timeout=7, check=False)
    return result.returncode == 0


def main(args):
    try:
        bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
        if len(args) == 3 and args[0] in STYLES:
            return send(bus, *args)
        if len(args) == 5 and args[0] == '--deliver' and args[2] in STYLES and os.geteuid() != 0:
            return deliver(bus, args[1], args[3], args[4], *STYLES[args[2]])
    except (GLib.Error, KeyError, OSError, subprocess.SubprocessError):
        pass
    return False


if __name__ == '__main__':
    sys.exit(0 if main(sys.argv[1:]) else 1)
