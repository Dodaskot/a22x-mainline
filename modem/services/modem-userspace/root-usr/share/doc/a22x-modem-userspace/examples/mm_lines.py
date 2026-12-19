# SPDX-License-Identifier: GPL-2.0-or-later
"""Read-only as a command. An application can call dial/send after an explicit user action."""
from dataclasses import dataclass
import argparse

from gi.repository import Gio, GLib

V = GLib.Variant
DB = 'org.freedesktop.DBus'
OM, PROPERTIES = DB + '.ObjectManager', DB + '.Properties'
MM = 'org.freedesktop.ModemManager1'
ROOT = '/org/freedesktop/ModemManager1'
MODEM, SIM = MM + '.Modem', MM + '.Sim'
VOICE, MESSAGES = MODEM + '.Voice', MODEM + '.Messaging'
CALL, SMS = MM + '.Call', MM + '.Sms'


class LineChanged(RuntimeError):
    """Stop the operation. Refresh discovery and require an explicit new choice."""


@dataclass(frozen=True)
class Line:
    modem: str
    sim: str
    interfaces: frozenset


class Lines:
    """One MM owner and one GLib main context. Never auto-activate or retry a service."""
    def __init__(self, bus, incoming=None, invalidated=None):
        self.bus = bus
        self.owner = self.name_owner()
        self.incoming, self.invalidated = incoming, invalidated
        self.routes, self.pending, self.seen = {}, {}, set()
        self.watches = []
        self.closed = False
        for sender, iface, member, arg in (
                (DB, DB, 'NameOwnerChanged', MM), (self.owner, OM, 'InterfacesRemoved', None),
                (self.owner, OM, 'InterfacesAdded', None), (self.owner, PROPERTIES, 'PropertiesChanged', None),
                (self.owner, VOICE, None, None), (self.owner, MESSAGES, None, None)):
            watch = bus.signal_subscribe(sender, iface, member, None, arg, Gio.DBusSignalFlags.NONE, self.event)
            self.watches.append(watch)

    def close(self):
        for watch in self.watches:
            self.bus.signal_unsubscribe(watch)
        self.watches.clear()
        self.routes.clear()
        self.pending.clear()
        self.seen.clear()
        self.closed = True

    def name_owner(self):
        return self.bus.call_sync(DB, '/org/freedesktop/DBus', DB, 'GetNameOwner', V('(s)', (MM,)),
                                  GLib.VariantType.new('(s)'), Gio.DBusCallFlags.NO_AUTO_START, 3000, None).unpack()[0]

    def request(self, path, iface, method, args=None, *, timeout=5000):
        if self.closed or self.name_owner() != self.owner:
            raise LineChanged('The service owner changed')
        return self.bus.call_sync(self.owner, path, iface, method, args, None,
                                  Gio.DBusCallFlags.NO_AUTO_START, timeout, None).unpack()

    def get(self, path, iface, prop):
        return self.request(path, PROPERTIES, 'Get', V('(ss)', (iface, prop)))[0]

    def scan(self):
        objects, = self.request(ROOT, OM, 'GetManagedObjects')
        fresh = {}
        for path, data in objects.items():
            modem = data.get(MODEM, {})
            sim = modem.get('Sim', '/')
            if sim == '/' or modem.get('State') in (-1, 2) or modem.get('UnlockRequired') not in (1, 3, 5):
                continue
            if not self.get(sim, SIM, 'Active') or self.get(path, MODEM, 'Sim') != sim:
                continue
            line = Line(path, sim, frozenset(data))
            fresh[path] = self.routes[path] if self.routes.get(path) == line else line
        self.pending = {path: item for path, item in self.pending.items()
                        if fresh.get(item[0].modem) is item[0]}
        self.routes = fresh
        return tuple(fresh.values())

    def check(self, line, iface):
        if (self.routes.get(line.modem) is not line or iface not in line.interfaces or
                self.get(line.modem, MODEM, 'Sim') != line.sim or
                self.get(line.modem, MODEM, 'State') in (-1, 2) or
                self.get(line.modem, MODEM, 'UnlockRequired') not in (1, 3, 5) or
                not self.get(line.sim, SIM, 'Active')):
            raise LineChanged('The selected service or SIM is unavailable')

    def draft(self, line, iface, method, fields, children):
        self.check(line, iface)
        obj, = self.request(line.modem, iface, method, V('(a{sv})', (fields,)))
        self.check(line, iface)
        if obj not in self.get(line.modem, iface, children):
            raise LineChanged('Cannot confirm draft ownership')
        return obj

    def dial(self, line, number):
        obj = self.draft(line, VOICE, 'CreateCall', {'number': V('s', number)}, 'Calls')
        self.request(obj, CALL, 'Start', timeout=120000)
        return obj

    def send(self, line, number, text):
        obj = self.draft(line, MESSAGES, 'Create', {'number': V('s', number), 'text': V('s', text)}, 'Messages')
        self.request(obj, SMS, 'Send', timeout=120000)
        return obj

    def deliver(self, child):
        line, kind = self.pending[child]
        iface, prop = (VOICE, 'Calls') if kind == CALL else (MESSAGES, 'Messages')
        self.check(line, iface)
        if child not in self.get(line.modem, iface, prop):
            self.pending.pop(child)
            return
        state = self.get(child, kind, 'State')
        if kind == CALL:
            if self.get(child, CALL, 'Direction') != 1 or state == 7:
                self.pending.pop(child)
                return
            if state not in (3, 6):  # ringing in, waiting
                return
        elif state != 3:  # Added(true) can precede the last segment
            return
        self.pending.pop(child)
        self.seen.add(child)
        if self.incoming:
            self.incoming(line, kind, child)

    def invalidate(self, modem):
        self.routes.pop(modem, None)
        self.pending = {path: item for path, item in self.pending.items() if item[0].modem != modem}
        if self.invalidated:
            self.invalidated(modem)

    def event(self, bus, sender, path, iface, signal, args, *_):
        if self.closed:
            return
        if iface == DB and sender == DB and signal == 'NameOwnerChanged':
            name, old, new = args.unpack()
            if name == MM and old != new:
                self.close()
                if self.invalidated:
                    self.invalidated(None)
            return
        if sender != self.owner:
            return
        try:
            if iface == OM:
                target, interfaces = args.unpack()
                if MODEM in interfaces:
                    self.invalidate(target)
                elif SIM in interfaces:
                    for line in tuple(self.routes.values()):
                        if target == line.sim:
                            self.invalidate(line.modem)
                return
            if iface == PROPERTIES:
                kind, changed, lost = args.unpack()
                fields = set(changed).union(lost)
                if kind == MODEM and (fields & {'Sim', 'UnlockRequired'} or
                                      'State' in lost or changed.get('State') in (-1, 2)):
                    self.invalidate(path)
                elif kind == SIM and 'Active' in fields:
                    for line in tuple(self.routes.values()):
                        if line.sim == path:
                            self.invalidate(line.modem)
                elif path in self.pending and 'State' in fields:
                    self.deliver(path)
                return
            if signal in ('CallDeleted', 'Deleted'):
                child, = args.unpack()
                self.pending.pop(child, None)
                self.seen.discard(child)
                return
            if path not in self.routes or not self.incoming:
                return
            if iface == VOICE and signal == 'CallAdded':
                child, = args.unpack()
                kind = CALL
            elif iface == MESSAGES and signal == 'Added':
                child, received = args.unpack()
                if not received:
                    return
                kind = SMS
            else:
                return
            if child not in self.seen:
                self.pending[child] = (self.routes[path], kind)
                self.deliver(child)
        except (GLib.Error, LineChanged):
            # A vanished object has no safe replacement. The UI can rescan.
            self.invalidate(self.pending[path][0].modem if path in self.pending else path)


def main():
    parser = argparse.ArgumentParser(description='List MM lines or observe incoming events without personal details')
    parser.add_argument('--watch', action='store_true')
    args = parser.parse_args()
    loop = GLib.MainLoop()

    def notice(line, kind, _):
        print(line.modem, 'call' if kind == CALL else 'sms', flush=True)

    def changed(_):
        print('Modems changed. Refresh discovery.', flush=True)
        loop.quit()

    client = Lines(Gio.bus_get_sync(Gio.BusType.SYSTEM, None), notice, changed)
    try:
        for line in client.scan():
            print(line.modem, line.sim, 'voice' if VOICE in line.interfaces else '-',
                  'sms' if MESSAGES in line.interfaces else '-', flush=True)
        if args.watch:
            loop.run()
    finally:
        client.close()


if __name__ == '__main__':
    main()
