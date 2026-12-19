"""Hold a USSD transaction to one published SIM. Transport and cards are simulated."""
import types
import unittest
from gi.repository import GLib

import test_sms_submission as fixture

V = GLib.Variant


class UssdOwner(unittest.TestCase):
    def pair(self):
        self.f = fixture.Submission()
        self.f.setUp()
        self.addCleanup(self.f.doCleanups)
        self.d, self.m = self.f.d, self.f.m
        self.api = self.d.persim.USSD
        self.rows = []
        self.d.cb_read = lambda: True
        self.d.ussi_available = lambda: False
        self.m._new_events = self.read

    def read(self, path, seen, boundary=False):
        self.assertEqual(path, self.m.SEC)
        return [r for r in self.rows if r[0] > seen]

    def request(self, slot, method):
        value = {'Initiate': '*101#', 'Respond': '1'}.get(method)
        return self.f.request(self.f.paths[slot], self.api, method, V('(s)', (value,)) if value else None)

    def state(self, slot):
        return self.m.PROPS[self.f.paths[slot]][self.api]['State'].unpack()

    def reply(self, slot, final=False):
        text = self.m.a22x_sms.pack7(self.m.a22x_sms.to7('Menu'))
        seq = len(self.rows) + 1
        self.rows.append((seq, [str(seq), '6', 'ipc' + str(slot), '0c08/3'],
                          bytes([1 if final else 2, 0x0f, len(text)]) + text))
        self.d.ussd_poll()

    def change(self, slot):
        if slot:
            # Even a new publisher with identical public attributes is a different SIM epoch.
            self.d.sim2.line = self.d.persim.line = types.SimpleNamespace(**vars(self.d.sim2.line))
        else:
            self.f.cards[0] += 1

    def begin(self, slot):
        self.pair()
        pending = self.request(slot, 'Initiate')
        self.assertEqual(pending.items, [])
        self.assertEqual(self.state(slot), 2)
        self.assertEqual(len(self.f.writes), 1)
        return pending

    def test_interactive_flow_and_idle_cancel(self):
        for slot in (0, 1):
            pending = self.begin(slot)
            self.reply(slot)
            self.assertEqual(pending.items, [('ok', ('Menu',))])
            self.assertEqual(self.state(slot), 3)
            second = self.request(slot, 'Respond')
            self.assertFalse(second.items)
            self.reply(slot, final=True)
            self.assertEqual(second.items, [('ok', ('Menu',))])
            self.assertEqual(self.state(slot), 1)
            self.assertEqual(self.request(slot, 'Cancel').items, [('ok', ())])
            self.assertEqual(len(self.f.writes), 2)

    def test_no_late_menu_on_replacement(self):
        for slot in (0, 1):
            with self.subTest(slot=slot):
                pending = self.begin(slot)
                self.change(slot)
                self.reply(slot)
                self.assertEqual(pending.items[0][0], 'WrongState')
                self.assertEqual(self.state(slot), 1)
                self.assertEqual(len(self.f.writes), 1)
                self.assertNotIn('Menu', str(self.f.signals))
                self.reply(slot)
                self.assertEqual(len(pending.items), 1)
                self.assertEqual(self.state(slot), 1)

    def test_stale_menu_cannot_send_or_cancel_on_new_card(self):
        for slot in (0, 1):
            for method in ('Respond', 'Cancel'):
                with self.subTest(slot=slot, method=method):
                    self.begin(slot)
                    self.reply(slot)
                    self.change(slot)
                    result = self.request(slot, method)
                    self.assertEqual(len(self.f.writes), 1)
                    self.assertEqual(result.items[0][0], 'WrongState')
                    self.assertEqual(self.state(slot), 1)
                    self.assertEqual(self.m.PROPS[self.f.paths[slot]][self.api]['NetworkRequest'].unpack(), '')

    def test_replaced_during_capture_before_first_write(self):
        for slot in (0, 1):
            with self.subTest(slot=slot):
                self.pair()
                self.d.sec_seen = lambda: self.change(slot) or True
                result = self.request(slot, 'Initiate')
                self.assertFalse(self.f.writes)
                self.assertEqual(result.items[0][0], 'WrongState')
                self.assertEqual(self.state(slot), 1)

    def test_no_ims_action_or_result_after_replacement(self):
        for action in ('event', 'deadline', 'cancel'):
            with self.subTest(action=action):
                self.pair()
                self.d.ussi_available = lambda: True
                self.d.ussi_selected = True
                self.d.ussi_cookie = 'abcd' * 4
                self.d.ims_send = lambda value: self.f.writes.append(value) or True
                pending = self.request(0, 'Initiate')
                self.assertEqual(self.state(0), 2)
                self.change(0)
                if action == 'event':
                    self.d.ussi_event(self.d.ussi_id + ' done TWVudQ==')
                elif action == 'deadline':
                    self.d.ussi_until = 0
                    self.d.ussi_tick()
                else:
                    self.request(0, 'Cancel')
                self.assertEqual(pending.items[0][0], 'WrongState')
                self.assertIsNone(self.d.ussi_id)
                self.assertEqual(len(self.f.writes), 1)
                self.assertEqual(self.state(0), 1)
