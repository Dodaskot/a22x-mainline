#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""One-shot ExecStartPost for the selected, supervised Rust oFono owner."""
import os
from pathlib import Path
import stat
import sys
import time

NAME = "org.ofono"
DAEMON = "org.freedesktop.DBus"
ADDRESS = "unix:path=/run/dbus/system_bus_socket"
SELECTED = Path("/run/a22x-selected")
PROGRAM = SELECTED / "libexec/a22x-ofono/a22x-ofono-owner"
PREPARED = Path("/run/a22x-ofono-native/prepared.v1")
ACTIVE = Path("/var/lib/a22x-ofono-native/active.v1")


def bus_query():
    from gi.repository import Gio, GLib

    flags = Gio.DBusConnectionFlags
    connection = Gio.DBusConnection.new_for_address_sync(
        ADDRESS, flags.AUTHENTICATION_CLIENT | flags.MESSAGE_BUS_CONNECTION, None, None)
    outputs = {"NameHasOwner": "(b)", "GetNameOwner": "(s)",
               "GetConnectionUnixProcessID": "(u)", "GetConnectionUnixUser": "(u)"}

    def query(method, name):
        return connection.call_sync(
            DAEMON, "/org/freedesktop/DBus", DAEMON, method, GLib.Variant("(s)", (name,)),
            GLib.VariantType.new(outputs[method]), Gio.DBusCallFlags.NO_AUTO_START,
            1500, None).unpack()[0]

    return query


def regular(path, mode):
    info = path.lstat()
    return (stat.S_ISREG(info.st_mode) and info.st_uid == 0 and info.st_nlink == 1
            and stat.S_IMODE(info.st_mode) == mode and info.st_size > 0)


def committed():
    try:
        PREPARED.lstat()
    except FileNotFoundError:
        return regular(ACTIVE, 0o600)
    return False


def ready(pid, query, *, timeout=27):
    # The Rust service commits the active record before claiming the name.
    # Wait only for initial absence. Never wait out a different owner.
    limit = time.monotonic() + timeout
    while not query("NameHasOwner", NAME):
        if time.monotonic() >= limit:
            return False
        time.sleep(0.15)
    peer = query("GetNameOwner", NAME)
    return (peer.startswith(":") and query("GetConnectionUnixProcessID", peer) == pid
            and query("GetConnectionUnixUser", peer) == 0 and committed()
            and query("GetNameOwner", NAME) == peer)


def main(argv):
    if (len(argv) != 1 or not argv[0].isascii() or not argv[0].isdecimal()
            or argv[0].startswith("0") or len(argv[0]) > 10 or int(argv[0]) < 2
            or os.geteuid() != 0):
        return False
    for name in ("ofono.enabled", "ofono.native"):
        marker = SELECTED / name
        if not regular(marker, 0o644) or marker.read_bytes() != b"1\n":
            return False
    return regular(PROGRAM, 0o755) and ready(int(argv[0]), bus_query())


if __name__ == "__main__":
    try:
        if main(sys.argv[1:]):
            sys.exit(0)
    except Exception:
        pass
    sys.exit("A22x native oFono ownership not confirmed")
