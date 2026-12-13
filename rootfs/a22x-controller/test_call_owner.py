"""Exercise call ownership in memory, without a phone, network or system bus."""
from pathlib import Path
import re
import sys
import time
from types import MethodType, SimpleNamespace
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_status import load


class Stream:
    def __init__(self):
        self.items = []
        self.failure = None

    def write(self, text):
        self.items.append(text)
        if self.failure == 'write':
            raise BrokenPipeError()
        return len(text)

    def flush(self):
        if self.failure == 'flush':
            raise ValueError('closed')


class Radio:
    level = 33

    def read_text(self):
        return 'act=' + str(self.level)


class Ownership(unittest.TestCase):
    def setUp(self):
        self.radio = Radio()
        self.pending = {}
        self.states = []
        self.fallback = []
        self.stops = []
        self.groups_finished = []
        self.s = Stream()
        self.path = 'primary'
        self.state = 1
        self.proc = SimpleNamespace(stdin=self.s, poll=lambda: None)
        self.d = d = SimpleNamespace(
            ims_proc=self.proc, ims_stopping=False, ims_registered=True,
            ims_pending_end=False, ims_enabled=lambda: True, ims_multi_enabled=False,
            volte_can_fallback=False, volte_path=None, present=True, multi_publish=lambda: None,
            calls={self.path}, call_current=lambda: True, TERMINATED=7, ACTIVE=4,
            multi_finish=lambda: self.groups_finished.append(True),
            RINGING_IN=3, RINGING_OUT=2, volte_fallback=self.fallback.append,
            call_state=self.change, ims_stop=lambda: self.stops.append(True))
        self.pending[self.path] = {'test.Call': {
            'Number': SimpleNamespace(unpack=lambda: 'unrouted'),
            'State': SimpleNamespace(unpack=lambda: self.state)}}
        methods = {'volte_start', 'volte_hangup', 'ims_event', 'ims_send', 'multi_bind',
                   'multi_observe', 'multi_state'}
        for name, function in load(methods, PROPS=self.pending, I='test', re=re, time=time,
                                   Path=lambda _: self.radio, STATE=object(),
                                   print=lambda *a, **kw: None).items():
            setattr(d, name, MethodType(function, d))
        d.multi_bind(self.proc)

    def change(self, path, state, cause):
        self.assertEqual(path, self.path)
        self.state = state
        self.states.append((state, cause))

    def dial(self):
        self.assertTrue(self.d.volte_start(self.path))
        self.assertEqual(self.d.volte_path, self.path)

    def test_command_is_local(self):
        self.dial()
        self.assertEqual(self.s.items, ['call @1 unrouted' + '\n'])
        self.assertEqual(self.d.ims_dial_key, '1')

    def test_late_termination(self):
        self.dial()
        self.d.ims_event('ended remote')
        self.assertEqual(self.d.volte_path, self.path)
        self.assertEqual(self.states, [])
        self.d.ims_event('out 1 ended remote')
        self.assertEqual(self.states, [(7, 4)])

    def test_collision_with_unpublished_incoming(self):
        self.dial()
        self.d.ims_event('ended failed')
        self.d.ims_event('out 1 fallback incoming-collision')
        self.assertEqual(self.fallback, [self.path])
        self.assertEqual(self.states, [])

    def test_previous_fallback_cannot_dial_next_call(self):
        self.dial()
        self.d.ims_event('out 1 ended remote')
        self.state = 1
        self.dial()
        self.assertEqual(self.d.ims_dial_key, '2')
        for prefix in ('', 'out 1 ', 'out 02 ', 'out 3 ', 'out invalid '):
            for event in ('progress', 'active', 'ended remote', 'ringing', 'fallback not-registered'):
                self.d.ims_event(prefix + event)
        self.assertEqual(self.fallback, [])
        self.assertEqual(self.state, 1)
        self.assertEqual(self.d.volte_path, self.path)
        self.assertEqual(self.d.ims_dial_key, '2')
        self.d.ims_event('out 2 fallback not-registered')
        self.d.ims_event('out 2 fallback not-registered')
        self.assertEqual(self.fallback, [self.path])

    def test_only_confirmed_pre_invite_reasons(self):
        for reason in ('not-registered', 'incoming-collision', 'not-a-full-number', 'unknown', 'busy'):
            with self.subTest(reason=reason):
                self.state = 1
                self.dial()
                key = self.d.ims_dial_key
                self.d.ims_event('out ' + key + ' fallback ' + reason)
                self.assertEqual(len(self.fallback), int(reason not in ('unknown', 'busy')))
                self.fallback.clear()

    def test_progress_locks_ownership(self):
        self.dial()
        self.d.ims_event('out 1 progress')
        self.d.ims_event('out 1 fallback not-registered')
        self.assertEqual(self.states, [(7, 6)])
        self.assertEqual(self.fallback, [])

    def test_no_retry_after_ringing(self):
        self.dial()
        self.d.ims_event('out 1 ringing')
        self.d.ims_event('out 1 fallback not-registered')
        self.assertEqual(self.states, [(2, 1), (7, 6)])
        self.assertEqual(self.fallback, [])

    def test_no_retry_after_answer(self):
        self.dial()
        self.d.ims_event('out 1 active')
        self.d.ims_event('out 1 fallback incoming-collision')
        self.assertEqual(self.states, [(4, 3), (7, 6)])
        self.assertEqual(self.fallback, [])

    def test_incoming_does_not_consume_local_hangup(self):
        self.dial()
        self.d.volte_hangup()
        self.d.ims_event('incoming')
        self.d.ims_event('ended remote')
        self.d.ims_event('out 3 ended local')
        self.assertTrue(self.d.ims_pending_end)
        self.assertEqual(self.s.items[-1], 'busy\n')
        self.d.ims_event('out 1 ended local')
        self.assertFalse(self.d.ims_pending_end)
        self.assertEqual(self.fallback, [])

    def test_other_group_cannot_finish_new_call(self):
        self.d.multi_live = self.d.multi_ready = True
        self.dial()
        self.d.ims_event('multi done')
        self.assertEqual(self.d.ims_dial_key, '1')
        self.assertEqual(self.d.volte_path, self.path)

    def test_group_before_answer_cannot_take_ownership(self):
        self.d.multi_live = self.d.multi_ready = True
        self.dial()
        for state in ('progress', 'ringing'):
            self.d.ims_event('out 1 ' + state)
            self.d.ims_event('multi done')
            self.assertEqual(self.d.ims_dial_key, '1')
            self.assertEqual(self.d.volte_path, self.path)
            self.assertEqual(self.groups_finished, [])
        self.d.ims_event('out 1 ended remote')
        self.assertEqual(self.states, [(2, 1), (7, 4)])

    def test_group_can_finish_after_answer(self):
        self.d.multi_live = self.d.multi_ready = True
        self.dial()
        self.d.ims_event('out 1 active')
        self.d.ims_event('multi 1-1 active')
        self.assertEqual(self.d.multi_paths, {'1-1': self.path})
        self.d.ims_event('multi done')
        self.assertIsNone(self.d.ims_dial_key)
        self.assertEqual(self.groups_finished, [True])

    def test_group_must_have_a_primary_leg(self):
        self.d.multi_live = self.d.multi_ready = True
        self.dial()
        self.d.ims_event('out 1 active')
        self.d.ims_event('multi done')
        self.assertEqual(self.d.ims_dial_key, '1')
        self.assertEqual(self.groups_finished, [])
        self.d.ims_event('out 1 ended remote')
        self.assertEqual(self.states, [(4, 3), (7, 4)])

    def test_local_hangup_crossing_group_handoff(self):
        self.d.multi_live = self.d.multi_ready = True
        self.dial()
        self.d.volte_hangup()
        self.d.ims_event('out 1 active')
        self.d.ims_event('multi 1-1 active')
        self.d.ims_event('multi done')
        self.assertIsNone(self.d.ims_dial_key)
        self.assertFalse(self.d.ims_pending_end)
        self.assertEqual(self.groups_finished, [True])
        self.assertEqual(self.fallback, [])

    def test_ambiguous_pipe_failure(self):
        for point in ('write', 'flush'):
            with self.subTest(point=point):
                self.s.failure = point
                self.dial()
                self.d.ims_event('out ' + self.d.ims_dial_key + ' fallback not-registered')
                self.assertFalse(self.d.volte_can_fallback)
                self.assertEqual(self.fallback, [])
                self.state = 1
        self.assertEqual(self.stops, [True, True])

    def test_worker_missing(self):
        self.d.ims_proc = None
        self.assertFalse(self.d.volte_start(self.path))
        self.assertIsNone(self.d.ims_dial_key)
        self.assertEqual(self.s.items, [])

    def test_natural_legacy_radio(self):
        for self.radio.level in (1, 2, 3):
            self.assertFalse(self.d.volte_start(self.path))
        self.assertEqual(self.s.items, [])
        self.assertEqual(self.stops, [])

    def test_child_replacement(self):
        self.dial()
        self.d.multi_bind(None)
        self.assertIsNone(self.d.ims_dial_key)
        self.assertEqual(self.d.ims_dial_serial, 0)
        self.d.ims_event('out 1 fallback not-registered')
        self.assertEqual(self.fallback, [])


if __name__ == '__main__':
    unittest.main()
