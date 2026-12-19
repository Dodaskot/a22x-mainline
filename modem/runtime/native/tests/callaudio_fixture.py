"""Synthetic MM audio endpoint with method counters. No device or ambient bus."""
import os
import re
import sys
import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

MM = "org.freedesktop.ModemManager1"
ROOT = "/org/freedesktop/ModemManager1"
AUDIO = "org.a22x.CallAudio"
PROPS = "org.freedesktop.DBus.Properties"
CTL = "org.a22x.AudioFixture1"


class Control(dbus.service.Object):
    def __init__(self, address):
        self.address = address
        self.bus = dbus.bus.BusConnection(address)
        super().__init__(self.bus, ROOT)
        self.values = {"Speaker": False, "Mute": False}
        self.queue = ""
        self.log = []
        self.pending = None
        self.other = None
        assert self.bus.request_name(MM, dbus.bus.NAME_FLAG_DO_NOT_QUEUE) == 1

    def record(self, message, operation, value=""):
        self.log.append((operation, str(value), str(message.get_destination()),
                         bool(message.get_auto_start())))

    @dbus.service.method(PROPS, in_signature="s", out_signature="a{sv}", message_keyword="message")
    def GetAll(self, interface, message=None):
        assert interface == AUDIO
        self.record(message, "GetAll")
        return self.values

    @dbus.service.signal(PROPS, signature="sa{sv}as")
    def PropertiesChanged(self, interface, changed, invalid):
        pass

    def update(self, key, value):
        self.values[key] = value
        self.PropertiesChanged(AUDIO, {key: value}, [])

    def action(self, message, key, value, done):
        self.record(message, "Set" + key, "1" if value else "0")
        test, self.queue = self.queue, ""
        if test == "reject":
            self.PropertiesChanged(AUDIO, {key: value}, [])
            self.PropertiesChanged(AUDIO, {key: self.values[key]}, [])
            done(False)
        elif test == "hold":
            self.pending = done
        elif test == "replace":
            self.replace()
            done(True)
        elif test == "unchanged":
            done(True)
        else:
            assert not test
            self.update(key, bool(value))
            done(True)

    @dbus.service.method(AUDIO, in_signature="b", out_signature="b", message_keyword="message",
                         async_callbacks=("done", "error"))
    def SetSpeaker(self, value, done, error, message=None):
        self.action(message, "Speaker", value, done)

    @dbus.service.method(AUDIO, in_signature="b", out_signature="b", message_keyword="message",
                         async_callbacks=("done", "error"))
    def SetMute(self, value, done, error, message=None):
        self.action(message, "Mute", value, done)

    def replace(self):
        self.bus.release_name(MM)
        self.other = dbus.bus.BusConnection(self.address)
        assert self.other.request_name(MM, dbus.bus.NAME_FLAG_DO_NOT_QUEUE) == 1

    @dbus.service.method(CTL, in_signature="s", out_signature="a(sssb)")
    def Step(self, action):
        if action in ("reject", "unchanged", "hold", "replace"):
            self.queue = action
        elif action == "external":
            self.update("Mute", True)
        elif action == "restore":
            self.update("Mute", False)
        elif action == "unavailable":
            self.values.pop("Mute", None)
            self.PropertiesChanged(AUDIO, {}, ["Mute"])
        elif action == "bad":
            self.update("Mute", "invalid")
        elif action == "swap":
            self.replace()
        elif action == "release":
            self.pending(True)
            self.pending = None
        else:
            assert action == ""
        return self.log


def main():
    address = os.environ["DBUS_SYSTEM_BUS_ADDRESS"]
    session = os.environ["DBUS_SESSION_BUS_ADDRESS"]
    for entry in (address, session):
        assert re.fullmatch(r"unix:path=/tmp/a22x-v5-bus-[A-Za-z0-9_]{6,}/bus", entry)
    assert address != session and len(sys.argv) == 1
    DBusGMainLoop(set_as_default=True)
    service = Control(address)
    print(service.bus.get_unique_name(), flush=True)
    GLib.MainLoop().run()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    main()
