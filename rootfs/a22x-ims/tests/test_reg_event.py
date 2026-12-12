"""The peer only exchanges in-memory SIP text built with reserved fixture addresses."""
import math
import unittest

from ims import header
from reg_event import Subscription
from test_reginfo import AOR, CONTACT, contact, doc, ended, reg


class Peer:
    me = '2001:db8::1'
    pc = 5061
    ps = 5062
    routes = ['<sip:first.example.invalid;lr>']
    server = 'ipsec-3gpp'
    def __init__(self):
        self.sent, self.answers = [], []
    def contact(self):
        return '<' + CONTACT + '>;+g.3gpp.icsi-ref="fixture"'
    def send(self, msg):
        self.sent.append(msg)
    def answer(self, msg):
        self.answers.append(msg)


def final(req, code=200, extra='Expires: 800\r\n', tag='peer'):
    return (f'SIP/2.0 {code} test\r\nVia: {header(req,"Via")}\r\n'
            f'From: {header(req,"From")}\r\nTo: <{AOR}>;tag={tag}\r\n'
            f'Call-ID: {header(req,"Call-ID")}\r\nCSeq: {header(req,"CSeq")}\r\n'
            +extra+'Content-Length: 0\r\n\r\n')


def notify(sub, cseq=1, body=None, state='active;expires=720', tag='peer', event='reg', call_id=None,
           content_type='application/reginfo+xml', routes=''):
    body = doc(reg(contact())) if body is None else body
    return (f'NOTIFY {CONTACT} SIP/2.0\r\nVia: SIP/2.0/UDP px.invalid;branch=z9hG4bK{cseq}\r\n'
            f'From: <{AOR}>;tag={tag}\r\nTo: <{AOR}>;tag={sub.local_tag}\r\n'
            f'Call-ID: {sub.call_id if call_id is None else call_id}\r\nCSeq: {cseq} NOTIFY\r\n'
            f'Event: {event}\r\nSubscription-State: {state}\r\nContact: <sip:remote.example.invalid>\r\n'
            +routes+f'Content-Type: {content_type}\r\nContent-Length: {len(body)}\r\n\r\n'+body)


class Scenarios(unittest.TestCase):
    def setUp(self):
        self.peer = Peer()
        self.s = Subscription(self.peer, AOR)
        self.s.tick(0)
        self.first = self.peer.sent[-1]

    def test_initial_subscribe_on_service_route_and_unchanged_retransmission(self):
        self.assertTrue(self.first.startswith(f'SUBSCRIBE {AOR} SIP/2.0'))
        self.assertEqual(header(self.first,'Expires'), '600000')
        self.assertEqual(header(self.first,'Event'), 'reg')
        self.assertEqual(header(self.first,'Route'), self.peer.routes[0])
        self.assertEqual(header(self.first,'Contact'), '<'+CONTACT+'>')
        self.s.tick(.2)
        self.s.tick(.5)
        self.assertEqual(self.peer.sent, [self.first,self.first])

    def test_pending_invite_and_register_final_are_other_transactions(self):
        self.assertFalse(self.s.handle('INVITE '+CONTACT+' SIP/2.0\r\n\r\n',.1))
        self.assertFalse(self.s.handle(final(self.first).replace(' SUBSCRIBE',' REGISTER'),.2))
        self.assertEqual(self.s.pending,self.first)

    def test_early_notify_and_own_registration(self):
        self.assertTrue(self.s.handle(notify(self.s),1))
        self.assertEqual(self.s.direction,'active')
        self.assertTrue(self.s.handle(final(self.first,extra='Expires: 8000\r\n'),2))
        self.assertEqual(self.s.deadline,361)
        self.s.tick(361)
        req=self.peer.sent[-1]
        self.assertTrue(req.startswith('SUBSCRIBE sip:remote.example.invalid '))
        self.assertEqual(header(req,'To'),f'<{AOR}>;tag=peer')
        self.assertEqual(header(req,'CSeq'),'2 SUBSCRIBE')
        self.assertEqual(header(req,'Call-ID'),header(self.first,'Call-ID'))

    def test_post_response_notify_routes_used_in_received_order(self):
        self.s.handle(final(self.first),1)
        routes='Record-Route: <sip:r1.invalid;lr>,<sip:r2.invalid;lr>\r\n'
        self.s.handle(notify(self.s,routes=routes),2)
        self.s.close(3)
        closed=self.peer.sent[-1]
        self.assertLess(closed.index('r1.invalid'),closed.index('r2.invalid'))
        self.assertEqual(header(closed,'Expires'),'0')
        self.assertEqual(self.s.deadline, math.inf)

    def test_subscribe_before_notify_timeout_does_not_authorize_ims_loss(self):
        self.s.handle(final(self.first),1)
        self.s.tick(32)
        self.assertEqual(self.s.direction,'unknown')
        self.assertGreater(self.s.deadline,32)
        self.assertTrue(math.isfinite(self.s.deadline))

    def test_only_own_explicit_loss_changes_evidence(self):
        self.s.handle(notify(self.s),1)
        self.s.handle(final(self.first),2)
        self.s.handle(notify(self.s,cseq=2,body=doc(reg(ended()),version=1,scope='partial')),10)
        self.assertEqual(self.s.direction,'lost')
        self.assertEqual(len(self.peer.sent),1)

    def test_fork_and_foreign_event_id_do_not_apply_expiry(self):
        self.s.handle(notify(self.s),1)
        for args in ({'tag':'other'}, {'event':'reg;id=other'}, {'call_id':'other'}):
            self.s.handle(notify(self.s,cseq=2,body=doc(reg(ended()),version=1),**args),2)
            self.assertTrue(self.peer.answers[-1].startswith('SIP/2.0 481 '))
        self.assertEqual(self.s.direction,'active')

    def test_unsupported_retry_after_and_minimum_expires(self):
        self.s.handle(final(self.first,489),1)
        self.s.tick(10000000)
        self.assertEqual(len(self.peer.sent),1)
        self.setUp()
        self.s.handle(final(self.first,503,'Retry-After: 80\r\n'),1)
        self.assertEqual(self.s.deadline,81)
        self.s.tick(81)
        second=self.peer.sent[-1]
        self.assertNotEqual(header(second,'Call-ID'),header(self.first,'Call-ID'))
        self.s.handle(final(second,423,'Min-Expires: 700000\r\n'),82)
        self.s.tick(83)
        self.assertEqual(header(self.peer.sent[-1],'Expires'),'700000')

    def test_repeated_notify_no_duplicate_effect(self):
        msg=notify(self.s)
        self.s.handle(msg,1)
        self.s.handle(msg,2)
        self.assertEqual(self.peer.answers[0],self.peer.answers[1])
        self.assertEqual(self.s.last_seq,1)
        self.s.handle(notify(self.s,cseq=2,content_type='text/plain'),3)
        self.assertTrue(self.peer.answers[-1].startswith('SIP/2.0 415 '))

    def test_subscription_end_and_registration_end_are_independent(self):
        self.s.handle(notify(self.s),1)
        self.s.handle(final(self.first),2)
        self.s.handle(notify(self.s,cseq=2,state='terminated;reason=probation;retry-after=90',
                             body=doc(reg(ended()),version=1,scope='partial')),10)
        self.assertEqual(self.s.direction,'lost')
        self.assertEqual(self.s.deadline,100)
        self.setUp()
        self.s.handle(notify(self.s),1)
        self.s.handle(notify(self.s,cseq=2,state='terminated;reason=deactivated',body=''),2)
        self.assertEqual(self.s.direction,'unknown')
        self.assertEqual(self.s.deadline,3)

    def test_protected_via_advertises_receive_port_and_logs_only_allowlisted_outcomes(self):
        observations=[]
        sub=Subscription(self.peer,AOR,observe=observations.append)
        sub.tick(0)
        first=self.peer.sent[-1]
        self.assertIn(f']:{self.peer.ps};',header(first,'Via'))
        self.assertNotIn(f']:{self.peer.pc};',header(first,'Via'))
        sub.tick(.5)
        sub.handle(notify(sub, body=''),1)
        sub.handle(notify(sub,cseq=2,body=''),2)
        sub.handle(final(first),3)
        self.assertEqual(observations,['reg-event SUBSCRIBE started',
                                     'reg-event first matched NOTIFY; own binding unknown',
                                     'reg-event binding detail empty',
                                     'reg-event SUBSCRIBE final 200'])
        unsupported=Subscription(self.peer,AOR,observe=observations.append)
        unsupported.tick(4)
        unsupported.handle(final(self.peer.sent[-1],489),5)
        self.assertEqual(observations[-2:],['reg-event SUBSCRIBE started','reg-event SUBSCRIBE final 489'])

    def test_no_default_sip_aor(self):
        sub=Subscription(self.peer,'tel:000')
        sub.tick(0)
        self.assertEqual(sub.deadline,math.inf)
        self.assertEqual(len(self.peer.sent),1)


if __name__ == '__main__':
    unittest.main()
