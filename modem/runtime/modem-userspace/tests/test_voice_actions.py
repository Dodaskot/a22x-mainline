"""No device or phone bus. Feed both simulated SIMs to the MM method dispatcher."""
from pathlib import Path
import importlib.util
import unittest
from unittest.mock import patch, Mock
from gi.repository import GLib

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('test_sms_submission.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
V = GLib.Variant


class VoiceActions(unittest.TestCase):
    def setUp(self):
        self.f = fixture.Submission()
        self.f.setUp()
        self.addCleanup(self.f.doCleanups)
        self.d, self.m = self.f.d, self.f.m
        self.d.audio = self.d.cs_hold_capabilities = lambda: None
        self.d.volte_start = lambda p: False
        self.d.voice_clock = lambda: self.f.time
        self.d.command = lambda text: self.f.writes.append((self.d.call_lane, text))
        self.leg = self.m.I + '.Call'
        self.voice = self.m.I + '.Modem.Voice'

    def incoming(self, lane):
        self.d.call_lane = lane
        p = self.d.call_add(1, '5550101', lane=lane)
        self.d.call_state(p, self.d.RINGING_IN, 2)
        self.d.announce(p)
        return p

    def request(self, path, method, sender=':1.55'):
        inv = fixture.Reply()
        self.d.call(self.d.bus, sender, path, self.leg, method, V('()', ()), inv)
        self.assertEqual(len(inv.items), 1)
        return inv.items[0][0]

    def draft(self, lane):
        r = self.f.request(self.f.paths[lane], self.voice, 'CreateCall',
                           V('(a{sv})', ({'number': V('s', '+1 (555) 555-0199')},)))
        self.assertEqual(r.items[0][0], 'ok', r.items)
        return r.items[0][1][0]

    def test_two_clients_one_accept_per_call_and_new_object(self):
        for lane in (1, 0):
            p = self.incoming(lane)
            self.assertEqual(self.request(p, 'Accept'), 'ok')
            self.assertEqual(self.request(p, 'Accept', ':1.64'), 'InProgress')
            self.assertEqual(self.d.call_value(p), 3)
            self.d.call_state(p, self.d.ACTIVE, 3)
            self.assertEqual(self.request(p, 'Accept'), 'WrongState')
            self.assertEqual(self.request(p, 'Hangup'), 'ok')
        self.assertEqual(self.f.writes, [(1, 'answer'), (1, 'hangup'), (0, 'answer'), (0, 'hangup')])

    def test_no_retry_after_suspend_or_timeout(self):
        p = self.incoming(0)
        self.assertEqual(self.request(p, 'Accept'), 'ok')
        self.f.time = 3600.
        self.assertEqual(self.request(p, 'Accept'), 'WrongState')
        self.assertEqual(self.f.writes, [(0, 'answer')])
        self.assertEqual(self.request(p, 'Hangup'), 'ok')

    def test_missing_or_changed_sim_never_answers(self):
        for lane in (0, 1):
            p = self.incoming(lane)
            self.f.cards[lane] += 1
            self.assertEqual(self.request(p, 'Accept'), 'WrongState')
            self.d.call_state(p, self.d.TERMINATED, 4)
        self.assertFalse(self.f.writes)

    def test_bind_to_object_not_recent_slot_choice(self):
        p = self.incoming(1)
        self.d.call_lane = 0
        self.assertEqual(self.request(p, 'Accept'), 'ok')
        self.assertEqual(self.f.writes, [(1, 'answer')])

    def test_uncertain_answer_is_never_replayed(self):
        p = self.incoming(0)
        self.d.command = Mock(side_effect=OSError('unknown write result'))
        self.assertEqual(self.request(p, 'Accept'), 'Failed')
        self.assertEqual(self.request(p, 'Accept'), 'InProgress')
        self.d.command.assert_called_once_with('answer')

    def test_release_failure_does_not_repeat_or_destroy_call(self):
        for lane in (1, 0):
            p = self.incoming(lane)
            self.d.call_state(p, self.d.ACTIVE, 3)
            self.d.command = Mock(side_effect=OSError('lost release result'))
            self.assertEqual(self.request(p, 'Hangup'), 'Failed')
            self.assertEqual(self.request(p, 'Hangup'), 'InProgress')
            for name, args in [('DeleteCall', V('(o)', (p,))), ('HangupAll', None)]:
                reply = self.f.request(self.f.paths[lane], self.voice, name, args)
                self.assertEqual(reply.items[0][0], 'InProgress')
            self.f.time += 60
            self.assertEqual(self.request(p, 'Hangup'), 'WrongState')
            self.assertEqual(self.d.call_value(p), self.d.ACTIVE)
            self.d.command.assert_called_once_with('hangup')
            self.d.call_state(p, self.d.TERMINATED, 4)
            reply = self.f.request(self.f.paths[lane], self.voice, 'DeleteCall', V('(o)', (p,)))
            self.assertEqual(reply.items[0][0], 'ok')
            self.assertNotIn(p, self.d.calls)
            self.d.command.assert_called_once()

    def test_delete_is_not_a_release_error_override(self):
        p = self.incoming(0)
        self.d.command = Mock(side_effect=OSError('unknown result'))
        reply = self.f.request(self.f.paths[0], self.voice, 'DeleteCall', V('(o)', (p,)))
        self.assertEqual(reply.items[0][0], 'Failed')
        self.assertEqual(self.d.call_value(p), self.d.RINGING_IN)
        self.assertEqual(self.request(p, 'Hangup'), 'InProgress')
        self.d.command.assert_called_once()

    def test_same_line_release_and_lost_card(self):
        p = self.incoming(1)
        self.d.call_lane = 0
        self.assertEqual(self.request(p, 'Hangup'), 'ok')
        self.assertEqual(self.f.writes, [(1, 'hangup')])
        p = self.incoming(0)
        self.f.cards[0] += 1
        self.assertEqual(self.request(p, 'Hangup'), 'WrongState')
        self.assertEqual(self.f.writes, [(1, 'hangup')])

    def test_idle_hangup_all_has_no_side_effect(self):
        self.d.call_lane = 1
        for path in self.f.paths:
            result = self.f.request(path, self.voice, 'HangupAll')
            self.assertEqual(result.items[0][0], 'ok')
        self.assertEqual(self.d.call_lane, 1)
        self.assertFalse(self.f.writes)

    def test_failed_ims_hangup_waits_for_terminal_event(self):
        p = self.incoming(1)
        self.d.volte_path = p
        self.d.ims_send = Mock(return_value=False)
        self.assertEqual(self.request(p, 'Hangup'), 'Failed')
        self.assertEqual(self.request(p, 'Hangup'), 'InProgress')
        self.assertEqual(self.d.volte_path, p)
        self.assertEqual(self.d.call_value(p), self.d.RINGING_IN)
        self.d.ims_event('ended remote')
        self.assertEqual(self.d.call_value(p), self.d.TERMINATED)
        self.assertEqual(self.request(p, 'Hangup'), 'ok')
        self.d.ims_send.assert_called_once_with('hangup')
        self.assertFalse(self.f.writes)

    def test_draft_is_visible_before_start_and_one_dial(self):
        for lane in (0, 1):
            self.f.writes.clear()
            p = self.draft(lane)
            self.assertEqual(self.d.call_value(p), 0)
            self.assertEqual(self.d.call_value(p, 'Direction'), 2)
            self.assertEqual(self.d.persim.calls_on(lane)[-1], p)
            self.assertNotIn(p, self.d.persim.calls_on(1-lane))
            self.assertFalse(self.f.writes)
            self.assertEqual(self.request(p, 'Start'), 'ok')
            self.assertEqual(self.request(p, 'Start', ':1.64'), 'ok')
            self.assertEqual(self.f.writes, [(lane, ('dial1' if lane else 'dial')+' +15555550199')])
            self.d.call_state(p, self.d.TERMINATED, 4)

    def test_rejected_draft_releases_the_other_slot_before_any_command(self):
        for lane in (0, 1):
            with self.subTest(lane=lane):
                p = self.draft(lane)
                self.f.signals.clear()
                old = self.f.cards[lane]
                self.f.cards[lane] += 1
                try:
                    self.assertEqual(self.request(p, 'Start'), 'WrongState')
                finally:
                    self.f.cards[lane] = old
                self.assertEqual(self.d.call_value(p), self.d.TERMINATED)
                self.assertIsNone(self.d.call_current())
                self.assertNotIn(p, self.d.voice_attempts)
                self.assertEqual(self.request(p, 'Start'), 'WrongState')
                self.assertFalse(self.f.writes)
                self.assertEqual([x for x in self.f.signals if x[2] == 'StateChanged'],
                                 [(p, self.leg, 'StateChanged', (0, self.d.TERMINATED, 6))])
                other = self.draft(1 - lane)
                self.assertEqual(self.request(other, 'Start'), 'ok')
                self.assertEqual(self.f.writes, [(1 - lane, ('dial' if lane else 'dial1')+' +15555550199')])
                self.d.call_state(other, self.d.TERMINATED, 4)
                self.f.writes.clear()

    def test_sim_unavailable_after_unknown_dial_does_not_release_the_slot(self):
        p = self.draft(1)
        self.d.command = Mock(side_effect=OSError('unknown write result'))
        self.assertEqual(self.request(p, 'Start'), 'Failed')
        self.f.cards[1] = None
        self.assertEqual(self.request(p, 'Start'), 'WrongState')
        self.assertEqual(self.d.call_current(), p)
        self.assertIn(p, self.d.voice_attempts)
        self.assertEqual(self.d.call_value(p), 0)
        self.d.command.assert_called_once()

    def test_dial_delivery_lost_never_calls_twice(self):
        p = self.draft(1)
        self.d.command = Mock(side_effect=OSError('unknown write result'))
        self.assertEqual(self.request(p, 'Start'), 'Failed')
        self.assertEqual(self.request(p, 'Start', ':1.65'), 'InProgress')
        self.f.time += 60
        self.assertEqual(self.request(p, 'Start'), 'WrongState')
        deletion = self.f.request(self.m.MODEM2, self.voice, 'DeleteCall', V('(o)', (p,)))
        self.assertEqual(deletion.items[0][0], 'WrongState')
        self.assertIn(p, self.d.calls)
        self.d.command.assert_called_once()

    def test_incoming_ims_does_not_count_write_as_media_active(self):
        p = self.incoming(1)
        self.d.volte_path = p
        self.d.ims_send = Mock(return_value=True)
        self.assertEqual(self.request(p, 'Accept'), 'ok')
        self.assertEqual(self.d.call_value(p), self.d.RINGING_IN)
        self.assertEqual(self.request(p, 'Accept'), 'InProgress')
        self.d.ims_send.assert_called_once_with('answer')
        self.d.ims_event('active')
        self.assertEqual(self.d.call_value(p), self.d.ACTIVE)
        self.assertFalse(self.f.writes)

    def test_lost_call_owner_does_not_select_primary(self):
        p = self.draft(1)
        self.d.persim.owner_of.pop(p)
        self.assertEqual(self.request(p, 'Start'), 'WrongState')
        self.assertFalse(self.f.writes)

    def test_ims_and_cs_cannot_both_start_on_handoff_exception(self):
        p = self.draft(0)
        self.d.volte_start = Mock(side_effect=OSError('lost IMS reply'))
        self.assertEqual(self.request(p, 'Start'), 'Failed')
        self.assertEqual(self.request(p, 'Start'), 'InProgress')
        self.d.volte_start.assert_called_once()
        self.assertFalse(self.f.writes)

    def test_empty_missing_wrong_and_shadowed_fields(self):
        for props, expected in [({}, 'InvalidArgs'), ({'number': V('u', 42)}, 'InvalidArgs'),
                                ({'number': V('o', '/123')}, 'InvalidArgs'),
                                ({'number': V('s', 'abc55')}, 'InvalidArgs'),
                                ({'number': V('s', '123\n')}, 'InvalidArgs'),
                                ({'number': V('s', '3+1')}, 'InvalidArgs'),
                                ({'number': V('s', '555'), 'sim': V('u', 2)}, 'Unsupported'),
                                ([('number', V('s', '555')), ('number', V('s', '556'))], 'InvalidArgs')]:
            inv = self.f.request(self.m.MODEM, self.voice, 'CreateCall', V('(a{sv})', (props,)))
            self.assertEqual(inv.items[0][0], expected)
        self.assertFalse(self.f.writes)
        self.assertFalse(self.d.calls)

    def test_no_physical_action_if_not_in_service(self):
        p = self.incoming(0)
        for setting, value in [('blocked', True), ('present', False), ('owns_bus_name', False)]:
            with patch.object(self.d, setting, value):
                self.assertEqual(self.request(p, 'Accept'), 'WrongState')
        self.assertFalse(self.f.writes)

    def test_accept_requires_incoming_and_start_requires_outgoing(self):
        p = self.incoming(0)
        self.assertEqual(self.request(p, 'Start'), 'WrongState')
        self.d.call_state(p, self.d.TERMINATED, 4)
        q = self.draft(1)
        self.assertEqual(self.request(q, 'Accept'), 'WrongState')
        self.assertFalse(self.f.writes)

    def test_cs_port_single_write_for_every_direct_action(self):
        self.d.call_lane = 1
        for command, expected in [('dial1 5550101', b'dial1 5550101'), ('answer', b'answer1'), ('hangup', b'hangup1')]:
            for result in (OSError(16, 'busy'), 1):
                write = Mock(side_effect=result if isinstance(result, Exception) else None, return_value=result)
                with patch.object(self.m.os, 'open', return_value=19), patch.object(self.m.os, 'write', write), \
                     patch.object(self.m.os, 'close') as close:
                    with self.assertRaises(OSError):
                        self.m.Modemd.command(self.d, command)
                    write.assert_called_once_with(19, expected)
                    close.assert_called_once_with(19)


if __name__ == '__main__':
    unittest.main()
