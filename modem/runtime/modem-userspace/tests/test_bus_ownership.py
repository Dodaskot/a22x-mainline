"""Private D-Bus tests. No connection to the host bus or radio devices."""
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import types
import unittest

from gi.repository import Gio, GLib

LIB = Path(__file__).resolve().parents[1] / 'root-usr/lib/a22x/lib'
MM = 'org.freedesktop.ModemManager1'
OFONO = 'org.ofono'
DBUS = 'org.freedesktop.DBus'
DBUS_PATH = '/org/freedesktop/DBus'
V = GLib.Variant


def load(name):
    modem = LIB / 'a22x-modem'
    auto = LIB / 'a22x-d17-auto-v1'
    sys.path[:0] = [str(modem), str(auto / 'lib')]
    path = (auto / 'a22x-modemd.py') if name == MM else (modem / 'a22x-ofono.py')
    spec = importlib.util.spec_from_file_location('adapter', path)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def probe(name):
    if not os.environ.get('DBUS_SYSTEM_BUS_ADDRESS', '').startswith('unix:'):
        raise RuntimeError('missing test bus')
    if os.environ['DBUS_SYSTEM_BUS_ADDRESS'] != os.environ.get('A22X_OFONO_BUS'):
        raise RuntimeError('different buses')
    m = load(name)

    def verify(conn):
        owner, = conn.call_sync(DBUS, DBUS_PATH, DBUS, 'GetNameOwner', V('(s)', (name,)),
                                None, Gio.DBusCallFlags.NO_AUTO_START, 1000, None).unpack()
        if owner != conn.get_unique_name():
            raise AssertionError('I/O before ownership')
        print('owner-ready', flush=True)

    def unexpected(*args):
        raise AssertionError('test tried to access a real radio')

    if name == MM:
        m.airplane = m.RadioEvents = m.Modemd.poll = m.Modemd.sms_poll = m.Modemd.call_poll = unexpected

        def start(d, bus):
            verify(bus)
            GLib.idle_add(d.loop.quit)
        m.Modemd.start_owned = start
        m.Modemd.ims_poll = lambda d: None
        return m.Modemd().run()

    def start_ofono(adapter, bus, _name):
        verify(bus)
        GLib.idle_add(lambda: os.kill(os.getpid(), 15) or False)
    m.Adapter.start_owned = start_ofono
    return m.main()


class Ownership(unittest.TestCase):
    def setUp(self):
        self.daemon = subprocess.Popen(['dbus-daemon', '--session', '--nofork', '--print-address=1'],
                                       stdout=subprocess.PIPE, text=True)
        self.addCleanup(self.close_bus)
        self.addr = self.daemon.stdout.readline().strip()
        self.assertTrue(self.addr.startswith('unix:'))
        self.bus = Gio.DBusConnection.new_for_address_sync(
            self.addr, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
            Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        self.addCleanup(self.bus.close_sync, None)

    def close_bus(self):
        self.daemon.terminate()
        self.daemon.wait(timeout=5)
        self.daemon.stdout.close()

    def bus_call(self, method, params):
        return self.bus.call_sync(DBUS, DBUS_PATH, DBUS, method, params, None,
                                  Gio.DBusCallFlags.NO_AUTO_START, 1000, None).unpack()[0]

    def worker(self, name):
        env = dict(PATH=os.environ['PATH'], DBUS_SYSTEM_BUS_ADDRESS=self.addr,
                   DBUS_SESSION_BUS_ADDRESS=self.addr, A22X_OFONO_BUS=self.addr)
        return subprocess.run([sys.executable, '-IB', __file__, 'probe', name],
                              env=env, capture_output=True, timeout=6, text=True)

    def check_name(self, name):
        self.assertEqual(self.bus_call('RequestName', V('(su)', (name, 4))), 1)
        p = self.worker(name)
        self.assertEqual(p.returncode, 73, p.stderr)
        self.assertNotIn('Traceback', p.stderr)
        self.assertNotIn('owner-ready', p.stdout)
        self.assertEqual(self.bus_call('ListQueuedOwners', V('(s)', (name,))), [self.bus.get_unique_name()])
        self.assertEqual(self.bus_call('ReleaseName', V('(s)', (name,))), 1)
        self.assertFalse(self.bus_call('NameHasOwner', V('(s)', (name,))))
        p = self.worker(name)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertNotIn('Traceback', p.stderr)
        self.assertEqual(p.stdout.count('owner-ready'), 1)
        self.assertFalse(self.bus_call('NameHasOwner', V('(s)', (name,))))

    def test_existing_modemmanager(self):
        self.check_name(MM)

    def test_existing_ofono(self):
        self.check_name(OFONO)

    def test_ofono_old_reply_cannot_rebind_after_backend_restart(self):
        m = load(OFONO)
        sent, replies = [], []
        bus = types.SimpleNamespace(call=lambda *a: sent.append(a), call_finish=lambda _: V('(o)', ('/old',)))
        adapter = object.__new__(m.Adapter)
        adapter.conn, adapter.mm_owner, adapter.generation = bus, ':1.200', 1
        finish = lambda r, err: replies.append((r, err))
        adapter.mm('/modem', m.VOICE, 'CreateCall', None, '(o)', finish)
        self.assertEqual(sent[0][0], ':1.200')
        self.assertEqual(sent[0][6], Gio.DBusCallFlags.NO_AUTO_START)
        adapter.mm_owner, adapter.generation = ':1.201', 3
        sent[0][-1](bus, None)
        self.assertIsNone(replies[0][0])
        self.assertIsInstance(replies[0][1], GLib.Error)
        adapter.mm_owner = None
        adapter.mm('/old', m.CALL, 'Start', None, None, finish)
        self.assertEqual(len(sent), 1)
        self.assertIsInstance(replies[1][1], GLib.Error)


if __name__ == '__main__':
    if len(sys.argv) == 3 and sys.argv[1] == 'probe':
        sys.exit(probe(sys.argv[2]))
    unittest.main()
