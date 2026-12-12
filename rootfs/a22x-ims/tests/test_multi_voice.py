"""Synthetic D14 scenarios. Only in-memory SIP and mock modem commands."""
from collections import deque
from contextlib import ExitStack
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import a22x_ims as A
import ims as I

H = I.header
LOCAL = '<sip:ue@example.invalid>'
FROM = LOCAL + ';tag=local'
C = 'caller'
D = 'second'


def sdp(id='peer', version=1, mode='sendrecv', *, codec='AMR-WB/16000/1', port=41000):
    uid = {'ue': 1, 'peer': 2, 'second': 3, 'third': 4}[id]
    return (f'v=0\r\no=- {uid} {version} IN IP6 2001:db8::{uid}\r\ns=-\r\n'
            f'c=IN IP6 2001:db8::{uid}\r\nt=0 0\r\nm=audio {port} RTP/AVP 116\r\n'
            f'a=rtpmap:116 {codec}\r\na=ptime:20\r\na={mode}\r\n')


def tail(body, extra=''):
    ctype = 'Content-Type: application/sdp\r\n' if body else ''
    return f'{extra}{ctype}Content-Length: {len(body)}\r\n\r\n{body}'


def request(cid, method='INVITE', num=1, *, body='', extra='', to=LOCAL, local=False,
            transport='TCP', branch=None, peer=None):
    target = f'<sip:{cid}@example.invalid>'
    who = peer if peer is not None else target + ';tag=' + cid
    branch = branch or f'z9hG4bK{cid}-{num}'
    if local:
        to, who, target = target, FROM, LOCAL
    return (f'{method} sip:ue@example.invalid SIP/2.0\r\n'
            f'Via: SIP/2.0/{transport} example.invalid;branch={branch}\r\n'
            f'From: {who}\r\nTo: {to}\r\nCall-ID: {cid}\r\nCSeq: {num} {method}\r\n'
            f'Contact: {target}\r\n' + tail(body, extra))


def reply(req, code=200, *, body='', extra='', contact=True, initial=False):
    to = H(req, 'To') + (';tag=' + H(req, 'Call-ID') if initial else '')
    if contact:
        extra = 'Contact: <sip:remote@example.invalid>\r\n' + extra
    headers = ''.join(f'{name}: {H(req, name)}\r\n' for name in ('Via', 'From', 'Call-ID', 'CSeq'))
    return f'SIP/2.0 {code} Fixture\r\n{headers}To: {to}\r\n' + tail(body, extra)


class Peer:
    me = '2001:db8::1'
    pc = 5061
    server = 'fixture'
    sdp_id = 1
    sdp_ver = 2

    def __init__(self):
        self.sent, self.answered, self.pending = [], [], deque()
        self.fail_reply = self.fail_send = None
        self.schedule = None

    def contact(self):
        return LOCAL

    def queued_cancel(self, invite):
        if self.pending and self.pending[0].startswith('CANCEL '):
            return self.pending.popleft()

    def send(self, packet):
        if self.fail_send == packet.partition(' ')[0]:
            raise OSError()
        self.sent.append(packet)

    def answer(self, packet):
        if self.fail_reply == I.status(packet):
            raise OSError('original connection ended')
        self.answered.append(packet)

    def receive(self, delay):
        if self.pending:
            return self.pending.popleft()
        if self.schedule:
            return self.schedule(delay)
        raise AssertionError('unexpected receive')


class Scenario(unittest.TestCase):
    def setUp(self):
        self.time = 10
        self.clock = self.enterContext(patch.object(A, 'elapsed', side_effect=lambda:self.time))
        self.ims = Peer()
        self.trace, self.events = [], []
        self.enterContext(patch.object(A, 'log'))
        self.enterContext(patch.object(A, 'say', side_effect=self.events.append))
        self.enterContext(patch.object(A, 'RegistrationMarker'))
        self.s = A.Service(A.Commands(-1))
        self.s.cmds.poll = lambda *_:None
        self.s.ims = self.ims
        self.s.registered = True
        self.s.multi_enabled = True
        self.s.check_session = lambda:None
        self.refusal = None
        self.channel = 2
        self.start = self.enterContext(patch.object(A.co, 'media_start', side_effect=self.open))
        self.stop = self.enterContext(patch.object(A.co, 'media_stop', side_effect=self.close))
        self.enterContext(patch.object(A.co, 'incoming_prepare'))
        self.enterContext(patch.object(A.co, 'call_list'))
        self.enterContext(patch.object(A.co, 'modem', side_effect=AssertionError('unexpected modem access')))
        self.primary()
        self.timeouts = []

    def primary(self, incoming=True, timer=''):
        self.c_incoming = incoming
        local, peer = sdp('ue'), sdp()
        if incoming:
            original = request(C, body=peer, extra='Record-Route: <sip:first.invalid;lr>, <sip:last.invalid;lr>\r\n')
            accepted = reply(original, body=local, extra=timer).replace('To: ' + LOCAL, 'To: ' + FROM)
            leg = A._Leg(True, original, accepted, '', LOCAL, local, peer, tag='local', cseq=100)
        else:
            original = request(C, body=local, local=True, transport='UDP')
            accepted = reply(original, body=peer, extra=timer+'Record-Route: <sip:last.invalid;lr>, <sip:first.invalid;lr>\r\n', initial=True)
            leg = A._Leg(False, original, accepted, '', LOCAL, local, peer, cseq=3, ack='initial ACK')
        self.first = leg
        self.g = A._MultiVoice(self.s, leg)
        self.s.multi_serial = 1
        self.g.legs = {'1-1':leg}
        leg.key = '1-1'

    def open(self, _, address, port, *, body, incoming, strict):
        self.assertTrue(strict)
        self.assertIsNone(self.channel)
        self.assertEqual(port, 41000)
        self.channel = int(address.split(':')[-1])
        self.trace.append(('start', self.channel, incoming))
        if self.channel == self.refusal:
            raise A.co.MediaRefused('fixture')

    def close(self, *, strict):
        self.assertTrue(strict)
        self.trace.append(('stop', self.channel))
        self.channel = None

    def add(self, cid=D, *, body=None, extra='', transport='TCP'):
        self.waiting = request(cid, body=sdp('second') if body is None else body,
                               extra=extra, transport=transport)
        self.g.inbound(self.waiting)
        self.to = H(self.ims.answered[-1], 'To') if self.ims.answered else ''
        self.other = self.g.remaining('waiting')
        return self.other

    def answer(self, mode, version, *, code=200, extra='', contact=True, body=None, stale=False, **kw):
        tx = self.g.change
        self.assertIsNotNone(tx)
        if body is None:
            body = sdp('peer' if tx.leg is self.first else 'second', version, mode, **kw) if code == 200 else ''
        r = reply(tx.packet, code, body=body, extra=extra, contact=contact)
        if not stale:
            self.g.inbound(r)
        return r

    def switch(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer('recvonly', 2)
        self.g.inbound(request(D, 'ACK', to=self.to))
        self.assertIs(self.g.playing,self.other)
        self.assertEqual(self.channel,3)

    def codes(self):
        return [I.status(message) for message in self.ims.answered]

    def methods(self):
        return [message.partition(' ')[0] for message in self.ims.sent]


class Waiting(Scenario):
    def test_two_directions_and_local_reject(self):
        self.add()
        self.assertEqual(self.events, ['multi 2-2 waiting'])
        self.assertEqual(self.codes(),[100,180])
        self.assertIn('call-waiting',H(self.ims.answered[-1],'Alert-Info'))
        self.assertTrue(all('TCP' in H(m,'Via') for m in self.ims.answered))
        self.g.command('drop 2-2')
        self.assertEqual(self.codes(),[100,180,486])
        self.assertEqual(self.channel,2)
        self.assertEqual(self.trace,[])
        self.assertEqual(list(self.g.legs),['1-1'])
        self.assertEqual(self.events[-1],'multi 2-2 ended busy')

    def test_call_waiting_without_touching_primary_datagram(self):
        self.add(transport='UDP')
        self.assertTrue(all('UDP' in H(m,'Via') for m in self.ims.answered))
        self.g.inbound(self.waiting)
        self.assertEqual(self.codes(), [100,180,180])
        self.assertEqual(self.ims.answered[1], self.ims.answered[2])
        self.assertEqual(len(self.events),1)
        self.assertEqual(self.trace,[])

    def test_third_is_busy(self):
        self.add()
        self.g.inbound(request('third',body=sdp('third')))
        self.assertEqual(self.codes(),[100,180,486])
        self.assertEqual(len(self.g.legs),2)
        self.assertEqual(self.channel,2)

    def test_late_second_with_wrong_tag(self):
        self.g.inbound(request(D,body=sdp('second'),to=FROM))
        self.assertEqual(self.codes(),[481])
        self.assertFalse(self.events)

    def test_malformed_audio_unsupported(self):
        for body in ('',sdp('second',mode='inactive'),sdp('second',codec='PCMU/8000'),
                     sdp('second',port=0),sdp('second')+sdp(),sdp()+'a=sendonly\r\n'):
            with self.subTest(case=len(body)):
                self.add('case'+str(len(self.ims.answered)),body=body)
                self.assertEqual(self.codes()[-1],488)
                self.assertEqual(len(self.g.legs),1)
                self.assertFalse(self.events)

    def test_preconditions_not_faked(self):
        self.add(extra='Require: precondition\r\n')
        self.assertEqual(self.codes()[-1],580)
        self.assertFalse(self.events)

    def test_cancel_replay(self):
        self.add()
        cancel = request(D,'CANCEL')
        self.g.inbound(cancel)
        self.g.inbound(cancel)
        self.g.inbound(self.waiting)
        self.assertEqual(self.codes(),[100,180,200,487,200,487])
        self.assertEqual(len(self.events),2)
        self.assertEqual(self.trace,[])

    def test_wrong_cancel_transaction(self):
        self.add()
        for bad in (request(D,'CANCEL',2),request(D,'CANCEL',branch='z9hG4bKwrong'),
                    request(D,'CANCEL',peer='<sip:different@example.invalid>;tag=xx')):
            self.g.inbound(bad)
            self.assertEqual(self.codes()[-1],481)
            self.assertTrue(self.g.alive(self.other))
        self.assertEqual(self.trace,[])

    def test_expired_invite(self):
        self.add(extra='Expires: 1\r\n')
        self.time+=1.001
        self.g.tick()
        self.assertEqual(self.codes(),[100,180,480])
        self.assertEqual(list(self.g.legs),['1-1'])
        self.assertEqual(self.trace,[])

    def test_reliable_ringing_with_deferred_accept(self):
        self.add(extra='Require: 100rel\r\n')
        ring = self.ims.answered[-1]
        rseq=H(ring,'RSeq')
        self.assertTrue(rseq)
        self.g.command('accept 2-2')
        self.assertFalse(self.trace or self.ims.sent)
        self.time+=.51
        self.g.tick()
        self.assertEqual(self.ims.answered[-1],ring)
        self.g.inbound(request(D,'PRACK',2,to=self.to,extra='RAck: 0 1 INVITE\r\n'))
        self.assertEqual(self.codes()[-1],481)
        self.assertFalse(self.ims.sent)
        prack=request(D,'PRACK',3,to=self.to,extra=f'RAck: {rseq} 1 INVITE\r\n')
        self.g.inbound(prack)
        self.g.inbound(prack)
        self.assertEqual(self.codes()[-2:],[200,200])
        self.assertEqual(self.methods(),['INVITE'])

    def test_reliable_ringing_cancellation(self):
        self.add(extra='Require: 100rel\r\n')
        self.g.command('accept 2-2')
        self.g.inbound(request(D,'CANCEL'))
        self.time+=32
        self.g.tick()
        self.assertFalse(self.ims.sent)
        self.assertIsNone(self.g.choice)
        self.assertEqual(self.channel,2)

    def test_reliable_timeout_leaves_existing_call(self):
        self.add(extra='Require: 100rel\r\n')
        self.time+=32
        self.g.tick()
        self.assertEqual(self.codes(),[100,180,504])
        self.assertEqual(self.channel,2)

    def test_remote_bye_of_waiting(self):
        self.add()
        self.g.inbound(request(D,'BYE',2,to=self.to))
        self.assertEqual(self.codes(),[100,180,200,487])
        self.assertEqual(self.channel,2)

    def test_waiting_survives_first_bye(self):
        self.add()
        self.g.inbound(request(C,'BYE',2,to=FROM))
        self.assertFalse(self.channel)
        self.assertEqual(list(self.g.legs),['2-2'])
        self.g.command('accept 2-2')
        self.g.inbound(request(D,'ACK',to=self.to))
        self.assertEqual(self.channel,3)

    def test_key_reuse(self):
        self.add()
        self.g.command('drop 2-2')
        self.add('third')
        self.g.command('accept 2-2')
        self.g.command('drop 2-2')
        self.assertEqual(list(self.g.legs),['1-1','2-3'])
        self.assertEqual(self.trace,[])

    def test_privacy(self):
        self.add(extra='P-Asserted-Identity: <sip:123@example.invalid>\r\nPrivacy: id\r\n')
        self.assertEqual(self.events,['multi 2-2 waiting'])

    def test_lost_tcp_ring(self):
        self.ims.fail_reply=180
        self.add()
        self.assertEqual(self.codes(),[100])
        self.assertEqual(list(self.g.legs),['1-1'])
        self.assertFalse(self.ims.sent)
        self.assertFalse(self.events)
        self.assertEqual(self.channel,2)


class Hold(Scenario):
    def test_primary_incoming_hold(self):
        self.add()
        self.g.command('accept 2-2')
        first=self.ims.sent[-1]
        self.assertEqual(self.methods(),['INVITE'])
        self.assertEqual(H(first,'CSeq'),'101 INVITE')
        self.assertIn('a=sendonly', A.body_of(first))
        self.assertIn('o=- 1 2 ', A.body_of(first))
        self.assertEqual(I.headers(first,'Route'),['<sip:first.invalid;lr>','<sip:last.invalid;lr>'])
        self.assertFalse(self.trace)
        final=self.answer('recvonly',2)
        self.assertEqual(self.codes(),[100,180,200])
        self.assertEqual(self.methods(),['INVITE','ACK'])
        self.assertEqual(self.trace,[('stop',2),('start',3,True)])
        self.assertEqual(self.events,['multi 2-2 waiting','multi 1-1 held'])
        self.assertEqual(self.other.state,'answering')
        ack=self.ims.sent[-1]
        self.assertNotEqual(H(first,'Via'),H(ack,'Via'))
        self.assertEqual(H(ack,'CSeq'),'101 ACK')
        self.assertEqual(ack.partition(' ')[2].split(' ')[0],'sip:remote@example.invalid')
        self.g.inbound(final)
        self.assertEqual(self.ims.sent[-1],ack)
        self.assertEqual(self.methods(),['INVITE','ACK','ACK'])
        self.assertEqual(len(self.trace),2)
        self.g.inbound(request(D,'ACK',to=FROM))
        self.assertEqual(self.other.state,'answering')
        self.g.inbound(request(D,'ACK',to=self.to))
        self.assertEqual(self.events[-1],'multi 2-2 active')
        self.assertEqual(self.other.state,'active')

    def test_primary_outgoing_hold(self):
        self.primary(False)
        self.switch()
        invite=self.ims.sent[0]
        self.assertEqual(H(invite,'CSeq'),'4 INVITE')
        self.assertEqual(I.headers(invite,'Route'),['<sip:first.invalid;lr>','<sip:last.invalid;lr>'])
        self.assertEqual(self.first.state,'held')
        self.assertEqual(self.other.state,'active')

    def test_primary_mo_success_duplicate(self):
        self.primary(False)
        self.g.inbound(reply(self.first.invite, initial=True))
        self.assertEqual(self.ims.sent,['initial ACK'])
        self.assertEqual(self.channel,2)

    def test_provisional_then_final(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer(None,0,code=100)
        self.time+=3
        self.g.tick()
        self.assertEqual(self.methods(),['INVITE'])
        self.assertFalse(self.trace)
        self.answer('inactive',2)
        self.assertEqual(self.channel,3)

    def test_retransmit_identical(self):
        self.add()
        self.g.command('accept 2-2')
        self.time+=.51
        self.g.tick()
        self.assertEqual(len(self.ims.sent),2)
        self.assertEqual(self.ims.sent[0],self.ims.sent[1])
        self.assertFalse(self.trace)

    def test_wrong_response_does_not_switch(self):
        self.add()
        self.g.command('accept 2-2')
        ok=self.answer('recvonly',2,stale=True)
        for bad in (ok.replace('tag=local','tag=wrong'),ok.replace('tag=caller','tag=other'),
                    ok.replace('101 INVITE','101 UPDATE'),ok.replace('101 INVITE','102 INVITE'),
                    ok.replace('z9hG4bK','z9hG4bKwrong'),ok.replace('Call-ID: caller','Call-ID: other')):
            with self.subTest(case=bad.index('\r\n')):
                self.g.inbound(bad)
                self.assertEqual(self.channel,2)
                self.assertEqual(self.methods(),['INVITE'])
                self.assertFalse(self.trace)
        self.g.inbound(ok)
        self.assertEqual(self.channel,3)

    def test_refusal_keeps_primary(self):
        self.add()
        self.g.command('accept 2-2')
        final=self.answer(None,0,code=488)
        self.assertEqual(self.channel,2)
        self.assertEqual(self.methods(),['INVITE','ACK'])
        self.assertEqual(H(self.ims.sent[-1],'Via'),H(self.ims.sent[0],'Via'))
        self.assertNotIn('Proxy-Require:',self.ims.sent[-1])
        self.assertEqual(self.trace,[])
        self.assertEqual(self.events[-1],'multi 2-2 failed hold')
        self.g.inbound(final)
        self.assertEqual(self.methods(),['INVITE','ACK','ACK'])
        self.assertEqual(self.events.count('multi 2-2 failed hold'),1)
        self.g.command('accept 2-2')
        self.assertIn('o=- 1 3 ',self.ims.sent[-1])
        self.assertEqual(H(self.ims.sent[-1],'CSeq'),'102 INVITE')

    def test_491_retries_later_local_owner(self):
        self.primary(False)
        self.add()
        self.g.command('accept 2-2')
        self.answer(None,0,code=491)
        self.assertTrue(2.099<=self.g.retry.next-self.time<=4.001)
        self.time+=2
        self.g.tick()
        self.assertEqual(self.methods(),['INVITE','ACK'])
        self.time+=2
        self.g.tick()
        self.assertEqual(self.methods(),['INVITE','ACK','INVITE'])
        self.assertNotEqual(H(self.ims.sent[-1],'Via'),H(self.ims.sent[0],'Via'))
        self.answer(None,0,code=491)
        self.time+=5
        self.g.tick()
        self.assertIsNone(self.g.retry)
        self.assertEqual(self.channel,2)
        self.assertEqual(self.events[-1],'multi 2-2 failed hold')

    def test_491_retries_later_remote_owner(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer(None,0,code=491)
        self.assertTrue(0<=self.g.retry.next-self.time<=2.001)
        self.g.inbound(request(D,'CANCEL'))
        self.time+=2
        self.g.tick()
        self.assertEqual(self.methods(),['INVITE','ACK'])
        self.assertEqual(self.channel,2)

    def test_glare_during_hold(self):
        self.add()
        self.g.command('accept 2-2')
        for n,method in enumerate(('INVITE','UPDATE'),2):
            self.g.inbound(request(C,method,n,to=FROM,body=sdp(version=n)))
            self.assertEqual(self.codes()[-1],491)
        self.assertEqual(self.channel,2)
        self.answer('recvonly',4)
        self.assertEqual(self.channel,3)

    def test_second_commands_serialized(self):
        self.add()
        self.g.command('accept 2-2')
        self.g.command('accept 2-2')
        self.g.command('replace 2-2')
        self.assertEqual(self.events[-1],'multi 2-2 failed pending')
        self.assertEqual(self.methods(),['INVITE'])

    def test_no_contact_repairs_primary(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer('recvonly',2,contact=False)
        self.assertEqual(self.methods(),['INVITE','ACK','INVITE'])
        self.assertIsNone(self.channel)
        self.assertEqual(self.codes(),[100,180])
        self.assertIn('a=sendrecv',self.ims.sent[-1])
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)
        self.assertEqual(self.other.state,'waiting')

    def test_wrong_direction_repairs_primary(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer('sendrecv',2)
        self.assertEqual(self.methods(),['INVITE','ACK','INVITE'])
        self.assertIsNone(self.channel)
        self.assertEqual(self.codes(),[100,180])
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)

    def test_stale_sdp_not_accepted(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer('recvonly',1)
        self.assertEqual(self.methods(),['INVITE','ACK','INVITE'])
        self.assertIsNone(self.channel)
        self.assertEqual(self.other.state,'waiting')

    def test_cancellation_crosses_hold(self):
        self.add()
        self.g.command('accept 2-2')
        self.g.inbound(request(D,'CANCEL'))
        self.answer('recvonly',2)
        self.assertEqual(self.methods(),['INVITE','ACK','INVITE'])
        self.assertIsNone(self.channel)
        self.assertIn('a=sendrecv',self.ims.sent[-1])
        self.assertEqual(H(self.ims.sent[-1],'CSeq'),'102 INVITE')
        self.answer('sendrecv',3)
        self.assertEqual(self.trace,[('stop',2),('start',2,True)])
        self.assertEqual(self.events[-1],'multi 1-1 active')

    def test_cancel_queued_before_switch(self):
        self.add()
        self.ims.pending.append(request(D,'CANCEL'))
        self.g.command('accept 2-2')
        self.assertFalse(self.ims.sent or self.trace)
        self.assertEqual(self.codes(),[100,180,200,487])

    def test_cancel_when_configuring_media(self):
        self.add()
        self.g.command('accept 2-2')
        def start(*args,**kwargs):
            self.open(*args,**kwargs)
            self.ims.pending.append(request(D,'CANCEL'))
        self.start.side_effect=start
        self.answer('recvonly',2)
        self.assertIsNone(self.channel)
        self.assertEqual(self.codes(),[100,180,200,487])
        self.assertEqual(self.g.change.kind,'resume')
        self.start.side_effect=self.open
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)

    def test_cancel_following_final_does_not_hangup_active(self):
        self.switch()
        self.g.inbound(request(D,'CANCEL'))
        self.assertEqual(self.codes(),[100,180,200,200])
        self.assertEqual(self.channel,3)
        self.assertEqual(len(self.g.legs),2)

    def test_expired_reinvite(self):
        self.add()
        self.g.command('accept 2-2')
        self.time+=32.1
        self.g.tick()
        self.assertEqual(self.methods(),['INVITE','BYE'])
        self.assertEqual(list(self.g.legs),['2-2'])
        self.assertEqual(self.other.state,'waiting')
        self.assertIsNone(self.channel)

    def test_481_ends_only_affected_dialog(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer(None,0,code=481)
        self.assertEqual(self.methods(),['INVITE','ACK'])
        self.assertEqual(list(self.g.legs),['2-2'])
        self.assertIsNone(self.channel)

    def test_hold_udp_error_keeps_primary(self):
        self.ims.fail_send='INVITE'
        self.add()
        self.g.command('accept 2-2')
        self.assertEqual(self.channel,2)
        self.assertEqual(self.events[-1],'multi 2-2 failed hold')
        self.assertEqual(self.trace,[])

    def test_primary_bye_crosses_hold(self):
        self.add()
        self.g.command('accept 2-2')
        late = self.answer('recvonly',2,stale=True)
        self.g.inbound(request(C,'BYE',2,to=FROM))
        self.g.inbound(late)
        self.assertEqual(self.methods(),['INVITE','ACK'])
        self.assertEqual(self.other.state,'waiting')
        self.assertIsNone(self.channel)


class Recovery(Scenario):
    def test_drop_active_restores_held_mo(self):
        self.primary(False)
        self.switch()
        self.g.command('drop 2-2')
        self.assertEqual(self.methods()[-2:],['BYE','INVITE'])
        self.assertIsNone(self.channel)
        self.assertIn('a=sendrecv',self.ims.sent[-1])
        self.answer('sendrecv',3)
        self.assertEqual(self.events[-1],'multi 1-1 active')
        self.assertEqual(self.trace,[('stop',2),('start',3,True),('stop',3),('start',2,False)])

    def test_remote_bye_restores_held(self):
        self.switch()
        self.g.inbound(request(D,'BYE',2,to=self.to))
        self.assertIsNone(self.channel)
        self.assertEqual(self.g.change.kind,'resume')
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)

    def test_drop_held_leaves_active_media(self):
        self.switch()
        trace=self.trace[:]
        self.g.command('drop 1-1')
        self.assertEqual(self.methods()[-1],'BYE')
        self.assertEqual(self.trace,trace)
        self.assertEqual(self.channel,3)

    def test_reject_held_bye_with_wrong_tags(self):
        self.switch()
        trace=self.trace[:]
        self.g.inbound(request(C,'BYE',2,to=self.to))
        self.assertEqual(self.codes()[-1],481)
        self.assertEqual(self.trace,trace)
        self.assertEqual(len(self.g.legs),2)

    def test_remote_held_bye(self):
        self.switch()
        self.g.inbound(request(C,'BYE',2,to=FROM))
        self.assertEqual(self.codes()[-1],200)
        self.assertEqual(self.channel,3)
        self.assertEqual(len(self.g.legs),1)

    def test_replace(self):
        self.add()
        self.g.command('replace 2-2')
        self.assertEqual(self.methods(),['BYE'])
        self.assertEqual(self.codes(),[100,180,200])
        self.g.inbound(request(D,'ACK',to=self.to))
        self.assertEqual(self.channel,3)
        self.assertEqual(self.events[-1],'multi 2-2 active')
        self.assertEqual(list(self.g.legs),['2-2'])

    def test_swap(self):
        self.switch()
        self.g.command('accept 1-1')
        self.assertIn('a=sendonly',self.ims.sent[-1])
        self.assertEqual(H(self.ims.sent[-1],'Call-ID'),D)
        self.assertEqual(self.channel,3)
        self.answer('recvonly',2)
        self.assertIsNone(self.channel)
        self.assertIn('a=sendrecv',self.ims.sent[-1])
        self.assertEqual(H(self.ims.sent[-1],'Call-ID'),C)
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)
        self.assertEqual(self.events[-2:],['multi 2-2 held','multi 1-1 active'])
        self.g.command('accept 2-2')
        self.answer('recvonly',4)
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,3)
        self.assertEqual(self.events[-2:],['multi 1-1 held','multi 2-2 active'])

    def test_swap_refused_restores_previous(self):
        self.switch()
        self.g.command('accept 1-1')
        self.answer('recvonly',2)
        self.answer(None,0,code=488)
        self.assertIsNone(self.channel)
        self.assertEqual(H(self.ims.sent[-1],'Call-ID'),D)
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,3)
        self.assertIn('multi 1-1 failed resume',self.events)

    def test_secondary_media_refused(self):
        self.refusal=3
        self.add()
        self.g.command('accept 2-2')
        self.answer('recvonly',2)
        self.assertEqual(self.codes(),[100,180,480])
        self.assertEqual(self.g.change.kind,'resume')
        self.assertIsNone(self.channel)
        self.answer('sendrecv',3)
        self.assertEqual(self.trace,[('stop',2),('start',3,True),('stop',3),('start',2,True)])
        self.assertEqual(self.channel,2)

    def test_primary_media_restoration_refused(self):
        self.switch()
        self.refusal=2
        self.g.command('drop 2-2')
        self.answer('sendrecv',3)
        self.assertFalse(self.g.legs)
        self.assertIsNone(self.channel)
        self.assertEqual(self.events[-1],'multi 1-1 ended failed-media')

    def test_lost_tcp_answer_does_not_send_udp_success(self):
        self.add()
        self.g.command('accept 2-2')
        self.ims.fail_reply=200
        self.answer('recvonly',2)
        self.assertEqual(self.codes(),[100,180])
        self.assertEqual(self.methods(),['INVITE','ACK','INVITE'])
        self.assertIsNone(self.channel)
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)

    def test_2xx_ack_timer_and_recovery(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer('recvonly',2)
        answer=self.ims.answered[-1]
        self.time+=.51
        self.g.tick()
        self.assertEqual(answer,self.ims.answered[-1])
        self.assertEqual(self.codes(),[100,180,200,200])
        self.time+=32
        self.g.tick()
        self.assertEqual(self.methods()[-2:],['BYE','INVITE'])
        self.assertIsNone(self.channel)
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)
        self.assertNotIn('multi 2-2 active',self.events)

    def test_hangup_during_answer(self):
        self.add()
        self.g.command('accept 2-2')
        self.answer('recvonly',2)
        self.g.command('drop 2-2')
        self.assertNotIn('BYE',self.methods())
        self.g.inbound(request(D,'ACK',to=self.to))
        self.assertNotIn('multi 2-2 active',self.events)
        self.assertEqual(self.methods()[-2:],['BYE','INVITE'])
        self.assertIsNone(self.channel)
        self.answer('sendrecv',3)
        self.assertEqual(self.channel,2)

    def test_rejected_binding_ends_both(self):
        self.switch()
        self.s.dialog_rejected=lambda _:True
        self.s.binding_loss='rejected'
        self.g.tick()
        self.assertFalse(self.g.legs)
        self.assertEqual(self.methods()[-2:],['BYE','BYE'])
        self.assertIsNone(self.channel)

    def test_deactivated_binding_drops_only_waiting(self):
        self.add()
        self.s.binding_loss='deactivated'
        self.g.tick()
        self.assertEqual(self.codes()[-1],480)
        self.assertEqual(self.channel,2)
        self.assertEqual(list(self.g.legs),['1-1'])

    def test_deactivated_binding_does_not_destroy_established_calls(self):
        self.switch()
        self.s.binding_loss='deactivated'
        self.g.tick()
        self.assertEqual(self.first.state,'held')
        self.assertEqual(self.other.state,'active')
        self.assertEqual(self.channel,3)
        self.g.command('accept 1-1')
        self.assertEqual(self.events[-1],'multi 1-1 failed pending')
        self.assertEqual(self.channel,3)

    def test_remote_bye_duplicate_idempotent(self):
        self.switch()
        bye=request(D,'BYE',2,to=self.to)
        self.g.inbound(bye)
        self.g.inbound(bye)
        self.assertEqual(self.codes()[-2:],[200,200])
        self.assertEqual(self.events.count('multi 2-2 ended remote'),1)

    def test_session_timer_independent_of_hold(self):
        self.primary(False,'Session-Expires: 100;refresher=uac\r\n')
        self.add()
        self.g.command('accept 2-2')
        self.answer('recvonly',2,extra='Session-Expires: 100;refresher=uac\r\n')
        self.g.inbound(request(D,'ACK',to=self.to))
        self.time+=50
        self.g.tick()
        update=self.ims.sent[-1]
        self.assertEqual(H(update,'Call-ID'),C)
        self.assertEqual(H(update,'Session-Expires'),'100;refresher=uac')
        self.assertFalse(A.body_of(update))
        self.assertEqual(self.methods()[-1],'UPDATE')
        self.g.inbound(reply(update,extra='Session-Expires: 100;refresher=uac\r\n'))
        self.assertEqual(self.first.refresh,self.time+50)
        self.assertEqual(self.channel,3)

    def test_held_remote_refresh(self):
        self.switch()
        self.g.inbound(request(C,'UPDATE',2,to=FROM,body=sdp(version=3)))
        self.assertEqual(self.codes()[-1],200)
        self.assertIn('a=sendonly',A.body_of(self.ims.answered[-1]))
        self.assertEqual(self.channel,3)
        self.assertEqual(self.first.state,'held')

    def test_remote_refresh_with_pending_ack(self):
        self.add()
        self.g.inbound(request(C,'INVITE',2,to=FROM,body=sdp(version=2)))
        self.g.command('accept 2-2')
        self.assertEqual(self.events[-1],'multi 2-2 failed pending')
        self.assertFalse(self.ims.sent)
        self.g.inbound(request(C,'ACK',2,to=FROM))
        self.g.command('accept 2-2')
        self.assertEqual(self.methods(),['INVITE'])

    def test_remote_unsupported_reinvite_preserves_audio(self):
        self.g.inbound(request(C,'INVITE',2,to=FROM,body=sdp(version=2,port=9999)))
        self.assertEqual(self.codes()[-1],488)
        self.assertEqual(self.channel,2)
        self.assertFalse(self.trace)

    def test_old_2xx_ack_uses_fresh_client_after_registration_renewal(self):
        self.add()
        self.g.command('accept 2-2')
        self.ims.pc,self.ims.server=5071,'new'
        self.answer('recvonly',2)
        self.assertIn('5071',H(self.ims.sent[-1],'Via'))
        self.assertEqual(H(self.ims.sent[-1],'Security-Verify'),'new')

    def test_error_ack_retains_old_transaction_during_renewal(self):
        self.add()
        self.g.command('accept 2-2')
        self.ims.pc,self.ims.server=5071,'new'
        self.answer(None,0,code=488)
        self.assertIn('5061',H(self.ims.sent[-1],'Via'))
        self.assertEqual(H(self.ims.sent[-1],'Security-Verify'),'fixture')

    def test_call_cleanup_after_transport_error(self):
        self.switch()
        self.s.check_session=lambda: (_ for _ in ()).throw(A.SessionLost('fixture'))
        with self.assertRaises(A.SessionLost):
            self.g.run()
        self.assertEqual(self.events[-1],'multi done')
        self.assertFalse(self.g.legs)
        self.assertIsNone(self.channel)

    def test_aborted_modem_stop_does_not_start_second(self):
        self.add()
        self.g.command('accept 2-2')
        self.stop.side_effect=A.co.MediaRefused('fixture')
        self.ims.pending.append(self.answer('recvonly',2,stale=True))
        self.g.run()
        self.assertFalse(self.start.called)
        self.assertFalse(self.g.legs)
        self.assertNotIn(200,self.codes())
        self.assertEqual(self.events[-1],'multi done')

if __name__ == '__main__':
    unittest.main()
