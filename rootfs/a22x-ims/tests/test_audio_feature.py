"""Verify the RFC 3840 audio capability on initial and later IMS requests."""
import unittest
import test_register_via as via
import ims


class RegistrationAudio(unittest.TestCase):
    def setUp(self):
        via.RegisterPorts.setUp(self)

    def verify_contacts(self):
        messages = self.plain + [row[0] for row in self.protected]
        self.assertGreaterEqual(len(messages), 2)
        for msg in messages:
            self.assertEqual(len(ims.headers(msg, 'Contact')), 1)
            address, caps = ims.header(msg, 'Contact').split('>', 1)
            self.assertNotIn(';', address)
            self.assertEqual(caps.split(';').count('audio'), 1)
            self.assertIn('3gpp-service.ims.icsi.mmtel"', caps)
            self.assertNotIn('smsip', caps)
            self.assertNotIn('video', caps)
        self.assertEqual(len({ims.header(msg, 'Contact') for msg in messages}), 1)

    def test_initial(self):
        self.ua.register()
        self.verify_contacts()

    def test_renew(self):
        self.ua.register()
        self.ua.refresh()
        self.verify_contacts()

    def test_challenge(self):
        self.ua.register()
        self.registrar.challenge_next = True
        self.ua.refresh()
        self.verify_contacts()

    def test_stop(self):
        self.ua.register()
        self.assertTrue(self.ua.deregister())
        self.verify_contacts()

    def test_challenged_stop(self):
        self.ua.register()
        self.registrar.challenge_next = True
        self.assertTrue(self.ua.deregister())
        self.verify_contacts()


class Echo(unittest.TestCase):
    def check(self, params, expected, other='', match='unknown'):
        seen = []
        own = '<sip:fixture@[2001:db8::1]:5062>'
        msg = 'SIP/2.0 200 OK\r\nContact: ' + own + params + ';expires=600\r\n' + other + '\r\n'
        self.assertEqual(ims.binding_lifetime(msg,own+';audio',7200,observe=seen.append),600)
        self.assertEqual(seen[-1], 'registration audio_echo='+expected+' peer_user_match='+match)

    def test_echo(self):
        self.check(';Audio', 'bare')
        self.check(';audio="true"', 'parameter')
        self.check(';audio;audio', 'ambiguous')

    def test_quotes_and_duplicates(self):
        self.check(';foo="bar;audio;etc"', 'absent')
        self.check(';audio','ambiguous','Contact: <sip:fixture@[2001:db8::1]:5062>;expires=600\r\n')

    def test_single_other(self):
        self.check(';audio','bare','Contact: <sip:fixture@[2001:db8::2]:5062>;expires=300\r\n','yes')
        self.check('','absent','Contact: <sip:another@[2001:db8::2]:5062>;audio;expires=300\r\n','no')

    def test_ambiguous_other(self):
        self.check(';audio', 'bare', 'Contact: <sip:fixture@[2001:db8::2]:5062>;expires=300\r\n'*2)
        self.check(';audio', 'bare', 'Contact: <sip:opaque@example.invalid>;expires=300\r\n')


if __name__ == '__main__':
    unittest.main()
