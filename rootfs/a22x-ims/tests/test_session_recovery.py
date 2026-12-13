"""Synthetic proxy changes and late INVITE responses on one packaged service."""
import errno
from io import StringIO
from ipaddress import IPv6Address
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import a22x_ims as service
import ims


FIRST, SECOND = '2001:db8:1::1', '2001:db8:2::2'
OTHER, LOCAL = '2001:db8:3::3', '2001:db8:4::4'


class SessionRecovery(unittest.TestCase):
    def setUp(self):
        self.now = 100
        self.slots = (FIRST, SECOND)
        self.local = LOCAL
        self.enterContext(patch.object(service, 'open', side_effect=self.read, create=True))
        self.enterContext(patch.object(service, 'RegistrationMarker'))
        self.enterContext(patch.object(service, 'on_lte', return_value=True))
        self.enterContext(patch.object(service, 'elapsed', side_effect=lambda: self.now))
        self.s = service.Service(Mock())
        self.s.ims = SimpleNamespace(pcscf=SECOND)
        self.s.registered = True
        self.s.valid_until = 600
        self.s.session = service.ims_session()
        self.assertTrue(self.s.usable())

    def read(self, name):
        if name == service.ALIAS:
            return StringIO(' '.join(('2001:db8:ff::100', *self.slots)))
        self.assertEqual(name, service.IF_INET6)
        return StringIO(IPv6Address(self.local).packed.hex() + ' 03 40 00 80 a22x1\n')

    def test_selected_proxy_survives_backup_change(self):
        for self.slots in ((OTHER, SECOND), ('::', SECOND), (SECOND, OTHER)):
            self.assertTrue(self.s.usable())
        self.local = OTHER
        self.assertFalse(self.s.usable())

    def test_missing_selected_proxy_or_invalid_alias(self):
        self.slots = (FIRST, OTHER)
        self.assertFalse(self.s.usable())
        for self.slots in ((SECOND,), (FIRST, SECOND, OTHER), ('::', '::')):
            self.assertIsNone(service.ims_session())

    def test_unreachable_first_proxy_uses_second(self):
        client = ims.Ims.__new__(ims.Ims)
        client.proxies = [FIRST, SECOND]
        client.me = LOCAL
        client.impi = client.dom = client.client = 'example.invalid'
        client._finish_cancelled_aka = Mock()
        client._register = Mock(return_value='request')
        client.initial_response = Mock(return_value='response')
        client._complete = Mock(return_value='accepted')
        with patch.object(ims.socket, 'socket') as factory:
            connection = factory.return_value.__enter__.return_value
            connection.connect.side_effect = [OSError(errno.ENETUNREACH, 'fixture'), None]
            self.assertEqual(client.register(), 'accepted')
        self.assertEqual(client.pcscf, SECOND)
        client._complete.assert_called_once()

    def advance(self, seconds):
        self.now += seconds

    def end_locally(self):
        self.sent = []
        link = self.s.ims
        link.imsi, link.me, link.pc, link.p_ps = None, LOCAL, 5061, 5060
        link.routes, link.sdp_id, link.server = [], 1, 'fixture'
        link.identity = 'sip:local@example.invalid'
        link.contact = lambda: '<sip:local@example.invalid>'
        link.send = self.sent.append
        self.s.check_session = Mock()
        self.s.cmds.take.side_effect = lambda *args: ('hangup',) if self.sent else None
        self.events = self.enterContext(patch.object(service, 'say'))
        self.enterContext(patch.object(service, 'log'))
        self.enterContext(patch.object(service, 'full_number', return_value='fixture'))
        self.enterContext(patch.object(service, 'time', SimpleNamespace(
            monotonic=lambda: self.now, sleep=self.advance)))
        self.media = self.enterContext(patch.object(service.co, 'media_start'))
        self.enterContext(patch.object(service.co, 'modem'))
        self.enterContext(patch.object(service.co, 'call_list'))
        self.enterContext(patch.object(service.co, 'pani_header', return_value=''))
        self.s.outgoing('fixture')
        self.events.assert_called_once_with('ended local')
        self.assertEqual(self.methods(), ['INVITE'])
        request = self.sent[0]
        headers = ''.join(f'{name}: {ims.header(request, name)}\r\n'
                          for name in ('Via', 'From', 'Call-ID', 'CSeq'))
        reply = ('SIP/2.0 200 OK\r\n' + headers + f'To: {ims.header(request, "To")};tag=peer\r\n'
                 'Contact: <sip:remote@example.invalid>\r\nContent-Length: 0\r\n\r\n')
        link.receive = lambda timeout: reply

    def methods(self):
        return [message.split()[0] for message in self.sent]

    def test_late_answer_after_hangup_ends_only_once(self):
        self.end_locally()
        self.advance(9)
        self.slots = (OTHER, SECOND)
        for _ in range(2):
            self.assertIsNone(self.s.ussi.read(self.s.ims, 0))
        self.assertEqual(self.methods(), ['INVITE', 'ACK', 'BYE', 'ACK'])
        self.assertEqual(self.sent[1], self.sent[3])
        self.events.assert_called_once_with('ended local')
        self.media.assert_not_called()

    def test_late_answer_does_not_cross_sessions(self):
        self.end_locally()
        self.slots = (FIRST, OTHER)
        self.assertIsNone(self.s.ussi.read(self.s.ims, 0))
        self.assertEqual(self.methods(), ['INVITE'])
        self.media.assert_not_called()

    def test_expired_invite_ignores_late_answer(self):
        self.end_locally()
        self.advance(33)
        self.assertIsNone(self.s.ussi.read(self.s.ims, 0))
        self.assertEqual(self.methods(), ['INVITE'])
        self.media.assert_not_called()
