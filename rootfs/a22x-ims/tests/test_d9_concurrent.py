"""USSI with simultaneous renewal, re-registration and voice on the D13 synthetic peer."""
from contextlib import ExitStack
import unittest
from unittest.mock import patch

from test_d9_ussi import A, I, DIAL, RESULT, MENU, TEST_NET, reply, signal
from test_refresh_mt import Fixture

TOKEN = '1234567890abcdef'


class Concurrent(unittest.TestCase):
    def setup_peer(self, case):
        stack = self.enterContext(ExitStack())
        fixture = Fixture(stack,case)
        original_say = A.say
        ussi = []

        def observe(*words):
            if words[0] == 'ussi':
                ussi.append(words)
            else:
                original_say(*words)

        stack.enter_context(patch.object(A,'say',observe))
        stack.enter_context(patch.object(A.co,'pani_header',return_value=''))
        stack.enter_context(patch.dict(A.co.M,{'ussi_by_plmn':{TEST_NET:'exempt'}}))
        s = fixture.service
        s.ussi.registered()
        self.assertTrue(s.ussi.cookie)
        self.cookie = s.ussi.cookie
        s.cmds.queue.append(('ussi','start %s %s 130000 %s' % (self.cookie,TOKEN,A.ussi_encode(DIAL))))
        s.ussi.control()
        self.assertIsNotNone(s.ussi.active)
        invite = s.ussi.active.invite
        self.assertEqual(len(fixture.peer.sent),1)
        self.assertEqual(fixture.peer.sent[0].message,invite)
        fixture.ussi = ussi
        return fixture, invite

    def test_incoming_answered_and_registration_refreshed_during_ussi(self):
        f, invite = self.setup_peer('old-answer')
        p = f.peer
        p.schedule('old',.05,reply(invite))
        p.schedule('old',.35,signal(invite,'BYE',body=A.ussi_xml(RESULT)))
        f.run()
        self.assertIn(['active'],f.events)
        self.assertIn(['ended','remote'],f.events)
        self.assertEqual(A.co.media_start.call_count,1)
        self.assertEqual(A.co.media_stop.call_count,1)
        self.assertEqual([life for when,life in f.renewals],[600])
        self.assertEqual(f.service.ussi.cookie,self.cookie)
        self.assertEqual(f.ussi[-1],('ussi',TOKEN,'result',A.ussi_encode(RESULT)))
        self.assertEqual(len(p.replies('BYE',200)),2)
        self.assertTrue(f.service.registered)

    def test_new_association_keeps_pending_ussi_separate_from_voice(self):
        f, invite = self.setup_peer('rekey-old')
        p = f.peer
        p.schedule('old',.18,reply(invite))
        # The new leg is named only after the actual REGISTER has offered it.
        f.service.upkeep()
        self.assertIn('new',p.inbound_spi)
        p.schedule('new',.32,signal(invite,'BYE',body=A.ussi_xml(RESULT)))
        f.run()
        self.assertTrue(f.service.registered)
        self.assertEqual(f.service.ussi.cookie,self.cookie)
        self.assertEqual([life for when,life in f.renewals],[600])
        self.assertEqual(f.ussi[-1],('ussi',TOKEN,'result',A.ussi_encode(RESULT)))
        self.assertEqual([p.leg for p in p.replies('BYE',200)],['new'])
        self.assertTrue(p.replies('INVITE',180))
        self.assertTrue(p.replies('CANCEL',200))
        self.assertEqual(sum(r.message.startswith('INVITE ') for r in p.sent),1)

    def test_failed_renewal_ends_ussi_without_replay(self):
        f, invite = self.setup_peer('rekey-refused')
        f.run()
        self.assertFalse(f.service.registered)
        self.assertEqual(f.ussi[-1],('ussi',TOKEN,'lost','-'))
        self.assertIsNone(f.service.ussi.cookie)
        self.assertIsNone(f.service.ussi.active)
        self.assertEqual(sum(r.message.startswith('INVITE ') for r in f.peer.sent),1)

    def test_ussi_menu_during_incoming_call(self):
        f, invite = self.setup_peer('old-answer')
        p = f.peer
        p.schedule('old', .04, reply(invite))
        p.schedule('old', .06, signal(invite, 'INFO',body=A.ussi_xml(MENU)))
        f.run()
        self.assertIn(['active'],f.events)
        self.assertIn(['ended','remote'],f.events)
        self.assertEqual(f.ussi[-1],('ussi',TOKEN,'need',A.ussi_encode(MENU)))
        self.assertTrue(f.service.ussi.active.wait_user)
        self.assertTrue(f.service.registered)
        self.assertEqual(len(p.replies('INFO',200)),1)


if __name__ == '__main__':
    unittest.main()
