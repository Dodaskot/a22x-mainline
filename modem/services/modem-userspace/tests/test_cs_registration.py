"""Offline registration timing and generation evidence. No modem I/O."""
import importlib.util
import io
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace as Record
import unittest
from unittest.mock import Mock

PATH = Path(__file__).resolve().parents[1] / 'root-usr/lib/a22x/lib/a22x-d17-auto-v1/lib/sim2_profile.py'
spec = importlib.util.spec_from_file_location('cs_profile', PATH)
api = importlib.util.module_from_spec(spec)
spec.loader.exec_module(api)
SECOND = 1_000_000_000


def observation(**changes):
    values = dict(epoch=5, status='READY', cs=6, ps=1, cs_act=3, ps_act=1)
    event = dict(run_ns=58, card_event=9, boundary=9, cs_event=16, ps_event=19)
    for k, v in changes.items():
        (values if k in values else event)[k] = v
    return Record(sample=Record(**values), **event)


def witness(v):
    return v.run_ns, v.sample.epoch, v.card_event


class Registration(unittest.TestCase):
    def setUp(self):
        self.now = 0
        self.sample = observation()
        self.bus = object()
        self.line = Record(bus=self.bus, last=self.sample, witness=witness, active_query=False,
                           objects=True, generation=9, note=Mock())
        self.parent = Record(
            clock=lambda: self.now, elapsed=lambda: self.now, wake=0, quiet=0, quiet_ns=2*SECOND,
            awake=lambda: True, flight=None, idle=lambda: True, port=lambda _: True, line=self.line,
            status=lambda: dict(d17q_reg1=1, d17d_lost=0),
            owner=Record(owns_bus_name=True, bus=self.bus),
            probe=Record(generation_of=lambda _: 9, crosscheck=lambda _: self.line.last))
        self.p = api.AutomaticProfile(self.parent, None, True)
        self.p.line, self.p.card = self.line, witness(self.sample)
        self.p.arm = Mock()
        self.p.schedule = Mock()

    def at(self, ns, **changes):
        self.now = ns
        self.line.last = observation(**changes)
        return self.p.registered(self.line.last)

    def test_exact_grace_and_repeat(self):
        self.assertIsNone(self.at(0))
        self.assertIsNone(self.at(20*SECOND-1, cs_event=20))
        self.assertEqual(self.at(20*SECOND, cs_event=21), 'cs')
        self.assertEqual(self.at(22*SECOND, cs_event=22, cs_act=2), 'cs')

    def test_interruption_fixture(self):
        result = [self.at(t*SECOND, cs=code, cs_event=e, ps_event=e+1)
                  for t,code,e in [(0,6,16), (19,1,20), (20,6,22), (40,6,22)]]
        self.assertEqual(result, [None, None, None, 'cs'])

    def test_each_loss_restarts_timer(self):
        for loss in [dict(cs=-1, cs_event=0, cs_act=-1), dict(cs=3), dict(cs_act=33),
                     dict(ps=2, ps_act=4), dict(cs_event=8), dict(status='PIN_REQUIRED'),
                     dict(status='CARD_NOT_PRESENT'), dict(ps=2, ps_event=8)]:
            with self.subTest(loss=loss):
                self.setUp()
                self.assertIsNone(self.at(0))
                self.assertIsNone(self.at(19*SECOND, **loss))
                self.assertIsNone(self.at(20*SECOND))
                self.assertEqual(self.at(40*SECOND), 'cs')

    def test_packet_takes_precedence_and_ends_previous_grace(self):
        self.assertIsNone(self.at(0))
        self.assertEqual(self.at(19*SECOND, ps=6, ps_act=33), 'ps')
        self.assertIsNone(self.at(20*SECOND))
        self.assertEqual(self.at(40*SECOND), 'cs')

    def test_new_identity_or_registration_policy(self):
        for update in (dict(run_ns=123), dict(epoch=6), dict(card_event=10), dict(cs=2)):
            with self.subTest(update=update):
                self.setUp()
                self.assertIsNone(self.at(0))
                self.assertIsNone(self.at(20*SECOND, **update))
                self.assertEqual(self.at(40*SECOND, **update), 'cs')

    def test_reset_same_card_and_clock_regression(self):
        self.assertIsNone(self.at(0))
        self.p.reset()
        self.assertIsNone(self.at(20*SECOND))
        self.assertIsNone(self.at(39*SECOND))
        self.assertIsNone(self.at(30*SECOND))
        self.assertIsNone(self.at(40*SECOND))
        self.assertEqual(self.at(50*SECOND), 'cs')

    def test_waiting_still_observes_loss(self):
        self.at(0)
        self.now = 19*SECOND
        self.p.waiting = Mock()
        with redirect_stdout(io.StringIO()):
            self.p.track(self.line, observation(cs=1))
        self.p.waiting = None
        self.assertIsNone(self.at(20*SECOND))
        self.p.arm.assert_not_called()

    def test_unready_card_clears_grace_before_early_return(self):
        self.at(0)
        self.now = 19*SECOND
        with redirect_stdout(io.StringIO()):
            self.p.track(self.line, observation(status='PIN_REQUIRED'))
        self.assertIsNone(self.at(20*SECOND))

    def test_cut_for_cs_and_ps(self):
        for mode in ('cs','ps'):
            with self.subTest(mode=mode):
                self.setUp()
                self.at(0)
                self.at(20*SECOND, ps=6 if mode=='ps' else 1)
                fresh = Record(run=58, cards=((),(5,9,9,0,2)), ps=self.line.last.sample.ps, ps_event=19)
                self.assertTrue(self.p.valid(self.p.card, cut=fresh))
                fresh.run += 1
                self.assertFalse(self.p.valid(self.p.card, cut=fresh))

    def test_diagnostics_do_not_start_timer(self):
        self.p.why(self.p.card)
        self.assertIsNone(self.at(20*SECOND))

    def test_live_cold_timestamps_allow_good_registration(self):
        seen=[]
        self.p.arm.side_effect=lambda _:seen.append(self.now)
        with redirect_stdout(io.StringIO()):
            for ns,cs in [(63_011_466_000,3),(65_001_061_000,6),(84_999_999_999,6),(87_003_340_000,6)]:
                self.now=ns
                self.line.last=observation(cs=cs)
                self.p.track(self.line,self.line.last)
        self.assertEqual(seen,[87_003_340_000])

    def test_invalid_fresh_read_breaks_a_proven_interval(self):
        self.at(0)
        self.at(20*SECOND)
        self.parent.probe.crosscheck = lambda _: None
        self.assertFalse(self.p.valid(self.p.card))
        self.assertIsNone(self.at(21*SECOND))


if __name__ == '__main__':
    unittest.main(verbosity=2)
