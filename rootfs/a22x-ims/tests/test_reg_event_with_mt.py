"""Exercise the combined reg-event, corrected Via and nonblocking refresh changes."""
from contextlib import ExitStack
import re
import unittest

from test_refresh_mt import A, Fixture, I, response


def notification(sub, seq):
    aor = sub.aor
    return (f'NOTIFY {aor} SIP/2.0\r\n'
            f'Via: SIP/2.0/UDP peer.example.invalid;branch=z9hG4bK-notify{seq}\r\n'
            f'From: <{aor}>;tag=peer\r\nTo: <{aor}>;tag={sub.local_tag}\r\n'
            f'Call-ID: {sub.call_id}\r\nCSeq: {seq} NOTIFY\r\nEvent: reg\r\n'
            'Contact: <sip:registrar@example.invalid>\r\n'
            'Subscription-State: active;expires=600\r\nContent-Length: 0\r\n\r\n')


@unittest.skipUnless(hasattr(A.Service, 'reg_event'), 'requires the combined reg-event variant')
class SubscriptionAndCall(unittest.TestCase):
    def test_notify_incoming_call_and_register_share_single_reader(self):
        from reg_event import Subscription
        with ExitStack() as stack:
            fixture = Fixture(stack, 'rekey-old')
            service, peer = fixture.service, fixture.peer
            sub = service.subscription = Subscription(service.ims, service.ims.impu)
            service.ims.reg_handler = service.reg_event
            send = peer.send
            repeat_at = []

            def observe(packet):
                send(packet)
                if packet.message.startswith('SUBSCRIBE '):
                    final = response(packet.message, 200, 'Expires: 600\r\n')
                    final = re.sub(r'(?m)^To: ([^\r]+)', r'To: \1;tag=peer', final)
                    peer.schedule('old', .001, final)
                elif packet.message.startswith('REGISTER ') and packet.leg == 'new':
                    peer.schedule('old', .025, notification(sub, 1))
                    peer.schedule('new', .035, notification(sub, 2))
                    peer.schedule('new', .40, notification(sub, 2))
                    repeat_at.append(fixture.clock.now + .40)

            peer.send = observe
            service.tick_reg_events()
            fixture.run()

            rings = peer.replies('INVITE', 180)
            self.assertEqual(len(rings), 1)
            self.assertLess(rings[0].at, peer.final_received)
            self.assertEqual(sum(event[0] == 'incoming' for event in fixture.events), 1)
            self.assertEqual(sub.last_seq, 2)
            facts = [(I.header(p.message, 'CSeq'), p.leg, p.at) for p in peer.replies('NOTIFY', 200)]
            self.assertEqual([(seq, leg) for seq, leg, at in facts], [('1 NOTIFY', 'old'), ('2 NOTIFY', 'new')])
            self.assertLess(facts[0][2], peer.final_received)
            self.assertGreaterEqual(facts[1][2], repeat_at[0])
            self.assertEqual([life for at, life in fixture.renewals], [600])
            registers = [p for p in peer.sent if p.message.startswith('REGISTER ')]
            self.assertEqual([p.leg for p in registers], ['old', 'new'])
            self.assertTrue(all(']:5062;' in I.header(p.message, 'Via') for p in registers))


if __name__ == '__main__':
    unittest.main()
