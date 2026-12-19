"""NetworkManager's PREPARE phase on a private, initially unsettled dual-SIM modem."""
import types
import unittest
from unittest.mock import patch

import test_data_policy as sim
import test_roaming_policy as roaming


class Reply(sim.Invocation):
    def __init__(self):
        self.replies = []

    def return_value(self, value):
        self.replies.append('ok')
        super().return_value(value)

    def return_dbus_error(self, name, message):
        self.replies.append(name.split('.')[-1])
        super().return_dbus_error(name, message)


class Bus:
    """Only DBus.GetNameOwner, Properties.GetAll and Settings.Connection.GetSettings."""
    def __init__(self, m, d):
        self.m = m
        self.nm = ':1.30'
        self.device = m._NM_ROOT + '/Devices/3'
        self.active = m._NM_ROOT + '/ActiveConnection/4'
        self.path = m._NM_ROOT + '/Settings/7'
        self.uuid = '00000000-0000-0000-0000-000000000033'
        self.dev_id = d.sim2.objects[m.MODEM2][m.MM_MODEM]['DeviceIdentifier'].unpack()
        self.version = 2
        self.slot = m.NMDEV_SIM_IDS[1]
        self.prepare = 40
        self.stage = 1
        self.managed = self.auto = self.wwan = True
        self.udi = m.MODEM2
        self.home = False
        self.calls = []
        self.pending = []
        self.delay = self.edit = False

    def signal_subscribe(self, *fields):
        self.listener = fields[-1]
        return 2

    def dispatch(self, owner, path, iface, method, args, reply, flags, timeout, cancel):
        m, v = self.m, self.m.V
        self.calls.append(method)
        assert flags == m.Gio.DBusCallFlags.NO_AUTO_START and 0 < timeout <= 700
        if method == 'GetNameOwner':
            assert owner == m._NM_DBUS and args.unpack() == (m._NM,)
            return v('(s)', (self.nm,))
        assert owner == self.nm
        if method == 'GetSettings':
            assert path == self.path and iface == m._NM_SETTINGS
            if self.edit:
                self.version += 1
            con = {'uuid': v('s', self.uuid), 'type': v('s', 'gsm'), 'autoconnect': v('b', self.auto)}
            gsm = {'sim-id': v('s', self.slot), 'home-only': v('b', self.home)}
            return v('(a{sa{sv}})', ({'connection': con, 'gsm': gsm},))
        assert method == 'GetAll' and iface == m._NM_DBUS + '.Properties'
        fields = {
            (m._NM_ROOT, m._NM): {
                'Devices': v('ao', [self.device]), 'ActiveConnections': v('ao', [self.active]),
                'NetworkingEnabled': v('b', True), 'WwanEnabled': v('b', self.wwan),
                'WwanHardwareEnabled': v('b', True)},
            (self.device, m._NM + '.Device'): {
                'Udi': v('s', self.udi), 'DeviceType': v('u', 8), 'Interface': v('s', m.NMDEV_PORTS[1]),
                'ActiveConnection': v('o', self.active), 'Managed': v('b', self.managed),
                'Autoconnect': v('b', self.auto), 'State': v('u', self.prepare),
                'AvailableConnections': v('ao', [self.path])},
            (self.device, m._NM + '.Device.Modem'): {'DeviceId': v('s', self.dev_id)},
            (self.active, m._NM_ACTIVE): {
                'Devices': v('ao', [self.device]), 'State': v('u', self.stage), 'Type': v('s', 'gsm'),
                'Uuid': v('s', self.uuid), 'Connection': v('o', self.path)},
            (self.path, m._NM_SETTINGS): {'VersionId': v('t', self.version)}}
        return v('(a{sv})', (fields[path, args.unpack()[0]],))

    def call_sync(self, *args):
        return self.dispatch(*args)

    def call(self, *args):
        result = self.dispatch(*args[:-1])
        item = args[-1], result
        if self.delay:
            self.pending.append(item)
        else:
            item[0](self, result)

    def flush(self):
        self.delay = False
        while self.pending:
            callback, result = self.pending.pop(0)
            callback(self, result)

    def call_finish(self, result):
        return result

    def emit_signal(self, *unused):
        pass


class Prepare(unittest.TestCase):
    def setUp(self):
        self.context = c = roaming.RoamingPolicy()
        c.setUp()
        c.choose(1)
        self.q, self.m, self.d, self.plane = c.base, c.m, c.d, c.plane
        self.v = self.m.V
        self.q.lane(0)
        self.q.t = 29.
        self.d.present = self.d.session = self.d.blocked = False
        self.d.sim2.profile.policy_changed = lambda: None
        line = self.d.sim2.line
        line.plane = self.plane
        line.objects = self.plane.overlay(line.objects)
        line.bus = self.d.bus = self.bus = Bus(self.m, self.d)
        self.m._nm_clock = lambda: self.q.t
        self.source = patch.object(self.m.GLib, 'timeout_add_seconds', return_value=7)
        self.remover = patch.object(self.m.GLib, 'source_remove', return_value=True)
        self.source.start()
        self.remover.start()
        self.addCleanup(self.remover.stop)
        self.addCleanup(self.source.stop)

    def request(self, sender=':1.30', fields=None, method='Connect'):
        m = self.m
        inv = Reply()
        args = self.v('(a{sv})', (fields or {},)) if method == 'Connect' else self.v('(o)', ('/',))
        self.plane.call(self.bus, sender, m.MODEM2, m.MM_MODEM + '.Simple', method, args, inv)
        return inv

    def ready(self):
        self.d.present = self.d.session = True
        self.q.lane(1, switches=1)
        self.q.step(93.)

    def test_hold_once_and_use_first_activation(self):
        inv = self.request()
        self.assertEqual(inv.replies, [])
        self.d.present = True
        self.q.step(78.)
        self.q.step(89.)
        self.assertEqual(len(self.q.writes), 1)
        self.assertFalse(self.plane.connected())
        self.q.lane(1, switches=1)
        self.d.session = True
        self.q.step(90.)
        self.assertEqual(inv.replies, [])
        self.bus.delay = True
        self.q.step(93.)
        self.q.step(95.)
        self.assertEqual(self.q.commands, [])
        self.assertEqual(inv.replies, [])
        self.bus.flush()
        self.assertEqual(inv.replies, ['ok'])
        self.assertEqual(inv.value.unpack(), (self.m.BEARER2,))
        self.assertTrue(self.plane.connected())
        self.assertFalse(self.d.connected())
        self.assertEqual(len(self.q.setup), 2)
        self.assertEqual(self.bus.calls.count('GetSettings'), 2)
        self.q.step(160.)
        self.assertEqual(inv.replies, ['ok'])
        self.assertEqual(self.q.commands, [])

    def test_non_nm_and_sim1_never_wait(self):
        self.assertEqual(self.request(':1.99').replies, ['WrongState'])
        self.assertTrue(self.q.connect(0).error.endswith('.WrongState'))
        self.assertTrue(self.q.connect(1, bearer=True).error.endswith('.WrongState'))
        self.assertEqual(self.q.setup, [])

    def test_duplicate_does_not_replace_first(self):
        inv = self.request()
        self.assertEqual(inv.replies, [])
        self.assertTrue(self.request().replies)
        self.ready()
        self.assertEqual(inv.replies, ['ok'])
        self.assertEqual(len(self.q.setup), 2)

    def test_explicit_disconnect_wins_even_with_callback_in_flight(self):
        self.bus.delay = True
        inv = self.request()
        self.assertEqual(inv.replies, [])
        self.assertEqual(self.request(method='Disconnect').replies, ['ok'])
        self.bus.flush()
        self.ready()
        self.assertEqual(inv.replies, ['WrongState'])
        self.assertFalse(self.plane.connected())
        self.assertEqual(self.q.setup, [])

    def test_name_release_and_reacquire_loses_binding(self):
        inv = self.request()
        self.assertEqual(inv.replies, [])
        m = self.m
        self.bus.listener(self.bus, m._NM_DBUS, '/org/freedesktop/DBus', m._NM_DBUS, 'NameOwnerChanged',
                          self.v('(sss)', (m._NM, self.bus.nm, '')))
        self.ready()
        self.assertEqual(inv.replies, ['WrongState'])
        self.assertEqual(self.q.setup, [])

    def test_expired_on_boottime(self):
        inv = self.request()
        self.assertEqual(inv.replies, [])
        self.q.step(135.)
        self.assertEqual(inv.replies, ['WrongState'])
        self.assertEqual(self.q.setup, [])

    def test_profile_and_device_must_still_match(self):
        for name, value in (('version', 3), ('active', self.m._NM_ROOT + '/ActiveConnection/8'),
                            ('nm', ':1.34'), ('slot', self.m.NMDEV_SIM_IDS[0]), ('slot', ''),
                            ('stage', 3), ('managed', False), ('auto', False), ('wwan', False),
                            ('prepare', 30), ('udi', self.m.MODEM), ('dev_id', 'other'), ('edit', True),
                            ('home', True)):
            with self.subTest(property=name, value=value):
                inv = self.request()
                self.assertEqual(inv.replies, [])
                old = getattr(self.bus, name)
                setattr(self.bus, name, value)
                self.ready()
                self.assertEqual(inv.replies, ['WrongState'])
                self.assertFalse(self.plane.connected())
                self.assertEqual(self.q.setup, [])
                setattr(self.bus, name, old)
                self.bus.version = 2
                self.q.lane(0)
                self.d.present = self.d.session = False
                self.q.t = 29.

    def test_card_identity_replacement_cancels(self):
        inv = self.request()
        self.assertEqual(inv.replies, [])
        self.d.sim2.line = types.SimpleNamespace(**vars(self.d.sim2.line))
        self.ready()
        self.assertEqual(inv.replies, ['WrongState'])
        self.assertEqual(self.q.setup, [])

    def test_disconnect_or_edit_during_link_setup(self):
        for field, value in (('version', 4), ('stage', 3), ('wwan', False), ('prepare', 30)):
            with self.subTest(field=field):
                inv = self.request()
                self.assertEqual(inv.replies, [])
                old = getattr(self.bus, field)

                def change(*args, **kwargs):
                    setattr(self.bus, field, value)
                    return self.q.fake_run(*args, **kwargs)

                with patch.object(self.m.subprocess, 'run', change):
                    self.ready()
                self.assertEqual(inv.replies, ['WrongState'])
                self.assertFalse(self.plane.connected())
                self.assertEqual(self.q.commands, [])
                setattr(self.bus, field, old)
                self.q.lane(0)
                self.d.present = self.d.session = False
                self.q.t = 29.

    def test_pending_owner_no_longer_valid_after_lane_switch(self):
        inv = self.request()
        self.d.present = True
        self.q.step(78.)
        self.q.step(89.)
        self.assertEqual(len(self.q.writes), 1)
        self.bus.prepare = 30
        self.ready()
        self.q.step(150.)
        self.assertEqual(inv.replies, ['WrongState'])
        self.assertEqual(self.q.commands, [])
        self.assertFalse(self.plane.connected())

    def test_policy_change_while_waiting(self):
        inv = self.request()
        self.assertEqual(inv.replies, [])
        self.q.select('1')
        self.ready()
        self.assertEqual(inv.replies, ['WrongState'])
        self.assertEqual(self.q.setup, [])

    def test_family_unavailable_and_home_only_keep_standard_refusals(self):
        inv = self.request(fields={'ip-type': self.v('u', 4)})
        self.assertEqual(inv.replies, [])
        self.ready()
        self.assertEqual(inv.replies, ['WrongState'])
        self.assertEqual(self.q.setup, [])
        self.bus.home = True
        self.q.lane(0)
        self.d.present = self.d.session = False
        inv = self.request(fields={'allow-roaming': self.v('b', False)})
        self.assertEqual(inv.replies, [])
        self.ready()
        self.assertEqual(inv.replies, ['WrongState'])
        self.assertEqual(self.q.setup, [])
