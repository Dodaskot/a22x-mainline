"""Test card changes during service requests with a fake clock and local event files."""
from pathlib import Path
import sys
import tempfile
from types import MethodType, SimpleNamespace
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_sim_history import decoder
from test_status import load


class Answer:
    def __init__(self):
        self.events = []

    def return_value(self, value):
        self.events.append('reply')

    def return_dbus_error(self, name, reason):
        self.events.append('error')


def value(kind, item):
    return SimpleNamespace(unpack=lambda: item)


class CardChange(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.events = staticmethod(decoder())

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.feed = Path(folder.name) / 'history'
        self.feed.write_text('')
        self.writes = []
        self.now = 12.0
        self.card = 'READY'
        self.cs = []
        self.state = {'State': value('u', 1), 'NetworkRequest': value('s', ''),
                      'NetworkNotification': value('s', '')}
        methods = load({'sim_identity', '_sec_head', 'ussi_reset', 'ussi_finish_probe',
                        'ussd_call', 'ussd_done', 'ussd_timeout', 'ussd_poll', 'sec_seen'},
                       MODEM='radio', SIM='sim', I='test', SEC=str(self.feed), SIM_STATUS='state',
                       PROPS={'radio': {'test.Modem.Modem3gpp.Ussd': self.state}},
                       time=SimpleNamespace(monotonic=lambda: self.now), V=value, USSD_WAIT=30,
                       CB_PROFILE_MODE='default', RADIO_OFF='off',
                       os=SimpleNamespace(path=SimpleNamespace(exists=lambda _: True)),
                       print=lambda *a, **v: None, _read_text=self.read, _new_events=self.events,
                       ussd_text=lambda d, data: data.decode(), ussd_frame=lambda *a: b'x',
                       imsi_answer=lambda data: 'alpha' if data == b'a' else None,
                       home_plmn=lambda name: name, operator=lambda name: name)
        self.host = SimpleNamespace(sim_prev='READY', imsi_seq=None, imsi_high=0, imsi_received=False,
                                    imsi_at=-1e9, home=None, sim_lock=lambda: 1, command=self.writes.append,
                                    ussd_inv=None, ussi_id=None, ussi_cookie=None, ussi_selected=False,
                                    ussi_probe=None, ussi_tick=lambda: None, ussi_evidence=lambda *a: False,
                                    ussi_available=lambda: False, cb_seq=0, sec_seq=0, cb_dedicated=True,
                                    cb_read=lambda: True, cb_pages={}, cb_seen={}, cs_action=None,
                                    cs_floor=None, cs_verdict=self.cs.append, update=self.update,
                                    _radio_deadline=lambda: None, _radio_fault=lambda: None)
        for name, method in methods.items():
            setattr(self.host, name, MethodType(method, self.host))

    def read(self, path):
        self.assertEqual(path, 'state')
        return 'SIM1 ' + self.card + '\n'

    def update(self, path, interface, **items):
        if path == 'radio':
            self.state.update(items)

    def invoke(self, name='Initiate'):
        call = Answer()
        self.host.ussd_call(name, ('synthetic',), call)
        return call

    def change(self, value):
        self.card = value
        self.host.sim_identity()

    def notice(self, seq, stamp, status=1):
        tick = int(stamp * 1000) & 0xffffffff
        self.feed.write_text(f'{seq} {tick} ipc0 0c08/3 {status:02x}000178\n')
        self.host.ussd_poll()

    def view(self):
        return tuple(self.state[k].unpack() for k in ('State', 'NetworkRequest', 'NetworkNotification'))

    def test_leave_ready_ends_request_once(self):
        pending = self.invoke()
        self.change('ABSENT')
        self.change('ABSENT')
        self.assertEqual(pending.events, ['error'])
        self.assertEqual(self.view(), (1, '', ''))
        self.notice(1, self.now)
        self.assertEqual(pending.events, ['error'])
        self.assertEqual(self.view(), (1, '', ''))
        self.assertIsNone(self.host.ussd_inv)

    def test_prompt_cannot_move_to_replacement_card(self):
        self.notice(1, self.now, 2)
        self.assertEqual(self.view()[:2], (3, 'x'))
        self.change('CARD_NOT_PRESENT')
        self.assertEqual(self.invoke('Respond').events, ['error'])
        self.change('READY')
        self.assertEqual(self.invoke('Respond').events, ['error'])
        self.assertEqual(self.view(), (1, '', ''))
        self.assertEqual(self.writes, ['raw 0a0202'])

    def test_delayed_indication(self):
        old = self.invoke()
        self.change('PIN_REQUIRED')
        self.change('READY')
        self.assertEqual(old.events, ['error'])
        self.assertEqual(self.invoke().events, ['error'])
        self.now += 35
        self.notice(1, self.now - 10)
        self.assertEqual(self.view(), (1, '', ''))
        new = self.invoke()
        self.assertEqual(new.events, [])
        self.notice(2, self.now)
        self.assertEqual(new.events, ['reply'])
        self.assertEqual(self.view(), (1, '', 'x'))

    def test_indication_after_counter_wrap(self):
        self.now = ((1 << 32) - 10000) / 1000
        self.invoke()
        self.change('CARD_ERROR')
        self.change('READY')
        self.now += 32
        self.notice(1, self.now - 28)
        self.assertEqual(self.view(), (1, '', ''))
        self.notice(2, self.now)
        self.assertEqual(self.view(), (1, '', 'x'))

    def test_unsolicited_after_hold_before_first_poll(self):
        self.invoke()
        self.change('ABSENT')
        self.change('READY')
        self.now += 32
        self.notice(1, self.now, 2)
        self.assertEqual(self.view(), (3, 'x', ''))

    def test_normal_request_does_not_wait_for_discovery(self):
        call = self.invoke()
        self.change('READY')
        self.assertNotIn('raw 0a0202', self.writes)
        self.notice(1, self.now)
        self.assertEqual(call.events, ['reply'])
        self.change('READY')
        self.assertEqual(self.writes[-1], 'raw 0a0202')

    def test_prior_identity_answer_still_processed(self):
        self.change('READY')
        call = self.invoke()
        self.feed.write_text('1 12 ipc0 0a02/2 61\n')
        self.change('READY')
        self.assertTrue(self.host.imsi_received)
        self.assertEqual(self.host.sec_seq, 0)
        self.assertEqual(call.events, [])
        self.assertEqual(self.writes.count('raw 0a0202'), 1)

    def test_unrelated_registration_reset_keeps_modem_request(self):
        call = self.invoke()
        self.host.ussi_reset()
        self.assertEqual(call.events, [])
        self.notice(1, self.now)
        self.assertEqual(call.events, ['reply'])

    def test_no_outstanding_operation_no_hold(self):
        self.change('ABSENT')
        self.assertEqual(self.invoke().events, ['error'])
        self.assertEqual(self.writes, [])
        self.change('READY')
        current = self.invoke()
        self.assertEqual(current.events, [])
        self.notice(1, self.now)
        self.assertEqual(current.events, ['reply'])

    def test_cancelled_menu_and_late_reply(self):
        self.notice(1, self.now, 2)
        self.change('CARD_ERROR')
        self.assertEqual(self.invoke('Cancel').events, ['reply'])
        self.notice(2, self.now)
        self.assertEqual(self.view(), (1, '', ''))
        self.assertFalse(self.writes)

    def test_voice_verdict_remains_independent(self):
        self.invoke()
        self.change('ABSENT')
        self.host.cs_action = 'pending'
        self.host.cs_floor = 0
        self.feed.write_text('1 14 ipc0 8001/2 0c07030080\n')
        self.host.ussd_poll()
        self.assertEqual(self.host.cs_floor, 1)
        self.assertEqual(self.cs, [0x8000])
        self.assertEqual(self.view(), (1, '', ''))


if __name__ == '__main__':
    unittest.main()
