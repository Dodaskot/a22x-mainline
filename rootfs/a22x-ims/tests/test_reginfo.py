import unittest

from reginfo import MAX_BYTES, RegInfo


AOR = 'sip:Alice@example.invalid'
CONTACT = 'sip:Alice@[2001:db8::1]:5062'
OTHER = 'sip:Alice@[2001:db8::1]:5072'


def contact(uri=CONTACT, cid='c1', state='active', event='registered', extra=''):
    return (f'<contact id="{cid}" state="{state}" event="{event}" {extra}>'
            f'<uri>{uri}</uri></contact>')


def reg(c='', aor=AOR, rid='r1', state='active'):
    return f'<registration id="{rid}" aor="{aor}" state="{state}">{c}</registration>'


def doc(content, version=0, scope='full'):
    return (f'<reginfo xmlns="urn:ietf:params:xml:ns:reginfo" version="{version}"'
            f' state="{scope}">{content}</reginfo>')


def ended(uri=CONTACT, cid='c1'):
    return contact(uri, cid, 'terminated', 'expired')


class DocumentTests(unittest.TestCase):
    def setUp(self):
        self.tracker = RegInfo(AOR, CONTACT)

    def start(self):
        self.assertEqual(self.tracker.apply(doc(reg(contact()))), 'active')

    def test_explicit_loss_only_for_own_contact(self):
        self.start()
        self.assertEqual(self.tracker.apply(doc(reg(ended(OTHER, 'other')), 1, 'partial')), 'unchanged')
        self.assertEqual(self.tracker.apply(doc(reg(ended()), 2, 'partial')), 'lost')

    def test_different_aor_or_endpoint_does_not_match(self):
        for uri in (OTHER, CONTACT + ';transport=tcp', CONTACT[:-5], CONTACT.replace('Alice', 'alice'),
                    CONTACT.replace('::1', '::2')):
            with self.subTest(uri=uri):
                self.assertEqual(RegInfo(AOR, CONTACT).apply(doc(reg(ended(uri)))), 'unknown')
        for aor in ('sip:alice@example.invalid', 'sip:Alice@foreign.invalid'):
            self.assertEqual(RegInfo(AOR, CONTACT).apply(doc(reg(ended(), aor))), 'unknown')

    def test_registration_with_same_id_for_another_aor(self):
        self.start()
        self.assertEqual(self.tracker.apply(doc(reg(ended(), 'sip:other@example.invalid'), 1, 'partial')),
                         'unchanged')
        self.assertEqual(self.tracker.active, {('r1', 'c1')})

    def test_ipv6_and_dns_host_normalization(self):
        address = 'SIP:Alice@[2001:0DB8:0:0:0:0:0:1]:5062'
        self.assertEqual(self.tracker.apply(doc(reg(contact(address), AOR.upper().replace('ALICE', 'Alice')))),
                         'active')

    def test_first_partial_requires_full(self):
        self.assertEqual(self.tracker.apply(doc(reg(ended()), 4, 'partial')), 'resync')
        self.assertEqual(self.tracker.apply(doc(reg(contact()), 5, 'partial')), 'resync')
        self.assertEqual(self.tracker.apply(doc(reg(contact()), 6)), 'active')

    def test_gap_resync_stale_and_duplicate_are_ignored(self):
        self.start()
        self.assertEqual(self.tracker.apply(doc(reg(ended()), 3, 'partial')), 'resync')
        self.assertEqual(self.tracker.apply(doc(reg(ended()), 2)), 'unchanged')
        self.assertEqual(self.tracker.apply(doc(reg(contact()), 4)), 'active')
        self.assertEqual(self.tracker.apply(doc(reg(ended()), 4)), 'unchanged')

    def test_missing_own_row_is_never_an_explicit_loss(self):
        self.start()
        for index, content in enumerate(('', reg(''), reg(ended(OTHER)), reg('', state='terminated')), 1):
            self.assertEqual(self.tracker.apply(doc(content, index)), 'unknown')
        self.assertFalse(self.tracker.active)

    def test_multiple_active_rows(self):
        self.assertEqual(self.tracker.apply(doc(reg(contact() + contact(cid='c2')))), 'active')
        self.assertEqual(self.tracker.apply(doc(reg(ended()), 1, 'partial')), 'active')
        self.assertEqual(self.tracker.apply(doc(reg(ended(cid='c2')), 2, 'partial')), 'lost')

    def test_foreign_state_cannot_close_a_known_row_by_id(self):
        self.start()
        self.assertEqual(self.tracker.apply(doc(reg(ended(OTHER)), 1, 'partial')), 'unknown')
        self.assertEqual(self.tracker.active, {('r1', 'c1')})

    def test_unknown_xml_and_malformed_rows_do_not_commit_loss(self):
        self.start()
        for content in (reg(ended() + ended()), reg(ended()) + reg(''),
                        reg(ended()) + reg('', rid='another-id'),
                        reg(ended() + '<contact id="x"/>'),
                        reg(contact(state='active', event='expired')), reg(ended().replace('<uri>', '<bad>')),
                        reg(contact(event='shortened')), reg(contact(state='terminated', event='probation'))):
            with self.subTest(content=content):
                self.assertEqual(self.tracker.apply(doc(content, 1, 'partial')), 'unknown')
                self.assertEqual(self.tracker.version, 0)
        self.assertEqual(self.tracker.apply(doc(reg(ended()), 1, 'partial')), 'lost')

    def test_namespaces_extensions_and_limits(self):
        valid = doc(reg(contact()) + '<extra xmlns="urn:other"/>')
        self.assertEqual(self.tracker.apply(valid.encode()), 'active')
        for body in (valid.replace('urn:ietf:params:xml:ns:reginfo', 'urn:other'),
                     b'\xff', '<!DOCTYPE reginfo>' + valid, valid.encode('utf-16'),
                     b'x' * (MAX_BYTES + 1), '<reginfo/>', object()):
            self.assertEqual(self.tracker.apply(body), 'unknown')

    def test_invalid_expected_uri(self):
        for uri in ('', 'sip:x@[not-ipv6]:5060', 'sip:x@[::1]:70000'):
            with self.assertRaises(ValueError):
                RegInfo(AOR, uri)

    def test_version_fits_in_32_bits(self):
        self.assertEqual(self.tracker.apply(doc(reg(ended()), 4294967296)), 'unknown')
        self.assertEqual(self.tracker.apply(doc(reg(contact()), 4294967295)), 'active')


if __name__ == '__main__':
    unittest.main()
