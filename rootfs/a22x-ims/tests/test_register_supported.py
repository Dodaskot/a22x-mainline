"""Exercise the actual REGISTER builder at each phase with the synthetic registrar."""
import unittest
import test_audio_feature as audio
import ims


class SupportedOptions(audio.RegistrationAudio):
    def verify_contacts(self):
        super().verify_contacts()
        for packet in self.plain + [row[0] for row in self.protected]:
            self.assertTrue(packet.startswith('REGISTER '))
            tags = [t.strip().lower() for h in ims.headers(packet, 'Supported') for t in h.split(',')]
            self.assertCountEqual(tags, ['path', 'sec-agree'])
            self.assertEqual(ims.header(packet, 'Require'), 'sec-agree')
            self.assertEqual(ims.header(packet, 'Proxy-Require'), 'sec-agree')


if __name__ == '__main__':
    unittest.main()
