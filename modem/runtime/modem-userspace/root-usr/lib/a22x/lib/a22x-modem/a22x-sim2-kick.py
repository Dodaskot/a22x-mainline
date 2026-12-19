#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""One SIM2 startup check. No dependency on a second ModemManager or mmcli."""
import os
from pathlib import Path
import subprocess
import sys
import time

NAME = "org.freedesktop.ModemManager1"
OBJECT = "/org/freedesktop/ModemManager1/Modem/"
UNIT = "a22x-modemd.service"
STAMP = Path("/run/a22x-sim2-kick.done")


def idle(get):
    # These are the two known facade origins in the qualified n084 contract.
    # An absent line or an unknown operation state must never trigger a restart.
    if get(OBJECT + "1", ".Modem", "AccessTechnologies") & (1 << 14):
        return False
    for lane in ("0", "1"):
        path = OBJECT + lane
        if get(path, ".Modem.Modem3gpp.Ussd", "State") != 1:
            return False
        messages = get(path, ".Modem.Messaging", "Messages")
        if len(messages) > 32:
            return False
        for message in messages:
            if get(message, ".Sms", "State") not in (1, 3, 5):
                return False
    return all(get(OBJECT + lane, ".Modem.Voice", "Calls") == [] for lane in ("0", "1"))


def probe():
    from gi.repository import Gio, GLib
    bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
    deadline = time.monotonic() + 5

    def call(peer, path, iface, method, params, reply):
        if time.monotonic() > deadline:
            raise TimeoutError
        return bus.call_sync(peer, path, iface, method, params, GLib.VariantType.new(reply),
                             Gio.DBusCallFlags.NO_AUTO_START, 800, None).unpack()[0]

    def dbus(method, name, reply):
        return call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                    method, GLib.Variant("(s)", (name,)), reply)

    owner = dbus("GetNameOwner", NAME, "(s)")
    pid = dbus("GetConnectionUnixProcessID", owner, "(u)")

    def get(path, suffix, prop):
        return call(owner, path, "org.freedesktop.DBus.Properties", "Get",
                    GLib.Variant("(ss)", (NAME + suffix, prop)), "(v)")

    def same_owner():
        info = subprocess.run(["/usr/bin/systemctl", "show", UNIT, "-p", "MainPID", "--value"],
                              capture_output=True, timeout=2, check=True)
        return (int(info.stdout.strip()) == pid > 0 and
                dbus("GetNameOwner", NAME, "(s)") == owner)

    if not same_owner() or not idle(get):
        return False
    # Match the current PID only. Do not copy the journal, calls or SMS bodies.
    history = subprocess.run(["/usr/bin/journalctl", "-q", "--no-pager", "-b",
                              "_SYSTEMD_UNIT=" + UNIT, "_PID=" + str(pid),
                              "--grep=SIM2 control profile-submitted", "-n", "1"],
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=2)
    if history.returncode != 1 or history.stdout or history.stderr:
        return False
    return same_owner() and idle(get)


def main():
    if STAMP.exists() or not probe():
        return
    if os.environ.get("A22X_KICK_DRY") == "1":
        print("SIM2 startup recovery eligible (dry run)")
        return
    # Consume the attempt before handing it to PID 1, even on timeout.
    with STAMP.open("x"):
        pass
    subprocess.run(["/usr/bin/systemctl", "--no-block", "try-restart", UNIT],
                   stdin=subprocess.DEVNULL, timeout=3, check=True)
    print("SIM2 startup recovery requested once")


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        # Never retry uncertain operations. The next boot gets its own stamp.
        sys.exit("SIM2 check stopped: " + type(exc).__name__)
