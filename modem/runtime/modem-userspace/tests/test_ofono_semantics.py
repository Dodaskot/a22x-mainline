"""Signal ordering and hotplug with an in-memory MM peer. No system bus."""
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch
from gi.repository import Gio, GLib

V = GLib.Variant
script = Path(__file__).resolve().parents[1] / 'root-usr/lib/a22x/lib/a22x-modem/a22x-ofono.py'
spec = importlib.util.spec_from_file_location('adapter', script)
o = importlib.util.module_from_spec(spec)
spec.loader.exec_module(o)
MANAGER = 'org.ofono.MessageManager'
VOICE = 'org.ofono.VoiceCallManager'
LINE = '/mm/Modem/9'
CARD = '/mm/SIM/4'
TEXT = '/mm/SMS/7'
CALL = '/mm/Call/3'


class Sink:
    def __init__(self):
        self.items = []

    def return_value(self, args):
        self.items.append(('ok', args.unpack() if args else ()))

    def return_dbus_error(self, name, reason):
        self.items.append(('error', name))


class Bus:
    def __init__(self):
        self.signals = []
        self.exports = {}

    def register_object(self, path, iface, cb, *args):
        key = (path, iface.name)
        assert key not in self.exports
        self.exports[key] = cb
        return key

    def unregister_object(self, key):
        assert self.exports.pop(key)

    def emit_signal(self, dest, path, iface, member, params):
        self.signals.append((path, iface, member, params.unpack()))


class Telephony(unittest.TestCase):
    def setUp(self):
        self.bus = Bus()
        self.ad = o.Adapter(self.bus)
        self.ad.mm_owner = ':1.23'
        self.ops = []
        self.idle = []
        idle = patch.object(GLib, 'idle_add', self.idle.append)
        idle.start()
        self.addCleanup(idle.stop)
        self.ad.mm = lambda p, i, name, args, reply, cb, *rest: self.ops.append((p, i, name, args, cb))
        self.line = self.install(LINE, CARD)
        self.bus.signals.clear()

    def install(self, path, card):
        self.ad.add_modem(path, {o.MI: {'Sim': card, 'State': 8, 'UnlockRequired': 1},
                                  o.MSG: {}, o.VOICE: {}})
        self.reply('GetAll', ({'Active': True},))
        line = self.ad.modems[path]
        self.assertTrue(line.registered)
        return line

    def reply(self, method, result=(), err=None):
        path, iface, name, args, cb = self.ops.pop(0)
        self.assertEqual(name, method)
        cb(result, err)

    def drain(self):
        while self.idle:
            self.idle.pop(0)()

    def setting(self, value, key='UseDeliveryReports'):
        inv = Sink()
        self.line.m_MessageManager_SetProperty(inv, key, value)
        return inv.items

    def start_message(self):
        inv = Sink()
        self.line.m_MessageManager_SendMessage(inv, '+15555550199', 'test')
        self.reply('Create', (TEXT,))
        self.assertEqual(inv.items[0][0], 'ok')
        self.assertEqual(self.ops[0][:3], (TEXT, o.SMS, 'Send'))
        return self.line.sms_tx[TEXT]

    def update(self, path, iface, **kv):
        self.ad.on_props(None, self.ad.mm_owner, path, '', '', V('(sa{sv}as)', (iface, kv, [])))

    def state(self, value):
        self.update(TEXT, o.SMS, State=V('u', value))

    def test_delivery_request_is_boolean_and_per_line(self):
        second = self.install('/mm/Modem/2', '/mm/SIM/7')
        self.bus.signals.clear()
        for value in (False, True, True):
            self.assertEqual(self.setting(V('b', value)), [('ok', ())])
        self.assertFalse(second.iface_props(MANAGER)['UseDeliveryReports'].unpack())
        self.assertEqual([r[3] for r in self.bus.signals], [('UseDeliveryReports', True)])
        self.line.m_MessageManager_SendMessage(Sink(), '+15555550199', 'test')
        args = self.ops[0][3].unpack()[0]
        self.assertIs(args['delivery-report-request'], True)
        self.assertEqual(self.setting(V('u', 1)), [('error', o.ERR+'InvalidArguments')])
        self.assertEqual(self.setting(V('b', False), 'Unknown'), [('error', o.ERR+'InvalidArguments')])
        self.assertTrue(self.line.iface_props(MANAGER)['UseDeliveryReports'].unpack())
        self.assertEqual(self.setting(V('s', 'ps-only'), 'Bearer'), [('error', o.ERR+'NotImplemented')])

    def test_fast_method_reply_is_not_an_ack(self):
        msg = self.start_message()
        self.state(4)
        self.reply('Send')
        self.drain()
        self.assertEqual(msg.state, 'pending')
        self.assertIs(self.line.sms_tx[TEXT], msg)
        self.state(5)
        self.state(5)
        self.drain()
        self.assertEqual(msg.state, 'sent')
        self.assertNotIn(TEXT, self.line.sms_tx)
        self.assertEqual(sum(r[2] == 'MessageRemoved' for r in self.bus.signals), 1)
        self.assertFalse(self.ops)

    def test_reply_after_ack_does_not_repeat_or_retract(self):
        msg = self.start_message()
        self.state(5)
        self.drain()
        self.reply('Send', None, Gio.DBusError.new_for_dbus_error(o.MM+'.Error.Core.Failed', 'fixture'))
        self.assertEqual(msg.state, 'sent')
        self.assertFalse(self.ops)

    def test_unknown_after_sending_cannot_be_sent(self):
        msg = self.start_message()
        self.state(4)
        self.state(0)
        self.reply('Send')
        self.drain()
        self.assertEqual(msg.state, 'failed')
        self.assertFalse(self.ops)

    def test_timeout_remains_pending_until_evidence(self):
        msg = self.start_message()
        self.state(4)
        self.reply('Send', None, Gio.DBusError.new_for_dbus_error('org.freedesktop.DBus.Error.NoReply', 'lost'))
        self.assertEqual(msg.state, 'pending')
        self.state(5)
        self.drain()
        self.assertEqual(msg.state, 'sent')
        self.assertFalse(self.ops)

    def test_absent_signal_queries_once(self):
        msg = self.start_message()
        self.reply('Send')
        self.assertEqual(msg.state, 'pending')
        self.assertEqual(len(self.ops), 1)
        self.reply('Get', (5,))
        self.drain()
        self.assertEqual(msg.state, 'sent')

    def test_unavailable_card_and_pin_are_distinct(self):
        self.update(CARD, o.SIMI, Active=V('b', False))
        self.update(LINE, o.MI, State=V('i', 2), UnlockRequired=V('u', 2))
        props = self.line.sim_props()
        self.assertTrue(props['Present'].unpack())
        self.assertEqual(props['PinRequired'].unpack(), 'pin')
        self.update(LINE, o.MI, Sim=V('o', '/'))
        self.assertEqual(self.line.sim_props(), {'Present': V('b', False)})

    def test_removed_modem_during_creation(self):
        inv = Sink()
        self.line.m_MessageManager_SendMessage(inv, '+15555550199', 'fixture')
        self.ad.remove_modem(LINE)
        self.reply('Create', (TEXT,))
        self.assertEqual(inv.items[0][0], 'error')
        self.assertFalse(self.ops)
        self.assertFalse(self.line.sms_tx)

    def test_removed_and_readded_manager_invalidates_old_send(self):
        inv = Sink()
        self.line.m_MessageManager_SendMessage(inv, '+15555550199', 'test')
        self.ad.on_ifaces_removed(None, None, '', '', '', V('(oas)', (LINE, [o.MSG])))
        self.ad.on_ifaces_added(None, None, '', '', '', V('(oa{sa{sv}})', (LINE, {o.MSG: {}})))
        self.reply('Create', (TEXT,))
        self.assertEqual(inv.items[0][0], 'error')
        self.assertFalse(self.ops)

    def test_deleted_sms_ends_tracking_without_synthetic_success(self):
        msg = self.start_message()
        self.state(4)
        self.ad.on_sms_deleted(None, None, LINE, '', '', V('(o)', (TEXT,)))
        self.reply('Send')
        self.assertFalse(self.line.sms_tx)
        self.assertFalse(self.ops)
        self.assertFalse(msg.reg)
        self.assertFalse(any(row[3] == ('State', 'sent') for row in self.bus.signals))

    def test_card_removed_then_added_at_same_path(self):
        self.setting(V('b', True))
        inv = Sink()
        self.line.m_MessageManager_SendMessage(inv, '+15555550199', 'test')
        self.ad.on_ifaces_removed(None, None, '', '', '', V('(oas)', (CARD, [o.SIMI])))
        self.assertFalse(self.line.sim_props()['Present'].unpack())
        self.ad.on_ifaces_added(None, None, '', '', '', V('(oa{sa{sv}})', (CARD, {o.SIMI: {'Active': V('b', True)}})))
        self.reply('Create', (TEXT,))
        self.assertFalse(self.line.iface_props(MANAGER)['UseDeliveryReports'].unpack())
        self.assertEqual(inv.items[0][0], 'error')
        self.assertFalse(self.ops)

    def test_deleted_incoming_does_not_survive_getall(self):
        self.line.sms_received(TEXT)
        self.line.sms_gone(TEXT)
        self.reply('GetAll', ({'State': 3, 'PduType': 1, 'Text': 'fixture'},))
        self.assertFalse(any(row[2] == 'IncomingMessage' for row in self.bus.signals))
        self.assertNotIn(TEXT, self.ad.cache)

    def test_changed_card_during_creation_or_dial(self):
        for method, obj in (('Create', TEXT), ('CreateCall', CALL)):
            with self.subTest(method=method):
                inv = Sink()
                if method == 'Create':
                    self.line.m_MessageManager_SendMessage(inv, '+15555550199', 'test')
                else:
                    self.line.m_VoiceCallManager_Dial(inv, '+15555550199', 'default')
                self.update(LINE, o.MI, Sim=V('o', '/'))
                self.update(LINE, o.MI, Sim=V('o', CARD))
                self.reply(method, (obj,))
                self.assertEqual(inv.items[0][0], 'error')
                self.reply('GetAll', ({'Active': True},))
                self.assertFalse(self.ops)

    def test_removed_card_while_fetching_is_not_resurrected(self):
        self.update(LINE, o.MI, Sim=V('o', '/mm/SIM/5'))
        self.update(LINE, o.MI, Sim=V('o', '/'))
        self.reply('GetAll', ({'Active': True},))
        self.assertNotIn('/mm/SIM/5', self.ad.cache)
        self.assertNotIn(CARD, self.ad.cache)

    def test_gone_while_fetching_call_never_starts(self):
        inv = Sink()
        self.line.m_VoiceCallManager_Dial(inv, '+15555550199', 'default')
        self.reply('CreateCall', (CALL,))
        self.line.call_gone(CALL)
        self.reply('GetAll', ({'State': 0, 'Direction': 2},))
        self.assertFalse(self.ops)
        self.assertEqual(inv.items[0][0], 'error')
        self.assertNotIn(CALL, self.ad.cache)

    def test_idle_removal_does_not_delete_reused_path(self):
        msg = self.start_message()
        self.state(5)
        self.reply('Send')
        self.ad.remove_modem(LINE)
        self.line = self.install(LINE, CARD)
        other = self.start_message()
        self.state(4)
        self.drain()
        self.assertEqual(self.ad.cache[TEXT][o.SMS]['State'], 4)
        self.assertIs(self.line.sms_tx[TEXT], other)
        self.assertIsNot(msg, other)


if __name__ == '__main__':
    unittest.main()
