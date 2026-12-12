"""Concurrent control, registration and media outcomes in D14."""
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from test_multi_voice import A, I, H, Scenario, C, D, FROM, request, reply, sdp


class Races(Scenario):
    def test_short_session_interval_on_waiting(self):
        self.add(extra='Session-Expires: 10;refresher=uac\r\n')
        self.assertEqual(self.codes()[-1],422)
        self.assertEqual(H(self.ims.answered[-1],'Min-SE'),'90')
        self.assertEqual(self.channel,2)
        self.assertEqual(len(self.g.legs),1)

    def test_short_session_interval_on_existing_dialog(self):
        self.g.inbound(request(C,'UPDATE',2,to=FROM,extra='Session-Expires: 10\r\n'))
        self.assertEqual(self.codes()[-1],422)
        self.assertEqual(H(self.ims.answered[-1],'Min-SE'),'90')
        self.assertEqual(self.channel,2)
        self.assertIsNone(self.first.expires)

    def test_unknown_extensions_return_specific_list(self):
        self.add(extra='Require: timer, other, example\r\n')
        self.assertEqual(self.codes()[-1],420)
        self.assertEqual(H(self.ims.answered[-1],'Unsupported'),'example, other')
        self.assertEqual(len(self.g.legs),1)

    def test_exhausted_sdp_counter_does_not_drop_call(self):
        self.first.version = 2**64-1
        self.add()
        self.g.command('accept 2-2')
        self.assertEqual(self.events[-1],'multi 2-2 failed offer')
        self.assertEqual(self.channel,2)
        self.assertFalse(self.methods())

    def test_extra_payloads_must_have_mappings(self):
        for extra in (' 128',' bad',' 41'):
            self.add('leg'+str(len(self.codes())), body=sdp('second').replace('AVP 116','AVP 116'+extra))
            self.assertEqual(self.codes()[-1],488)
        self.assertEqual(self.channel,2)
        self.assertEqual(len(self.g.legs),1)

    def held(self):
        self.g.command('hold 1-1')
        self.assertEqual(self.channel,2)
        self.answer('recvonly',2)
        self.assertIsNone(self.channel)
        self.assertEqual(self.events[-1],'multi 1-1 held manual')
        self.assertIsNone(self.g.change)

    def test_manually_held_call_restores_only_on_request(self):
        self.held()
        self.time += 60
        self.g.tick()
        self.assertIsNone(self.channel)
        self.assertEqual(self.methods(),['INVITE','ACK'])
        self.g.command('accept 1-1')
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)
        self.assertFalse(self.first.manual_hold)

    def test_waiting_while_already_held(self):
        self.held()
        self.add()
        self.g.command('accept 2-2')
        self.g.inbound(request(D,'ACK',to=self.to))
        self.assertEqual(self.channel,3)
        self.assertEqual(self.methods(),['INVITE','ACK'])
        self.g.inbound(request(D,'BYE',2,to=self.to))
        self.assertIsNone(self.channel)
        self.assertTrue(self.first.manual_hold)
        self.assertIsNone(self.g.change)

    def test_cancel_does_not_unhold_manually_held_peer(self):
        self.held()
        self.add()
        self.g.inbound(request(D,'CANCEL'))
        self.assertEqual(self.codes()[-2:],[200,487])
        self.assertIsNone(self.channel)
        self.assertIsNone(self.g.change)
        self.assertTrue(self.first.manual_hold)

    def test_cannot_manually_hold_while_another_is_waiting(self):
        self.add()
        self.g.command('hold 1-1')
        self.assertEqual(self.events[-1],'multi 1-1 failed pending')
        self.assertFalse(self.ims.sent)
        self.assertEqual(self.channel,2)

    def test_manual_491_retry(self):
        self.g.command('hold 1-1')
        self.answer(None,0,code=491)
        self.time += 2
        self.g.tick()
        self.answer('recvonly',3)
        self.assertEqual(self.events[-1],'multi 1-1 held manual')
        self.assertIsNone(self.channel)

    def test_manual_hold_refused(self):
        self.g.command('hold 1-1')
        self.answer(None,0,code=488)
        self.assertEqual(self.channel,2)
        self.assertEqual(self.events[-1],'multi 1-1 failed hold')
        self.assertFalse(self.trace)

    def test_manual_resume_refused(self):
        self.held()
        self.g.command('accept 1-1')
        self.answer(None,0,code=488)
        self.assertEqual(self.events[-1],'multi 1-1 failed resume')
        self.assertIsNone(self.channel)
        self.assertTrue(self.first.manual_hold)

    def accepting(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer('recvonly',2)

    def test_registration_lost_while_awaiting_ack(self):
        self.accepting()
        self.s.dialog_rejected = lambda _:True
        self.s.binding_loss = 'rejected'
        self.g.tick()
        self.assertEqual(list(self.g.legs),['2-2'])
        self.assertEqual(self.methods().count('BYE'),1)
        self.assertIsNone(self.channel)
        self.time += 32
        self.g.tick()
        self.assertFalse(self.g.legs)
        self.assertEqual(self.methods().count('BYE'),2)
        self.assertNotIn('multi 2-2 active',self.events)
        self.assertEqual(self.methods().count('INVITE'),1)

    def test_registration_loss_followed_by_ack(self):
        self.accepting()
        self.s.dialog_rejected = lambda _:True
        self.g.tick()
        self.g.inbound(request(D,'ACK',to=self.to))
        self.assertFalse(self.g.legs)
        self.assertNotIn('multi 2-2 active',self.events)
        self.assertEqual(self.methods().count('BYE'),2)

    def test_local_hangup_mutes_before_ack(self):
        self.accepting()
        self.g.command('drop 2-2')
        self.assertIsNone(self.channel)
        self.assertNotIn('BYE',self.methods())
        self.g.inbound(request(D,'ACK',to=self.to))
        self.assertEqual(self.methods()[-2:],['BYE','INVITE'])
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)

    def test_hangup_all_waits_for_crossed_ack(self):
        self.accepting()
        self.g.drop_all()
        self.assertIsNone(self.channel)
        self.assertEqual(self.methods().count('BYE'),1)
        self.g.inbound(request(D,'ACK',to=self.to))
        self.assertFalse(self.g.legs)
        self.assertEqual(self.methods().count('BYE'),2)
        self.assertEqual(self.methods().count('INVITE'),1)
        self.assertNotIn('multi 2-2 active',self.events)

    def test_hangup_all_while_hold_pending(self):
        self.add()
        self.g.command('accept 2-2')
        self.g.drop_all()
        self.assertIsNone(self.channel)
        self.assertEqual(self.codes()[-1],480)
        self.answer('recvonly',2)
        self.assertFalse(self.g.legs)
        self.assertEqual(self.methods(),['INVITE','ACK','BYE'])
        self.assertFalse(self.start.called)

    def test_first_disappears_before_final(self):
        self.add()
        self.g.command('accept 2-2')
        late = self.answer('recvonly',2,stale=True)
        self.g.inbound(request(C,'BYE',2,to=FROM))
        self.assertEqual(self.events.count('multi 2-2 failed interrupted'),1)
        self.g.command('accept 2-2')
        self.g.inbound(request(D,'ACK',to=self.to))
        self.g.inbound(late)
        self.g.inbound(late)
        self.assertEqual(self.methods()[-2:],['ACK','ACK'])
        self.assertEqual(self.ims.sent[-1],self.ims.sent[-2])
        self.assertEqual(self.channel,3)

    def test_primary_disappears_before_491_retry(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer(None,0,code=491)
        self.g.inbound(request(C,'BYE',2,to=FROM))
        self.assertEqual(self.events.count('multi 2-2 failed interrupted'),1)
        self.time += 5
        self.g.tick()
        self.assertEqual(self.methods(),['INVITE','ACK'])
        self.g.command('accept 2-2')
        self.g.inbound(request(D,'ACK',to=self.to))
        self.assertEqual(self.channel,3)

    def test_failed_dialog_unblocks_controller(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer(None,0,code=481)
        self.assertIn('multi 2-2 failed interrupted',self.events)
        self.assertIsNone(self.channel)
        self.g.command('accept 2-2')
        self.assertEqual(self.channel,3)

    def test_distinct_cancel_cannot_hide_valid_cancel(self):
        self.add()
        self.g.inbound(request(D,'CANCEL', peer='<sip:other@example.invalid>;tag=other'))
        self.assertEqual(self.codes()[-1],481)
        self.g.inbound(request(D,'CANCEL'))
        self.assertEqual(self.codes()[-2:],[200,487])
        self.assertEqual(H(self.ims.answered[-2],'To'),self.to)
        self.assertEqual(self.channel,2)

    def test_early_remote_reinvite_defers_on_same_dialog(self):
        self.add()
        self.g.inbound(request(D,'INVITE',2,to=self.to,body=sdp('second',2)))
        self.assertEqual(self.codes()[-1],500)
        self.assertGreaterEqual(int(H(self.ims.answered[-1],'Retry-After')),0)
        self.assertEqual(self.channel,2)

    def test_remote_update_does_not_replace_media_answer(self):
        self.switch()
        negotiated = self.first.negotiated
        self.g.inbound(request(C,'UPDATE',2,to=FROM))
        self.assertIs(self.first.negotiated,negotiated)

    def test_newest_remote_answer_controls_resumed_media(self):
        self.switch()
        self.g.command('drop 2-2')
        answer = sdp(version=3).replace('a=ptime:', 'a=fmtp:116 mode-set=0,1,2\r\na=ptime:')
        self.answer('sendrecv',3,body=answer)
        self.assertEqual(self.start.call_args.kwargs['body'],answer)
        self.assertTrue(self.start.call_args.kwargs['incoming'])

    def test_crossed_inbound_invite_ack_defers_resume(self):
        self.switch()
        self.g.inbound(request(C,'INVITE',2,to=FROM,body=sdp(version=3)))
        self.g.inbound(request(D,'BYE',2,to=self.to))
        self.assertTrue(self.first.pending_resume)
        self.assertIsNone(self.g.change)
        self.g.inbound(request(C,'ACK',2,to=FROM))
        self.g.tick()
        self.assertEqual(self.g.change.kind,'resume')
        self.answer('sendrecv',4)
        self.assertEqual(self.channel,2)

    def test_restoration_waits_for_session_refresh(self):
        self.switch()
        self.first.refresh = self.time
        self.first.se = 100
        self.first.renew = True
        self.g.tick()
        update = self.ims.sent[-1]
        self.assertTrue(update.startswith('UPDATE '))
        self.g.inbound(request(D,'BYE',2,to=self.to))
        self.assertIsNone(self.g.change)
        self.assertTrue(self.first.pending_resume)
        self.time += 2
        self.g.inbound(reply(update))
        self.assertEqual(self.first.refresh,self.time+50)
        self.g.tick()
        self.assertEqual(self.g.change.kind,'resume')
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)

    def test_hangup_and_accept_does_not_drop_primary_during_refresh(self):
        self.switch()
        self.first.refresh = self.time
        self.g.tick()
        self.g.command('replace 1-1')
        self.assertEqual(self.channel,3)
        self.assertEqual(len(self.g.legs),2)
        self.assertEqual(self.events[-1],'multi 1-1 failed pending')


class MediaConfirmation(unittest.TestCase):
    def setUp(self):
        self.ims = SimpleNamespace(me='2001:db8::1',home_plmn='00101')
        self.m = self.enterContext(patch.object(A.co,'modem',return_value=True))
        self.enterContext(patch.object(A.co,'_channel_end',A.co._default_end))
        self.enterContext(patch('builtins.print'))

    def start(self, direction=True):
        A.co.media_start(self.ims,'2001:db8::2',41000,body=sdp(),incoming=direction,strict=True)

    def test_media_rejected_each_stage(self):
        for incoming in (True,False):
            for idx in range(7):
                with self.subTest(incoming=incoming, stage=idx):
                    self.m.reset_mock()
                    self.m.side_effect = [True] * idx + [False]
                    with self.assertRaises(A.co.MediaRefused):
                        self.start(incoming)
                    self.assertEqual(self.m.call_count,idx+1)

    def test_no_verdict_before_media(self):
        for index in range(2):
            self.m.side_effect = [True] * index + [None]
            with self.assertRaises(A.co.MediaRefused):
                A.co.incoming_prepare(self.ims,strict=True)

    def test_no_verdict_during_media(self):
        self.m.return_value = None
        with self.assertRaises(A.co.MediaRefused):
            self.start(False)
        self.assertEqual(self.m.call_count,1)

    def test_cleanup_all_commands_even_when_one_fails(self):
        for error in (False,None,OSError('fixture')):
            with self.subTest(error=type(error).__name__):
                self.m.reset_mock()
                self.m.side_effect = [error,True,True]
                with self.assertRaises(A.co.MediaRefused):
                    A.co.media_stop(strict=True)
                self.assertEqual([x.args[0] for x in self.m.call_args_list],['1603','1601','1612'])

    def test_confirmed_acquisition_and_release(self):
        A.co.incoming_prepare(self.ims,strict=True)
        self.start()
        A.co.media_stop(strict=True)
        self.assertEqual([x.args[0] for x in self.m.call_args_list],
                         ['1606','1612','1606','1601','1601','1602','1604','1605','1603','1603','1601','1612'])

    def test_d13_default_unchanged(self):
        self.m.return_value = None
        A.co.incoming_prepare(self.ims)
        A.co.media_start(self.ims,'2001:db8::2',41000,body=sdp(),incoming=False)
        A.co.media_stop()
        self.assertEqual(self.m.call_count,12)


if __name__ == '__main__':
    unittest.main()
