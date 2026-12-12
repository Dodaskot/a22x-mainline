"""Synthetic call-dialog checks for TS 24.229 §5.1.1.7 and RFC 3261 §§9, 15."""
from collections import deque
from unittest import TestCase, main
from unittest.mock import Mock, patch

import test_reg_transport as transport


AOR = transport.AOR
OTHER = 'sip:alpha@another.invalid'
CONTACT = transport.CONTACT[1:-1]
service = transport.service
header = transport.ims.header
END = 'ended failed:registration-rejected'


class DialogLoss(TestCase):
    _dialog = transport.Transport._dialog

    def setUp(self):
        transport.Transport.setUp(self)
        self.offer = self._dialog()
        self.s.binding_aor = AOR
        self.s.binding_loss = None
        self.s.check_session = Mock()  # Registration-loss scheduling is tested separately.
        self.s.usable = lambda: self.s.registered
        self.now = 100.0
        clock = Mock(wraps=service.time)
        clock.monotonic.side_effect = clock.time.side_effect = lambda: self.now
        clock.sleep.side_effect = self.advance
        p = patch.object(service, 'time', clock)
        p.start()
        self.addCleanup(p.stop)
        self.modem.request = lambda msg, timeout=0: self.sent.append(msg)
        self.operations = []

    def advance(self, seconds):
        self.now += seconds

    def run_peer(self, steps):
        queue = deque(steps)

        def receive(_timeout):
            self.assertTrue(queue, 'dialog continued after the scripted exchange')
            event = queue.popleft()
            self.operations.append(event)
            if event in ('deactivated', 'unregistered', 'rejected'):
                self.s.binding_loss = event
                self.s.registered = False
                return None
            if event == 'rekey':
                self.modem.pc += 10
                self.modem.identity = OTHER
                self.modem.server = 'replacement-association'
                return None
            if event == 'deadline':
                self.advance(33)
                return None
            if event == 'after-cancel-deadline':
                self.advance(7)
                return None
            if event == 'wrong-ack' or event == 'ack':
                accepted = next(m for m in self.sent if m.startswith('SIP/2.0 200') and header(m, 'CSeq').endswith('INVITE'))
                tag = header(accepted, 'To') if event == 'ack' else '<sip:me@example.invalid>;tag=foreign'
                return (f'ACK {CONTACT} SIP/2.0\r\nCall-ID: mt\r\nCSeq: 4 ACK\r\n'
                        f'From: <sip:caller@example.invalid>;tag=one\r\nTo: {tag}\r\n\r\n')
            if event == 'mt-bye':
                return f'BYE {CONTACT} SIP/2.0\r\nCall-ID: mt\r\nCSeq: 5 BYE\r\n\r\n'
            invite = next(m for m in self.sent if m.startswith('INVITE '))
            cid = header(invite, 'Call-ID')
            if event == 'mo-bye':
                return f'BYE {CONTACT} SIP/2.0\r\nCall-ID: {cid}\r\nCSeq: 7 BYE\r\n\r\n'
            return transport.final(invite, event).replace('\r\n\r\n', '\r\n\r\n' + (self.offer if event == 200 else ''))

        self.modem.receive = receive
        self.unread = queue

    def mt(self, events, answer=True, called=None, target=CONTACT):
        self.run_peer(events)
        def take(*words):
            if answer and 'answer' in words and service.co.media_start.call_count == 0:
                return ('answer', '')
        self.s.cmds.take.side_effect = take
        extra = '' if called is None else 'P-Called-Party-ID: ' + called + '\r\n'
        self.s.incoming(f'INVITE {target} SIP/2.0\r\nCall-ID: mt\r\nCSeq: 4 INVITE\r\nVia: SIP/2.0/UDP proxy\r\n'
                        f'From: <sip:caller@example.invalid>;tag=one\r\nTo: <{AOR}>\r\n'
                        f'Contact: <sip:caller@example.invalid>\r\n{extra}\r\n{self.offer}')
        self.assertFalse(self.unread)

    def mo(self, events, identity=AOR):
        self.run_peer(events)
        self.modem.identity = identity
        self.s.outgoing('+12025550129')
        self.assertFalse(self.unread)

    def methods(self):
        return [s.split()[0] for s in self.sent if not s.startswith(('SIP/2.0 ', 'SUBSCRIBE '))]

    def test_mt_rejection_between_final_and_ack_waits_for_matching_ack(self):
        self.mt(['rejected', 'wrong-ack', 'ack'], called=f'<{AOR}>')
        self.assertEqual(self.methods(), ['BYE'])
        service.say.assert_any_call(END)
        service.co.media_stop.assert_called_once()

    def test_mt_rejection_can_send_bye_after_ack_deadline(self):
        self.mt(['rejected', 'deadline'], target=AOR)
        self.assertEqual(self.methods(), ['BYE'])
        service.say.assert_any_call(END)

    def test_mt_rejection_after_ack_sends_bye(self):
        self.mt(['ack', 'rejected'], called=f'"Person, local" <{AOR}>')
        self.assertEqual(self.methods(), ['BYE'])
        service.say.assert_any_call(END)

    def test_mt_rejection_before_answer_ends_invite(self):
        self.mt(['rejected'], answer=False, target=AOR)
        self.assertTrue(any(m.startswith('SIP/2.0 480') and header(m, 'CSeq') == '4 INVITE' for m in self.sent))
        self.assertEqual(self.methods(), [])
        service.co.media_start.assert_not_called()
        service.say.assert_any_call(END)

    def test_mt_retargeting_does_not_use_to_for_another_public_identity(self):
        self.mt(['ack', 'rejected', 'mt-bye'], called=f'<{OTHER}>', target=AOR)
        self.assertEqual(self.methods(), [])
        service.say.assert_any_call('ended remote')

    def test_mt_ambiguous_called_party_is_not_used(self):
        self.mt(['ack', 'rejected', 'mt-bye'], called=f'<{AOR}>, <{OTHER}>', target=AOR)
        self.assertEqual(self.methods(), [])
        service.say.assert_any_call('ended remote')

    def test_mt_contact_request_uri_alone_has_no_public_identity(self):
        self.mt(['ack', 'rejected', 'mt-bye'])
        self.assertEqual(self.methods(), [])
        service.say.assert_any_call('ended remote')

    def test_mt_deactivated_stays_talking(self):
        self.mt(['deactivated', 'ack', 'mt-bye'], target=AOR)
        self.assertEqual(self.methods(), [])
        service.say.assert_any_call('ended remote')

    def test_mo_rejection_waits_for_provisional_then_cancels_and_acks_final(self):
        self.mo(['rejected', 'rekey', 180, 487])
        self.assertEqual(self.methods(), ['INVITE', 'CANCEL', 'ACK'])
        invite, cancel, ack = [m for m in self.sent if m.split()[0] in ('INVITE', 'CANCEL', 'ACK')]
        for name in ('Via', 'From', 'Security-Verify'):
            self.assertEqual(header(invite, name), header(cancel, name))
            self.assertEqual(header(invite, name), header(ack, name))
        for name in ('Require', 'Proxy-Require'):
            self.assertFalse(header(cancel, name))
        service.say.assert_any_call(END)
        service.co.media_start.assert_not_called()

    def test_mo_cancel_crosses_success_and_acks_before_bye(self):
        self.mo([180, 'rejected', 200])
        self.assertEqual(self.methods(), ['INVITE', 'CANCEL', 'ACK', 'BYE'])
        service.say.assert_any_call(END)
        service.co.media_start.assert_not_called()

    def test_mo_late_invite_success_after_cancel_gets_ack_and_bye(self):
        self.mo([180, 'rejected', 'after-cancel-deadline', 200])
        self.assertEqual(self.methods(), ['INVITE', 'CANCEL', 'ACK', 'BYE'])
        service.say.assert_any_call(END)

    def test_mo_final_without_provisional_after_loss_gets_ack_and_bye(self):
        self.mo(['rejected', 200])
        self.assertEqual(self.methods(), ['INVITE', 'ACK', 'BYE'])
        service.say.assert_any_call(END)

    def test_mo_silence_after_rejection_has_no_cancel_or_fallback(self):
        self.mo(['rejected', 'deadline'])
        self.assertEqual(self.methods(), ['INVITE'])
        service.say.assert_any_call(END)
        self.assertFalse(any(args[0].startswith('fallback') for args, _ in service.say.call_args_list))

    def test_mo_established_rejection_uses_original_local_identity(self):
        self.mo([200, 'rekey', 'rejected'])
        self.assertEqual(self.methods(), ['INVITE', 'ACK', 'BYE'])
        self.assertIn(f'<{AOR}>', header(self.sent[-1], 'From'))
        service.say.assert_any_call(END)
        service.co.media_stop.assert_called_once()

    def test_mo_established_alias_preserved(self):
        self.mo([200, 'rejected', 'mo-bye'], identity='tel:+12025550131')
        self.assertEqual(self.methods(), ['INVITE', 'ACK'])
        service.say.assert_any_call('ended remote')

    def test_mo_unregistered_preserves_established(self):
        self.mo([200, 'unregistered', 'mo-bye'])
        self.assertEqual(self.methods(), ['INVITE', 'ACK'])
        service.say.assert_any_call('ended remote')


if __name__ == '__main__':
    main()
