"""Use the existing synthetic peer. No phone, SIP server, or live subscriber data."""
import re
import unittest
from unittest.mock import patch

from reg_event import Subscription
from reginfo import BindingDetail
from test_reg_event import Peer, final, notify
from test_reginfo import AOR, CONTACT, OTHER, contact, doc, reg

PREFIX = 'reg-event binding detail '
MATCH = 'reg-event first matched NOTIFY; own binding '
PATTERN = (r'content-type|empty|document|invalid-row|partial|full-(?:no-rows|'
           r'aor-(?:format|params|other|mixed)|no-contact|uri-(?:format|params|port|other|mixed))')


def cases():
    yield 'empty', ''
    yield 'document', '<broken>'
    yield 'document', doc('').replace('urn:ietf:params:xml:ns:reginfo', 'wrong')
    yield 'document', doc('', scope='unrecognized')
    yield 'document', doc('', version=-1)
    yield 'document', '<!DOCTYPE reginfo>' + doc('')
    yield 'invalid-row', doc(reg(contact() + contact()))
    yield 'invalid-row', doc(reg(contact(event='bad')))
    yield 'invalid-row', doc(reg(contact(), rid=''))
    yield 'partial', doc(reg(contact(state='terminated', event='deactivated')), 3, 'partial')
    yield 'full-no-rows', doc('')
    yield 'full-aor-format', doc(reg(contact(), 'tel:fixture'))
    yield 'full-aor-params', doc(reg(contact(), AOR+';user=phone'))
    yield 'full-aor-other', doc(reg(contact(), AOR.lower()))
    yield 'full-aor-mixed', doc(reg(contact(), AOR.lower()) + reg(contact(), 'tel:fixture', rid='r2'))
    yield 'full-no-contact', doc(reg())
    yield 'full-uri-format', doc(reg(contact('tel:fixture')))
    yield 'full-uri-format', doc(reg(contact('&lt;'+CONTACT+'&gt;')))
    yield 'full-uri-params', doc(reg(contact(CONTACT + ';transport=udp')))
    yield 'full-uri-params', doc(reg(contact(CONTACT + '?k=value')))
    yield 'full-uri-port', doc(reg(contact(OTHER)))
    yield 'full-uri-port', doc(reg(contact(CONTACT.rsplit(':', 1)[0])))
    yield 'full-uri-other', doc(reg(contact(CONTACT.lower())))
    yield 'full-uri-other', doc(reg(contact(CONTACT.replace('::1', '::2'))))
    yield 'full-uri-other', doc(reg(contact(CONTACT.replace('sip:', 'sips:'))))
    yield 'full-uri-mixed', doc(reg(contact(OTHER) + contact(CONTACT+';transport=udp', cid='c2')))
    yield 'full-uri-port', doc(reg(contact(OTHER, state='terminated', event='unregistered')))


def begin(cls=Subscription, callback=None):
    seen = []
    peer = Peer()
    sub = cls(peer, AOR, observe=seen.append if callback is None else callback)
    with patch('secrets.token_hex', side_effect=lambda n: 'a' * (2*n)):
        sub.tick(0)
    sub.handle(final(peer.sent[-1]), 1)
    return peer, sub, seen


def sequence(body, ctype='application/reginfo+xml'):
    peer, sub, seen = begin()
    steps = []
    first = notify(sub, body=body, content_type=ctype)
    loss = doc(reg(contact(state='terminated', event='deactivated')), version=6, scope='partial')
    for now, pkt in enumerate([first, first, notify(sub, cseq=2, body=doc(reg(contact()), version=5)),
                               notify(sub, cseq=3, body=loss)], 2):
        handled = sub.handle(pkt, now)
        steps.append((handled, sub.direction, sub.last_seq, sub.loss_event, sub.loss_reported))
    return steps


def expected(first='unknown', cseq=1):
    event = 'deactivated' if first == 'lost' else None
    initial = (True, first, cseq, event, first == 'lost')
    return [initial, initial, (True, 'active', 2, event, False), (True, 'lost', 3, 'deactivated', True)]


class Details(unittest.TestCase):
    def test_closed_vocabulary(self):
        expected = {reason for reason, _ in cases()} | {'content-type'}
        self.assertEqual(expected, {reason.value for reason in BindingDetail})
        self.assertTrue(all(re.fullmatch(PATTERN, reason) for reason in expected))
        peer, sub, seen = begin()
        sub._detail('untrusted')
        sub._detail(None)
        self.assertFalse(any(s.startswith(PREFIX) for s in seen))

    def test_first_unknown_and_duplicate(self):
        for i, (reason, body) in enumerate(cases()):
            with self.subTest(case=i):
                peer, sub, seen = begin()
                msg = notify(sub, body=body)
                self.assertTrue(sub.handle(msg, 2))
                self.assertTrue(sub.handle(msg, 3))
                self.assertEqual(seen, ['reg-event SUBSCRIBE started', 'reg-event SUBSCRIBE final 200',
                                        MATCH+'unknown', PREFIX+reason])
                self.assertTrue(all(s.startswith('SIP/2.0 200 ') for s in peer.answers))
                self.assertEqual(len(peer.answers), 2)
                self.assertEqual(sub.direction, 'unknown')
                self.assertIsNone(sub.loss_event)
                self.assertFalse(sub.loss_reported)

    def test_format_accepted_without_diagnostic(self):
        for body in [doc(reg(contact())), doc(reg(contact('SIP:Alice@[2001:0DB8:0:0:0:0:0:1]:5062'),
                                                 'SIP:Alice@EXAMPLE.INVALID')),
                     doc(reg(contact(OTHER) + contact(' '+CONTACT+' ', cid='c2'))),
                     doc(reg(contact(), 'tel:fixture') + reg(contact(), rid='r2'))]:
            peer, sub, seen = begin()
            sub.handle(notify(sub, body=body, content_type='Application/RegInfo+XML; charset=utf-8'), 2)
            self.assertEqual(seen[-1], MATCH+'active')
            self.assertIsNone(sub.report.detail)
            self.assertEqual(sub.direction, 'active')
            self.assertIsNone(sub.loss_event)

    def test_wrong_media_not_a_matched_notify(self):
        peer, sub, seen = begin()
        msg = notify(sub, content_type='text/fixture')
        sub.handle(msg, 2)
        sub.handle(msg, 3)
        self.assertTrue(all(s.startswith('SIP/2.0 415 ') for s in peer.answers))
        self.assertEqual(seen[2:], [PREFIX+'content-type'])
        self.assertFalse(sub.remote_tag)
        sub.handle(notify(sub, body=''), 4)
        self.assertEqual(seen[3:], [MATCH+'unknown', PREFIX+'empty'])
        self.assertIsNone(sub.loss_event)

    def test_foreign_invalid_and_duplicate_headers_are_not_classified(self):
        peer, sub, seen = begin()
        for msg in [notify(sub, call_id='different'), notify(sub, event='reg;id=other'),
                    notify(sub)[:-1], notify(sub).replace('Content-Type:', 'c: other\r\nContent-Type:')]:
            sub.handle(msg, 2)
        self.assertEqual(seen[2:], [])
        self.assertFalse(sub.remote_tag)
        self.assertIsNone(sub.loss_event)

    def test_detail_restarts_per_dialog(self):
        peer, sub, seen = begin()
        sub.handle(notify(sub, body=''), 2)
        sub.handle(notify(sub, cseq=2, body=doc(reg(contact(OTHER)))), 3)
        self.assertEqual(seen[2:], [MATCH+'unknown', PREFIX+'empty'])
        sub.handle(notify(sub, cseq=3, state='terminated;reason=timeout', body=''), 4)
        sub.tick(5)
        sub.handle(notify(sub, body=doc(reg(contact(OTHER)))), 6)
        self.assertEqual(seen[-2:], [MATCH+'unknown', PREFIX+'full-uri-port'])
        sub.handle(notify(sub, cseq=2, body=doc(reg(contact()), version=1)), 7)
        self.assertEqual(sub.direction, 'active')
        self.assertIsNone(sub.report.detail)

    def test_failing_diagnostic_does_not_break_resync(self):
        def observer(line):
            if line.startswith(PREFIX):
                raise OSError()
        peer, sub, seen = begin(callback=observer)
        sub.handle(notify(sub, body=doc('', scope='partial')), 2)
        self.assertEqual(sub.direction, 'unknown')
        self.assertIsNone(sub.loss_event)
        self.assertEqual(sub.deadline, 7)

    def test_duplicates_resync_and_explicit_deactivation(self):
        for i, (_, body) in enumerate(cases()):
            with self.subTest(case=i):
                self.assertEqual(sequence(body), expected())
        self.assertEqual(sequence(doc(reg(contact())), 'text/fixture'), expected(cseq=-1))
        self.assertEqual(sequence(doc(reg(contact()))), expected('active'))
        ended = doc(reg(contact(state='terminated', event='deactivated')))
        self.assertEqual(sequence(ended), expected('lost'))


if __name__ == '__main__':
    unittest.main()
