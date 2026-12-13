"""Synthetic REGISTER withdrawal with a fake transport and a temporary marker."""
from collections import deque
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

import a22x_ims as service
import ims


OWN = '<sip:local@[2001:db8:1::1]:5062>'
OTHER = '<sip:other@[2001:db8:2::1]:5062>'
PROXY = '2001:db8:3::1'
VIA = 'Via: SIP/2.0/UDP [2001:db8:1::1]:5061;branch=z9hG4bK-fixture'
KEYS = (VIA, 'Call-ID: cleanup@example.invalid', 'CSeq: 7 REGISTER')
REQUEST = '\r\n'.join(('REGISTER sip:example.invalid SIP/2.0', *KEYS, 'Expires: 0', '', ''))


def response(*fields, keys=KEYS):
    return '\r\n'.join(('SIP/2.0 200 OK', *keys, *fields, '', ''))


class Withdrawal(unittest.TestCase):
    def setUp(self):
        for name in ('socket', 'socketpair', 'create_connection'):
            self.enterContext(patch.object(ims.socket, name, side_effect=AssertionError('unexpected socket')))

    def cleanup(self, replies, *, lte=True, same=True, modem=True, unknown=False, wait=0):
        queue = deque(replies)
        now = 100

        def receive(*args):
            nonlocal now
            now = 100 + wait
            return (1, queue.popleft()) if queue else None

        client = ims.Ims.__new__(ims.Ims)
        client.spi_c, client.spi_s = 1, 2
        client.pcscf = PROXY
        client.pending = deque()
        client.contact = lambda: OWN
        client._finish_cancelled_aka = Mock()
        client._refresh_offer = Mock(return_value=(None, REQUEST))
        client.send = Mock()
        client.esp = Mock()
        client.esp.recv.side_effect = receive
        with ExitStack() as stack:
            marker = Path(stack.enter_context(TemporaryDirectory())) / 'marker'
            stack.enter_context(patch.object(service, 'MARK', str(marker)))
            stack.enter_context(patch.object(service, 'elapsed', side_effect=lambda: now))
            stack.enter_context(patch.object(service, 'on_lte', return_value=lte))
            stack.enter_context(patch.object(service, 'say'))
            stack.enter_context(patch.object(service.co, 'modem', return_value=modem))
            stack.enter_context(patch.object(ims, 'Ims', side_effect=RuntimeError('no alternate association')))
            log = stack.enter_context(patch.object(service, 'log'))
            owner = service.Service(Mock())
            owner.registered = True
            owner.ims = client
            owner.session = ((PROXY,), '2001:db8:1::1')
            current = owner.session if same else (('2001:db8:4::1',), owner.session[1])
            stack.enter_context(patch.object(service, 'ims_session', return_value=current))
            if unknown:
                owner.marker.begin()
            else:
                owner.marker.confirmed(300)
            owner.deregister()
            client.esp.close.assert_called_once()
            self.assertFalse(owner.registered)
            self.assertIsNone(owner.ims)
            events = [entry.args for entry in log.call_args_list if entry.args[:1] == ('IMS cleanup v1',)]
            self.assertEqual(len(events), 1)
            row = events[0]
            self.assertEqual(row[:4], ('IMS cleanup v1', 100000, now * 1000, 'stopped'))
            self.assertEqual(len(row), 8)
            self.assertEqual(marker.exists(), row[-1] == 'pending')
            if marker.exists():
                self.assertEqual(marker.read_bytes(), b'unknown\n' if unknown else b'ttl 300\n')
            return row[4:], client.send.call_count

    def test_confirmed_without_our_contact(self):
        for reply in (response(), response('Contact: ' + OTHER + ';expires=90'),
                      response('Contact: "Fixture, peer" <sip:other@peer.example.invalid>;expires=90')):
            self.assertEqual(self.cleanup([reply]), (('reported', 'live', 'accepted', 'clear'), 1))

    def test_folded_list_with_separator_and_compact_headers(self):
        keys = (VIA.replace('Via:', 'v :'), 'i: cleanup@example.invalid', KEYS[2])
        reply = response('m : ' + OTHER + ';expires=90,\r\n\t' + OWN + ';expires=0', keys=keys)
        self.assertEqual(self.cleanup([reply]), (('reported', 'live', 'accepted', 'clear'), 1))

    def test_missing_comma_cannot_hide_active_local_contact(self):
        for separator in (' ', '\r\n '):
            with self.subTest(folded=separator.startswith('\r')):
                reply = response('Contact: ' + OTHER + ';expires=90' + separator + OWN + ';expires=60')
                self.assertEqual(self.cleanup([reply]), (('unconfirmed', 'live', 'accepted', 'pending'), 1))

    def test_ambiguous_or_active_binding_retains_marker(self):
        for fields in (('Contact: ' + OWN + ';expires=30',),
                       ('Contact: ' + OWN + ';expires=0;Expires=30',),
                       ('Contact: ' + OWN, 'Expires: 0', 'Expires: 30'),
                       ('Contact: ',), ('Contact: *',),
                       ('Contact: ' + OTHER + ',,' + OWN + ';expires=0',)):
            self.assertEqual(self.cleanup([response(*fields)])[0], ('unconfirmed', 'live', 'accepted', 'pending'))

    def test_wrong_transaction_cannot_clear_marker(self):
        for other in (KEYS[0], KEYS[1], KEYS[2], 'i: another@example.invalid', 'v: duplicate'):
            self.assertEqual(self.cleanup([response(other)])[0], ('unconfirmed', 'live', 'accepted', 'pending'))
        for field, replacement in (('cleanup@example.invalid', 'other@example.invalid'),
                                   ('7 REGISTER', '8 REGISTER'), ('7 REGISTER', '7 INVITE'),
                                   ('z9hG4bK-fixture', 'z9hG4bK-other'),
                                   (VIA, VIA + ';branch=z9hG4bK-other')):
            unrelated = response().replace(field, replacement)
            self.assertEqual(self.cleanup([unrelated])[0][-1], 'pending')
            self.assertEqual(self.cleanup([unrelated, response()])[0][-1], 'clear')

    def test_incomplete_or_absent_response(self):
        for replies in ([], [response()[:-2]]):
            self.assertEqual(self.cleanup(replies), (('unconfirmed', 'live', 'accepted', 'pending'), 3))

    def test_offline_or_changed_session_sends_nothing(self):
        self.assertEqual(self.cleanup([], lte=False), (('offline', 'live', 'accepted', 'pending'), 0))
        self.assertEqual(self.cleanup([], same=False), (('changed', 'live', 'accepted', 'pending'), 0))

    def test_local_modem_verdict_is_independent(self):
        result, _ = self.cleanup([response()], modem=False)
        self.assertEqual(result, ('reported', 'live', 'unconfirmed', 'clear'))

    def test_unknown_grant_stays_pending(self):
        result, _ = self.cleanup([response()], unknown=True)
        self.assertEqual(result, ('reported', 'unknown', 'accepted', 'pending'))

    def test_expiry_during_timeout_is_not_confirmation(self):
        result, _ = self.cleanup([], wait=301)
        self.assertEqual(result, ('unconfirmed', 'elapsed', 'accepted', 'clear'))
