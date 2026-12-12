"""Private in-process SIP peer for the integrated D13 + transport.patch. No radio or sockets."""
from collections import deque
from contextlib import ExitStack
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ims
import a22x_ims as service


AOR = 'sip:alpha@example.invalid'
CONTACT = '<sip:alpha@[2001:db8::20]:5062>'
INVITE = 'INVITE sip:alpha@example.invalid SIP/2.0\r\nCall-ID: test-call\r\nCSeq: 4 INVITE\r\n\r\n'
REGISTER = ('REGISTER sip:example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP local;branch=z9hG4bK-registration\r\n'
            'Call-ID: reg-transaction\r\nCSeq: 9 REGISTER\r\n\r\n')


def final(request, status=200):
    return ('SIP/2.0 %d Synthetic\r\nVia: %s\r\nCall-ID: %s\r\nCSeq: %s\r\n'
            'To: <sip:alpha@example.invalid>;tag=peer\r\nExpires: 600\r\n\r\n') % (
                status, ims.header(request, 'Via'), ims.header(request, 'Call-ID'), ims.header(request, 'CSeq'))


def notify(s, seq, cid=None):
    return ('NOTIFY %s SIP/2.0\r\nVia: SIP/2.0/UDP peer;branch=z9hG4bK-notify%d\r\n'
            'To: <%s>;tag=%s\r\nFrom: <%s>;tag=peer\r\nCall-ID: %s\r\nCSeq: %d NOTIFY\r\n'
            'Contact: <sip:registrar@example.invalid>\r\nEvent: reg\r\n'
            'Subscription-State: active;expires=600\r\nContent-Length: 0\r\n\r\n') % (
                AOR, seq, AOR, s.local_tag, AOR, cid or s.call_id, seq)


class Link:
    def __init__(self):
        self.inbox = deque()

    def recv(self, spis, timeout):
        return (next(iter(spis)), self.inbox.popleft()) if self.inbox else None


class Transport(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.now = 123.0
        self.modem = ims.Ims.__new__(ims.Ims)
        m = self.modem
        m.identity = 'tel:+000'
        m.me, m.ps, m.pc = '2001:db8::20', 5062, 5061
        m.spi_c, m.spi_s = 1, 2
        m.routes = ['<sip:proxy.example.invalid;lr>']
        m.server = 'ipsec-3gpp'
        m.contact = lambda: CONTACT
        m.pending = deque(maxlen=32)
        m.esp = Link()
        self.sent = []
        m.send = self.sent.append
        m.register = lambda _: ('SIP/2.0 200 OK\r\nP-Associated-URI: "Last, First" <%s>, <%s>\r\n'
                                'Contact: %s;expires=3600\r\n\r\n') % (AOR, m.identity, CONTACT)
        m.deregister = Mock(return_value=True)
        self.log = stack.enter_context(patch.object(service, 'log'))
        stack.enter_context(patch.object(service, 'say'))
        stack.enter_context(patch.object(service, 'on_lte', return_value=True))
        stack.enter_context(patch.object(service, 'ims_session', return_value=('fixture',)))
        stack.enter_context(patch.object(service.I_, 'Ims', return_value=m))
        stack.enter_context(patch.object(service.co, 'modem'))
        stack.enter_context(patch.object(service.co, 'ims_state', return_value=True))
        stack.enter_context(patch.object(service, 'elapsed', side_effect=lambda: self.now))
        tmp = stack.enter_context(tempfile.TemporaryDirectory())
        stack.enter_context(patch.object(service, 'MARK', str(Path(tmp) / 'mark')))
        self.s = service.Service(Mock())
        self.s.register()
        self.events = self.s.subscription
        self.request = self.sent[0]

    def test_last_subscription_survives_until_withdrawal(self):
        # A final NOTIFY can precede the confirmation of REGISTER with Expires 0.
        m, s = self.modem, self.events
        self.assertTrue(self.s.reg_event(notify(s, 1)))
        self.sent.clear()

        def withdraw():
            end = notify(s, 2).replace('active;expires=600', 'terminated;reason=noresource')
            m.reg_handler(end)
            return True

        m.deregister.side_effect = withdraw
        with patch.object(self.s, 'close_ims'):
            self.s.deregister()
        self.assertEqual(len(self.sent), 1)
        self.assertTrue(self.sent[0].startswith('SIP/2.0 200'))
        self.assertEqual(ims.header(self.sent[0], 'CSeq'), '2 NOTIFY')
        self.assertIsNone(self.s.subscription)
        self.assertIsNone(m.reg_handler)

    def test_failed_withdrawal_drops_subscription_locally(self):
        m, s = self.modem, self.events
        self.assertTrue(self.s.reg_event(notify(s, 1)))
        self.sent.clear()
        m.deregister.side_effect = TimeoutError()
        with patch.object(self.s, 'close_ims'):
            self.s.deregister()
        self.assertEqual(self.sent, [])
        self.assertIsNone(self.s.subscription)
        self.assertIsNone(m.reg_handler)
        self.assertTrue(self.s.marker.prior)

    def test_subscribe_to_first_default_identity(self):
        self.assertTrue(self.request.startswith('SUBSCRIBE ' + AOR + ' SIP/2.0\r\n'))
        self.assertNotIn(self.modem.identity, self.request)
        self.assertEqual(self.events.deadline, self.now + .5)
        for assoc in ('<tel:+000>, <sip:other@example.invalid>', '"<sip:not-default>" <tel:+000>'):
            self.assertIsNone(ims.registration_aor('SIP/2.0 200 OK\r\nP-Associated-URI: ' + assoc))

    def test_registration_transaction_keeps_incoming_call_and_answers_early_notify(self):
        m, s = self.modem, self.events
        m.esp.inbox.extend([INVITE, notify(s, 1), final(self.request), final(REGISTER)])
        self.assertEqual(m.request(REGISTER), final(REGISTER))
        self.assertEqual(s.remote_tag, 'peer')
        self.assertFalse(s.pending)
        self.assertTrue(any(x.startswith('SIP/2.0 200') and '1 NOTIFY' in x for x in self.sent))
        self.assertEqual(m.receive(0), INVITE)
        self.assertFalse(m.has_pending())

    def test_initial_protected_register_discards_all_premature_reg_packets(self):
        m = self.modem
        m.reg_handler = None
        m.esp.inbox.extend(notify(self.events, i+1, cid='foreign') for i in range(50))
        m.esp.inbox.extend([final(self.request), final(REGISTER)])
        self.assertEqual(m.request(REGISTER), final(REGISTER))
        self.assertFalse(m.has_pending())
        self.assertFalse(any(x.startswith('SIP/2.0') for x in self.sent))
        m.reg_handler = self.s.reg_event
        m.esp.inbox.append(notify(self.events, 1, cid='foreign'))
        self.assertIsNone(m.receive(.3))
        self.assertEqual(sum(x.startswith('SIP/2.0 481') for x in self.sent), 1)

    def test_established_call_receives_own_packets_during_events(self):
        m, s = self.modem, self.events
        bye = INVITE.replace('INVITE', 'BYE')
        m.esp.inbox.extend([notify(s, 1), final(self.request), bye])
        self.assertIsNone(m.receive(.3))
        self.assertIsNone(m.receive(.3))
        self.assertEqual(m.receive(.3), bye)
        self.assertTrue(self.s.registered)

    def test_unsupported_subscription_and_failed_sends_leave_calls_usable(self):
        m, s = self.modem, self.events
        m.esp.inbox.extend([final(self.request, 489), INVITE])
        self.assertIsNone(m.receive(.3))
        self.assertEqual(m.receive(.3), INVITE)
        self.assertTrue(self.s.usable())

    def _dialog(self):
        stack = ExitStack()
        self.addCleanup(stack.close)

        def sleep(seconds):
            self.now += seconds

        stack.enter_context(patch.object(service.time, 'sleep', side_effect=sleep))
        for name in ('media_start', 'media_stop', 'call_list'):
            stack.enter_context(patch.object(service.co, name))
        stack.enter_context(patch.object(service.co, 'pani', return_value='3GPP-E-UTRAN-FDD'))
        self.s.cmds.take.return_value = None
        self.modem.pcscf, self.modem.p_ps = '2001:db8::30', 6200
        self.modem.imsi = '001010000000001'
        # No packet left means the fixture failed; never wait for the user or a network.
        self.modem.esp.recv = lambda spis, _: (next(iter(spis)), self.modem.esp.inbox.popleft())
        return ('v=0\r\no=- 1 1 IN IP6 2001:db8::7\r\ns=-\r\nc=IN IP6 2001:db8::7\r\n'
                't=0 0\r\nm=audio 40000 RTP/AVP 116\r\na=rtpmap:116 AMR-WB/16000/1\r\na=sendrecv\r\n')

    def test_incoming_call_loop_with_reg_packets_before_answer_and_after_ack(self):
        offer = self._dialog()
        m, s = self.modem, self.events
        inv = INVITE[:-2] + 'From: <sip:caller@example.invalid>;tag=one\r\nTo: <' + AOR + '>\r\n\r\n' + offer
        ack = INVITE.replace('INVITE', 'ACK')
        bye = INVITE.replace('INVITE', 'BYE')
        m.esp.inbox.extend([notify(s, 1), final(self.request), ack, notify(s, 2), bye])
        pending = [True]

        def take(*words):
            if 'answer' in words and pending and s.remote_tag:
                pending.pop()
                return ('answer', '')
            return None

        self.s.cmds.take.side_effect = take
        self.s.incoming(inv)
        service.say.assert_any_call('active')
        service.say.assert_any_call('ended remote')
        self.assertEqual(service.co.media_start.call_count, 1)
        self.assertEqual(s.last_seq, 2)
        self.assertTrue(self.s.registered)

    def test_outgoing_call_loop_with_reg_packets_during_setup_and_conversation(self):
        offer = self._dialog()
        m, s = self.modem, self.events

        def send(text):
            self.sent.append(text)
            if text.startswith('INVITE '):
                accepted = final(text).replace('\r\n\r\n', '\r\nContent-Type: application/sdp\r\n\r\n' + offer)
                bye = 'BYE ' + AOR + ' SIP/2.0\r\nCall-ID: ' + ims.header(text, 'Call-ID') + '\r\nCSeq: 4 BYE\r\n\r\n'
                m.esp.inbox.extend([notify(s, 1), final(self.request), final(text, 180), accepted, notify(s, 2), bye])

        m.send = send
        self.s.outgoing('+12025550129')
        service.say.assert_any_call('ringing')
        service.say.assert_any_call('active')
        service.say.assert_any_call('ended remote')
        self.assertEqual(service.co.media_start.call_count, 1)
        self.assertEqual(s.last_seq, 2)
        self.assertTrue(self.s.registered)

    def test_active_call_timers_and_shutdown_do_not_wait_for_responses(self):
        m, s = self.modem, self.events
        self.now += .51
        self.s.checked = service.time.monotonic()
        self.s.check_session()
        self.assertEqual(self.sent.count(self.request), 2)
        m.esp.inbox.extend([notify(s, 1), final(self.request)])
        self.assertIsNone(m.receive(0))
        self.assertIsNone(m.receive(0))
        m.esp.close = Mock()
        self.s.deregister()
        # This is our last registration subscription, retained during withdrawal.
        self.assertFalse(any(x.startswith('SUBSCRIBE ') and 'Expires: 0\r\n' in x for x in self.sent))
        self.assertIsNone(self.s.subscription)
        m.deregister.assert_called_once()
        self.assertFalse(self.s.registered)


class SecurityAssociationChange(unittest.TestCase):
    def test_interleaved_registration_event_on_new_association(self):
        self.reauthenticate(200)

    def test_failure_leaves_old_queue_and_handler_untouched(self):
        self.reauthenticate(403)

    def reauthenticate(self, outcome):
        # The in-memory registrar performs a real D13 401 reauthentication.
        # Record which association sends the response to the pending NOTIFY.
        from test_reauth import Reauthentication, Association
        fix = Reauthentication()
        self.addCleanup(fix.doCleanups)
        fix.setUp()
        ua = fix.ua
        ua.register()
        first = ua.esp
        events = []
        incoming = deque()
        observed = []

        def dispatch(msg):
            observed.append((msg, ua.esp.generation))
            ua.answer('SIP/2.0 200 OK\r\nCSeq: 5 NOTIFY\r\n\r\n')
            return True

        ua.reg_handler = dispatch
        original_queue = ua.pending
        # This call was already queued on the established association.
        original_queue.append(INVITE)
        replies = []
        initial_send = Association.send
        initial_recv = Association.recv
        frame = ('NOTIFY sip:alpha@example.invalid SIP/2.0\r\nEvent: reg\r\n'
                 'Call-ID: synthetic-dialog\r\nCSeq: 5 NOTIFY\r\n\r\n')

        def send(association, *args):
            if args[-1].startswith(b'SIP/2.0 200'):
                replies.append(association.generation)
                return
            initial_send(association, *args)
            if association.generation == 2:
                reg_final = association.reply
                if outcome != 200:
                    reg_final = reg_final.replace('SIP/2.0 200 OK', 'SIP/2.0 403 Forbidden', 1)
                premature_sub_final = 'SIP/2.0 200 OK\r\nCall-ID: synthetic-dialog\r\nCSeq: 2 SUBSCRIBE\r\n\r\n'
                incoming.extend([frame, premature_sub_final, reg_final])
                events.append('new-protected-register')

        def recv(association, spis, timeout):
            if association.generation == 2 and incoming:
                return association.incoming_spi, incoming.popleft()
            return initial_recv(association, spis, timeout)

        with patch.object(Association, 'send', send), patch.object(Association, 'recv', recv):
            fix.registrar.challenge_next = True
            if outcome != 200:
                with self.assertRaisesRegex(RuntimeError, 'REGISTER status 403'):
                    ua.refresh()
                self.assertEqual(events, ['new-protected-register'])
                self.assertTrue(fix.registrar.transports[-1].closed)
                self.assertFalse(first.closed)
                self.assertIs(ua.esp, first)
                self.assertIs(ua.reg_handler, dispatch)
                self.assertIs(ua.pending, original_queue)
                self.assertEqual(list(original_queue), [INVITE])
                self.assertEqual(observed, [])
                self.assertEqual(ua.receive(0), INVITE)
                self.assertEqual(replies, [])
                self.assertFalse(ua.has_pending())
                return
            self.assertEqual(ims.status(ua.refresh()), 200)
            self.assertEqual(events, ['new-protected-register'])
            self.assertTrue(first.closed)
            self.assertEqual(observed, [])
            self.assertEqual(ua.receive(0), INVITE)
            self.assertFalse(ua.has_pending())
            self.assertEqual(replies, [])
            incoming.append(frame)  # A new datagram on the confirmed association.
            self.assertIsNone(ua.receive(.3))
            self.assertEqual(observed, [(frame, 2)])
            self.assertEqual(replies, [2])
            self.assertFalse(ua.has_pending())


if __name__ == '__main__':
    unittest.main()
