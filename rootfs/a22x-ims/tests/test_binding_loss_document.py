"""Network deregistration reason delivery using a private, in-process reg-event peer."""
import unittest

from reg_event import Subscription
from test_reg_event import Peer, notify
from test_reginfo import AOR, CONTACT, OTHER, contact, doc, reg


def terminated(event='deactivated', target=CONTACT, cid='c1'):
    extra = 'retry-after="30"' if event == 'probation' else ''
    return contact(target, cid, 'terminated', event, extra)


class ReasonTests(unittest.TestCase):
    def setUp(self):
        self.link = Peer()
        self.sub = Subscription(self.link, AOR)
        self.sub.tick(0)
        self.seq = 0

    def deliver(self, rows, version=0, scope='full', **options):
        self.seq += 1
        message = notify(self.sub, self.seq, doc(rows, version, scope), **options)
        self.assertTrue(self.sub.handle(message, self.seq))
        value = self.sub.loss_event
        self.sub.loss_event = None
        return value

    def test_exact_three_reasons(self):
        for state in ('active', 'terminated'):
            for event in ('unregistered', 'rejected', 'deactivated'):
                with self.subTest(state=state, event=event):
                    self.setUp()
                    self.assertEqual(self.deliver(reg(terminated(event), state=state)), event)

    def test_foreign_only_does_not_remove_ours(self):
        self.deliver(reg(contact()))
        self.assertIsNone(self.deliver(reg(terminated('rejected', OTHER, 'other')), 1, 'partial'))
        self.assertIsNone(self.deliver(reg(terminated('rejected'), aor='sip:other@example.invalid'),
                                       2, 'partial'))
        self.assertIsNone(self.deliver(reg(''), 3))

    def test_foreign_live_contact_and_explicit_own_termination(self):
        self.assertEqual(self.deliver(reg(contact(OTHER, 'other') + terminated())), 'deactivated')

    def test_conflicting_or_still_live_matching_rows(self):
        self.assertIsNone(self.deliver(reg(terminated() + terminated('rejected', cid='c2'))))
        self.assertIsNone(self.deliver(reg(contact() + terminated('rejected', cid='c2')), 1))
        self.assertIsNone(self.deliver(reg(terminated('rejected', cid='c2')), 2, 'partial'))

    def test_first_partial_gap_replay_and_new_full(self):
        self.assertIsNone(self.deliver(reg(terminated()), 0, 'partial'))
        self.assertIsNone(self.deliver(reg(contact()), 2))
        self.assertIsNone(self.deliver(reg(terminated()), 4, 'partial'))
        self.assertIsNone(self.deliver(reg(terminated()), 5, 'partial'))
        self.assertIsNone(self.deliver(reg(terminated()), 3))
        self.assertEqual(self.deliver(reg(terminated()), 6), 'deactivated')
        self.assertIsNone(self.deliver(reg(terminated()), 6))

    def test_one_loss_until_explicit_active(self):
        self.assertEqual(self.deliver(reg(terminated())), 'deactivated')
        self.assertIsNone(self.deliver(reg(terminated()), 1))
        self.assertIsNone(self.deliver(reg(''), 2))
        self.assertIsNone(self.deliver(reg(terminated()), 3))
        self.assertIsNone(self.deliver(reg(contact()), 4))
        self.assertEqual(self.deliver(reg(terminated('rejected')), 5, 'partial'), 'rejected')

    def test_retransmission_and_stale_dialog(self):
        msg = notify(self.sub, body=doc(reg(terminated())))
        self.sub.handle(msg, 1)
        self.assertEqual(self.sub.loss_event, 'deactivated')
        self.sub.loss_event = None
        self.sub.handle(msg, 2)
        self.assertIsNone(self.sub.loss_event)
        self.assertEqual(len(self.link.answers), 2)
        self.assertIsNone(self.deliver(reg(terminated('rejected')), 3, call_id='different'))

    def test_pending_header_unsupported_event_and_missing_body(self):
        self.assertIsNone(self.deliver(reg(terminated()), state='pending;expires=60'))
        self.assertIsNone(self.deliver(reg(terminated('expired')), 1))
        self.assertIsNone(self.deliver(reg(terminated('probation')), 2))
        self.assertIsNone(self.deliver(reg(terminated(), state='init'), 3))
        self.assertIsNone(self.deliver('', 4, state='terminated;reason=rejected'))

    def test_explicit_cause_survives_terminal_subscription(self):
        self.assertEqual(self.deliver(reg(terminated()), state='terminated;reason=rejected'), 'deactivated')
        self.assertEqual(self.sub.call_id, '')

    def test_new_dialog_same_loss_not_republished(self):
        self.assertEqual(self.deliver(reg(terminated()), state='terminated;reason=timeout'), 'deactivated')
        self.sub.tick(self.sub.deadline)
        self.assertIsNone(self.deliver(reg(terminated())))
        self.assertIsNone(self.deliver(reg(contact()), 1))
        self.assertEqual(self.deliver(reg(terminated('unregistered')), 2), 'unregistered')

    def test_malformed_no_event_and_version_atomic(self):
        self.assertIsNone(self.deliver(reg(contact())))
        self.assertIsNone(self.deliver(reg(terminated() + '<contact/>'), 1, 'partial'))
        self.assertEqual(self.deliver(reg(terminated()), 1, 'partial'), 'deactivated')


if __name__ == '__main__':
    unittest.main()
