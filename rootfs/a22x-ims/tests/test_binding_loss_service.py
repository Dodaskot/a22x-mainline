"""Drive own-contact NOTIFY and the registration lifecycle on an isolated D13 worker."""
from collections import OrderedDict
import math
from unittest import TestCase, main
from unittest.mock import Mock, patch

import test_reg_transport as transport
from test_reg_transport import AOR, CONTACT, notify, service
from test_reginfo import contact, doc, reg


class ServiceLoss(TestCase):
    def setUp(self):
        transport.Transport.setUp(self)
        self.modem.answer = self.sent.append
        self.modem.refresh_exchange = None
        self.modem.old_paths = {}
        self.modem.transactions = OrderedDict()
        self.modem.esp.close = Mock()
        self.sole = (f'SIP/2.0 200 OK\r\nP-Associated-URI: "Name, Given" <{AOR}>\r\n'
                     f'Contact: {CONTACT};expires=600\r\n\r\n')
        self.s.set_lifetime(self.sole)
        self.modem.identity = AOR
        self.next_ua = Mock()
        self.next_ua.contact.return_value = CONTACT
        self.next_ua.register.return_value = self.sole
        service.I_.Ims.return_value = self.next_ua

    def notice(self, event='deactivated', number=1, **options):
        address = options.get('address', CONTACT[1:-1])
        aor = options.get('aor', AOR)
        body = doc(reg(contact(address, state='terminated', event=event), aor=aor), number - 1)
        return notify(self.events, number).replace(
            'Content-Length: 0\r\n\r\n',
            f'Content-Type: application/reginfo+xml\r\nContent-Length: {len(body)}\r\n\r\n{body}',
        )

    def test_defers_initial_and_answers_retransmissions_then_registers_once(self):
        message = self.notice()
        self.s.reg_event(message)
        self.assertFalse(self.s.registered)
        self.assertFalse(self.s.usable())
        self.assertEqual(self.s.binding_loss, 'deactivated')
        service.say.assert_any_call('unregistered reg-deactivated')
        self.assertEqual(self.s.marker.current, 0)
        self.assertEqual(self.s.marker.prior, 0)
        self.s.upkeep()
        self.assertIs(self.s.ims, self.modem)
        self.assertTrue(self.s.reg_event(message))
        self.assertEqual(sum(m.startswith('SIP/2.0 200') for m in self.sent), 2)
        self.assertEqual(service.say.call_args_list.count((('unregistered reg-deactivated',), {})), 1)
        self.modem.deregister.assert_not_called()
        self.next_ua.register.assert_not_called()
        self.now += service.NOTIFY_TRANSACTION_LIFE
        self.s.upkeep()
        self.modem.esp.close.assert_called_once()
        self.assertTrue(self.s.registered)
        self.next_ua.register.assert_called_once_with(service.EXPIRES)
        self.s.upkeep()
        self.next_ua.register.assert_called_once()

    def test_own_rejection_prevents_new_registration_on_same_pdn(self):
        self.s.reg_event(self.notice('rejected'))
        self.now += 1000
        for _ in range(3):
            self.s.upkeep()
        self.assertIsNone(self.s.ims)
        self.next_ua.register.assert_not_called()
        service.ims_session.return_value = None
        self.s.upkeep()
        service.ims_session.return_value = ('fixture',)
        self.s.upkeep()
        self.next_ua.register.assert_not_called()
        service.ims_session.return_value = ('replacement',)
        self.s.upkeep()
        self.next_ua.register.assert_called_once()

    def test_unregistered_does_not_trigger_withdraw_or_initial(self):
        self.s.reg_event(self.notice('unregistered'))
        self.now += 500
        self.s.upkeep()
        self.modem.deregister.assert_not_called()
        self.next_ua.register.assert_not_called()

    def test_real_bearer_loss_still_ends_call_while_draining(self):
        self.s.reg_event(self.notice())
        self.s.checked = -1e9
        with patch.object(service, 'on_lte', return_value=False):
            with self.assertRaises(service.SessionLost):
                self.s.check_session()

    def test_quit_during_network_removal_never_initiates_new_withdrawal(self):
        self.s.reg_event(self.notice())
        self.s.deregister()
        self.modem.deregister.assert_not_called()
        self.next_ua.register.assert_not_called()
        self.assertIsNone(self.s.ims)

    def test_notification_racing_user_withdrawal_cannot_rearm_registration(self):
        self.modem.deregister.side_effect = lambda: self.s.reg_event(self.notice())
        self.s.deregister()
        self.assertIsNone(self.s.binding_loss)
        self.assertIsNone(self.s.hold_session)
        self.next_ua.register.assert_not_called()

    def test_concurrent_positive_request_marker_survives_loss(self):
        self.s.marker.begin()
        self.s.reg_event(self.notice())
        self.assertEqual(self.s.marker.current, 0)
        self.assertEqual(self.s.marker.prior, math.inf)

    def test_synchronous_adapter_cannot_republish_grant_after_loss(self):
        def finish(_):
            self.s.reg_event(self.notice())
            return self.sole

        self.modem.refresh = finish
        self.s.refresh()
        self.assertFalse(self.s.registered)
        self.assertEqual(self.s.valid_until, 0)
        self.assertEqual(self.s.marker.prior, math.inf)

    def test_new_invite_on_draining_association_is_answered_without_starting_call(self):
        self.s.reg_event(self.notice())
        self.s.cmds.closed = True
        self.s.cmds.queue = []
        self.s.cmds.take.return_value = None
        self.modem.read_sockets = lambda: []
        self.modem.read_timeout = lambda timeout: timeout
        self.modem.pending.append(transport.INVITE)
        with patch.object(self.s, 'incoming') as incoming:
            self.s.step(0)
        incoming.assert_not_called()
        self.assertTrue(self.sent[-1].startswith('SIP/2.0 480'))

    def active_mt(self, event, affected):
        offer = transport.Transport._dialog(self)
        m = self.modem
        del m.transactions  # The network fixture supplies the protected datagrams directly.
        inv = transport.INVITE[:-2] + (
            'From: <sip:caller@example.invalid>;tag=one\r\nTo: <' + AOR + '>\r\n'
            'Contact: <sip:caller@example.invalid>\r\nP-Called-Party-ID: <' + affected + '>\r\n\r\n' + offer
        )
        self.s.cmds.take.side_effect = lambda *words: (
            ('answer', '') if 'answer' in words and not service.co.media_start.called else None)
        self.modem.request = Mock(return_value='SIP/2.0 200 OK')
        sent = iter(['ack', 'notify', 'bye'])

        def packet(spis, _):
            step = next(sent)
            if step == 'ack':
                ok = next(msg for msg in self.sent if msg.startswith('SIP/2.0 200'))
                to = transport.ims.header(ok, 'To')
                msg = (transport.INVITE.replace('INVITE', 'ACK')[:-2] +
                       f'From: <sip:caller@example.invalid>;tag=one\r\nTo: {to}\r\n\r\n')
            elif step == 'notify':
                msg = self.notice(event)
            else:
                service.co.media_stop.assert_not_called()
                self.assertFalse(self.s.registered)
                self.next_ua.register.assert_not_called()
                self.assertEqual(self.s.binding_loss, event)
                msg = transport.INVITE.replace('INVITE', 'BYE')
            return next(iter(spis)), msg

        m.esp.recv = packet
        self.s.incoming(inv)
        service.co.media_stop.assert_called_once()
        return m.request.call_args

    def test_active_mt_explicit_own_deactivation_keeps_media_to_remote_bye(self):
        self.assertIsNone(self.active_mt('deactivated', AOR))
        service.say.assert_any_call('ended remote')

    def test_active_mt_explicit_own_rejection_sends_bye(self):
        result = self.active_mt('rejected', AOR)
        self.assertTrue(result.args[0].startswith('BYE '))
        self.assertFalse(self.s.registered)

    def test_active_mt_rejected_own_contact_leaves_other_identities_dialog_up(self):
        self.assertIsNone(self.active_mt('rejected', 'sip:other@example.invalid'))
        service.say.assert_any_call('ended remote')

    def test_multiple_public_identities_or_unconfirmed_list_leave_service_up(self):
        for fields in ('P-Associated-URI: <sip:other@example.invalid>, <' + AOR + '>',
                       'P-Associated-URI: <' + AOR + '>, <tel:+000>',
                       'P-Associated-URI: <' + AOR + '>\r\nP-Associated-URI: <sip:beta@example.invalid>',
                       'P-Associated-URI: <sip:other@example.invalid>', ''):
            with self.subTest(fields=fields):
                text = 'SIP/2.0 200 OK\r\n' + (fields + '\r\n' if fields else '') + 'Contact: ' + CONTACT + ';expires=600\r\n\r\n'
                self.s.set_lifetime(text)
                # A new subscription here models an independent network registration per row.
                self.events = self.s.subscription = service.Subscription(self.modem, AOR)
                self.events.tick(self.now)
                self.s.reg_event(self.notice('rejected'))
                self.assertTrue(self.s.registered)
                self.assertIsNone(self.s.binding_loss)

    def test_foreign_and_non_actionable_rows_preserve_registration(self):
        for idx, (event, options) in enumerate((('rejected', {'aor':'sip:foreign@example.invalid'}),
                                               ('deactivated', {'address':'sip:other@example.invalid'}),
                                               ('expired', {})), 1):
            self.s.reg_event(self.notice(event, idx, **options))
            self.assertTrue(self.s.registered)
            self.assertIsNone(self.s.binding_loss)

    def test_incomplete_or_ambiguous_notify_cannot_change_registration(self):
        notice = self.notice('rejected')
        for malformed in (notice.replace('Content-Length:', 'l: 7\r\nContent-Length:'),
                          notice.replace('Content-Length:', 'Content-Length: 1'),
                          notice.replace('Event: reg', 'Event: reg\r\no: other'),
                          notice.replace('Subscription-State: active', 'Subscription-State: pending\r\nSubscription-State: active')):
            self.s.reg_event(malformed)
            self.assertTrue(self.s.registered)
            self.assertTrue(self.sent[-1].startswith('SIP/2.0 400'))
        self.s.reg_event(notice)
        self.assertEqual(self.s.binding_loss, 'rejected')

    def test_repeated_deactivation_backoff_does_not_extend_old_socket_lifetime(self):
        self.s.deactivations = 4
        self.s.last_deactivation = self.now - 40
        self.s.reg_event(self.notice())
        self.now += service.NOTIFY_TRANSACTION_LIFE
        self.s.upkeep()
        self.assertIsNone(self.s.ims)
        self.next_ua.register.assert_not_called()
        self.now = self.s.next_initial
        self.s.upkeep()
        self.next_ua.register.assert_called_once()


if __name__ == '__main__':
    main()
