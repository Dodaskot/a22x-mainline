"""Verify the integrated candidate's handling of synthetic REGISTER results."""
import contextlib
from base64 import b64encode
import io
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import a22x_ims as service
import ims

OWN = '<sip:terminal@[2001:db8::1]:5062>'
NEW = '<sip:terminal@[2001:db8::1]:5072>'
OTHER = '<sip:elsewhere@[2001:db8::1]:5062>'


def ok(*fields):
    return '\r\n'.join(('SIP/2.0 200 OK', *fields, '', ''))


class ContactBinding(unittest.TestCase):
    def setUp(self):
        tmp = self.enterContext(tempfile.TemporaryDirectory())
        self.enterContext(mock.patch.object(service, 'MARK', str(Path(tmp) / 'marker')))
        self.output = io.StringIO()
        self.enterContext(contextlib.redirect_stdout(self.output))

    def grant(self, response, contact=OWN, seconds=7200):
        return ims.binding_lifetime(response, contact, seconds)

    def test_second_header_owns_different_expiry(self):
        response = ok('Contact: %s;expires=7100' % OTHER, 'Contact: %s;expires=400' % OWN)
        self.assertEqual(self.grant(response), 400)
        self.assertEqual(self.output.getvalue().strip(), 'registration bindings: local=1 other=1')

    def test_folded_compact_header_with_quoted_commas_and_false_expiry(self):
        response = ok('m: "display, one" %s;expires=400,' % OTHER,
                      '  %s;+example="entry,;expires=999";EXPIRES = 150' % OWN)
        self.assertEqual(self.grant(response), 150)

    def test_expanded_ipv6_and_global_lifetime_for_own_uri(self):
        response = ok('Contact: SIP:terminal@[2001:0DB8:0:0:0:0:0:1]:5062', 'Expires: 321')
        self.assertEqual(self.grant(response), 321)

    def test_only_other_or_no_binding_cannot_confirm_positive(self):
        for response in (ok(), ok('Expires: 7200'), ok('Contact: %s;expires=7190' % OTHER),
                         ok('Contact: %s;expires=7190' % NEW)):
            with self.subTest(), self.assertRaisesRegex(ValueError, 'missing or expired'):
                self.grant(response)

    def test_invalid_or_unreported_lifetime_cannot_confirm_positive(self):
        for tail in ('', ';expires=NaN', ';expires=-1', ';expires=1x'):
            with self.subTest(), self.assertRaisesRegex(ValueError, 'expiry missing or invalid'):
                self.grant(ok('Contact: %s%s' % (OWN, tail)))

    def test_own_zero_beats_other_external_positive(self):
        response = ok('Contact: %s;expires=700, %s;expires=0' % (OTHER, OWN), 'Expires: 700')
        with self.assertRaisesRegex(ValueError, 'missing or expired'):
            self.grant(response)
        self.assertEqual(self.grant(response, seconds=0), 0)

    def test_withdraw_accepts_other_remaining_bindings(self):
        self.assertEqual(self.grant(ok('Contact: %s;expires=300' % OTHER), seconds=0), 0)
        self.assertEqual(self.grant(ok(), seconds=0), 0)

    def test_withdraw_rejects_own_still_bound(self):
        response = ok('Contact: %s;expires=0, %s;expires=400' % (OTHER, OWN))
        with self.assertRaisesRegex(ValueError, 'still active'):
            self.grant(response, seconds=0)

    def test_annotated_local_uri_cannot_silently_confirm_withdrawal(self):
        response = ok('Contact: %s;expires=200' % OWN.replace('>', ';x-example>'))
        with self.assertRaisesRegex(ValueError, 'URI parameters unconfirmed'):
            self.grant(response, seconds=0)

    def test_refresh_uses_port_of_current_association(self):
        svc = service.Service(mock.Mock())
        svc.ims = mock.Mock()
        svc.ims.refresh.return_value = ok('Contact: %s;expires=7100, %s;expires=2400' % (OWN, NEW))
        svc.ims.contact.return_value = NEW
        with mock.patch.object(service, 'elapsed', return_value=100), mock.patch.object(service, 'log'):
            svc.refresh()
        self.assertEqual(svc.refresh_at, 1300)

    def test_refresh_withdraw_plain_200_runs_verification(self):
        ua = ims.Ims.__new__(ims.Ims)
        ua.pc, ua.ps, ua.server = 5061, 5062, 'mock'
        ua.contact = mock.Mock(return_value=OWN)
        ua.authorization = mock.Mock(return_value='')
        ua._register = mock.Mock(return_value='request')
        ua.request = mock.Mock(return_value=ok('Contact: %s;expires=340' % OWN))
        with self.assertRaisesRegex(ValueError, 'still active'):
            ua.refresh(0)

    def test_challenged_withdrawal_checks_old_port_after_port_rotation(self):
        ua = ims.Ims.__new__(ims.Ims)
        ua.pc, ua.ps, ua.me, ua.pcscf, ua.impu = 5071, 5072, '2001:db8::1', '2001:db8::2', 'sip:test'
        ua.client = 'synthetic'
        ua.contact = mock.Mock(return_value=NEW)
        ua.authorization = mock.Mock(return_value='')
        ua._register = mock.Mock(return_value='request')
        ua.request = mock.Mock(return_value=ok('Contact: %s;expires=200' % OWN))
        nonce = b64encode(bytes(32)).decode()
        challenge = '\r\n'.join(('SIP/2.0 401 Challenge',
                                'WWW-Authenticate: Digest realm="test", nonce="%s"' % nonce,
                                'Security-Server: test;spi-c=1;spi-s=2;port-c=3;port-s=4', '', ''))
        with (mock.patch.object(ims, 'Esp'), mock.patch.object(ims, 'aka', return_value=(b'x', b'y', b'z')),
              self.assertRaisesRegex(ValueError, 'still active')):
            ua._complete(challenge, 0, OWN)
        self.assertEqual(ua._register.call_args.args[-1], OWN)


if __name__ == '__main__':
    unittest.main()
