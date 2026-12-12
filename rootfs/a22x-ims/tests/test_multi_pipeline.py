"""D14 integration with the D13 SIP reader, stream, mock radio and registration."""
from contextlib import ExitStack
from unittest.mock import patch, Mock
import unittest

import test_refresh_mt as reg
from test_multi_voice import A, I, H, C, D, request, reply, sdp


class VoicePipeline(unittest.TestCase):
    def setUp(self):
        stack = self.enterContext(ExitStack())
        self.f = reg.Fixture(stack, 'rekey-wrong-response')
        self.peer = self.f.peer
        self.s = self.f.service
        self.clock = self.f.clock
        self.s.refresh_at = self.clock.now + 180
        self.events = []
        self.tcp = []
        self.voice = []
        self.received = []
        self.command = 'accept'
        self.rekey = self.expire = self.reject = self.cancel = False
        self.reliable = False
        self.version = 1
        self.primary = C
        self.local = self.remote = ''
        self.old = self.peer.legs['old']
        self.stream = self.old.stream = I.ImsInbound('2001:db8::1', '2001:db8::9',
                                                     5062, 6101, 102, 201, None)
        self.stream.conn = Mock()
        self.stream.conn.sendall.side_effect = lambda data:self.output(data.decode(), 'tcp')
        self.stream.flush = Mock()
        send = self.peer.send
        recv = self.old.recv

        def outgoing(packet):
            send(packet)
            self.output(packet.message, packet.leg)

        def incoming(spis, timeout):
            item = recv(spis, timeout)
            if item and H(item[1], 'Via').startswith('SIP/2.0/TCP'):
                self.stream.pending.append(item[1])
                return self.stream.take()
            return item

        self.peer.send = outgoing
        self.old.recv = incoming
        self.enterContext(patch.object(A, 'say', self.say))
        self.enterContext(patch.object(A, 'full_number', return_value='+999000'))
        self.enterContext(patch.object(A.co, 'pani_header', return_value=''))
        self.enterContext(patch.object(A.co, 'media_start', side_effect=self.start))
        self.enterContext(patch.object(A.co, 'media_stop', side_effect=self.stop))
        self.s.cmds.poll = self.poll

    def start(self, ims, address, port, *, body, incoming=False, strict=False):
        self.voice.append(('start', int(address.split(':')[-1]), incoming, strict))

    def stop(self, *, strict=False):
        self.voice.append(('stop', strict))

    def poll(self, timeout=0):
        self.assertLess(self.clock.now, 112, 'fixture did not finish in simulated time')

    def say(self, event):
        self.events.append(event)
        if event.startswith('incoming'):
            self.s.cmds.queue.append(('answer',''))
        elif event == 'active':
            self.peer.schedule('old', .02, request(D,body=sdp('second')))
        elif event == 'multi 2-2 waiting':
            if self.rekey:
                self.s.checked = 0
                self.s.refresh_at = self.clock.now
            self.s.cmds.queue.append(('multi', self.command + ' 2-2'))
        elif event == 'multi 1-1 active' and self.version > 1:
            self.finish_primary()

    def finish_primary(self):
        path = self.s.ims.esp.name
        self.peer.schedule(path,.04,request(self.primary,'BYE',4,to=self.local,peer=self.remote,transport='UDP'))

    def output(self, message, path):
        if path == 'tcp':
            self.tcp.append(message)
        cid, sequence, status = H(message,'Call-ID'), H(message,'CSeq'), I.status(message)
        if cid == C and status == 180 and self.reliable:
            rseq = H(message,'RSeq')
            self.assertTrue(rseq)
            prack = request(C,'PRACK',2,to=H(message,'To'),extra=f'RAck: {rseq} 1 INVITE\r\n')
            self.peer.schedule('old',.005,prack)
            self.peer.schedule('old',.015,prack)
            self.peer.schedule('old',.016,request(C,'UPDATE',2,to=H(message,'To'),branch='z9hG4bKlate'))
        elif message.startswith('INVITE ') and sequence == '1 INVITE':
            self.primary = cid
            self.local = H(message,'From')
            self.remote = H(message,'To') + ';tag=peer'
            accepted = reply(message,body=sdp()).replace('To: '+H(message,'To')+'\r\n',
                                                         'To: '+self.remote+'\r\n')
            self.peer.schedule(path,.01,accepted)
        elif message.startswith('INVITE '):
            self.assertEqual(cid,self.primary)
            hold = 'a=sendonly' in message
            self.version += 1
            if hold and self.reject:
                self.peer.schedule(path,.01,reply(message,488,contact=False))
                self.peer.schedule('old',.05,request(D,'CANCEL'))
                self.finish_primary()
                return
            if hold and self.expire:
                self.stream.epoch += 1
            if hold and self.cancel:
                self.peer.schedule('old',.01,request(D,'CANCEL'))
            self.peer.schedule(path,.40 if self.rekey and hold else .03,
                               reply(message,body=sdp(version=self.version,mode='recvonly' if hold else 'sendrecv')))
        elif status == 200 and sequence == '1 INVITE':
            if cid == C:
                self.local, self.remote = H(message,'To'), H(message,'From')
                self.peer.schedule('old',.01,request(C,'ACK',to=self.local))
            else:
                self.assertEqual(cid,D)
                owner = self.s.ims.esp.name
                to = H(message,'To')
                self.peer.schedule(owner,.01,request(D,'ACK',to=to,transport='UDP'))
                self.peer.schedule(owner,.04,request(D,'BYE',2,to=to,transport='UDP'))
                if self.command == 'replace':
                    self.assertTrue(any(p.message.startswith('BYE ') for p in self.peer.sent))
        elif cid == D and status == 486:
            self.finish_primary()
        elif message.startswith('BYE '):
            self.peer.schedule(path,.01,reply(message,contact=False))

    def play(self, *, mo=False, enabled=True):
        if enabled:
            self.s.cmds.queue.append(('multi','enable'))
            self.s.step(timeout=0)
            self.assertEqual(self.events, ['multi ready'])
        if mo:
            self.s.outgoing('fixture')
        else:
            extra = 'Require: 100rel\r\n' if self.reliable else ''
            self.peer.schedule('old',.01,request(C,body=sdp(),extra=extra))
            first = self.s.ims.receive(.02)
            self.s.incoming(first)
        self.f.unexpected_socket.assert_not_called()
        self.assertTrue(self.s.registered)
        self.assertEqual(self.s.cmds.queue, self.s.cmds.queue.__class__())
        if enabled:
            self.assertEqual(self.events[-1],'multi done')

    def switched(self, *, mo=False):
        self.play(mo=mo)
        self.assertEqual([e for e in self.events if e.startswith('multi ')],
                         ['multi ready', 'multi 1-1 active', 'multi 2-2 waiting', 'multi 1-1 held',
                          'multi 2-2 active', 'multi 2-2 ended remote','multi 1-1 active',
                          'multi 1-1 ended remote', 'multi done'])
        self.assertEqual(self.voice,[('start',2,not mo,False),('stop',True),
                                     ('start',3,True,True),('stop',True),
                                     ('start',2,not mo,True),('stop',True)])
        self.assertEqual(self.stream_codes(),[100,180,200])

    def stream_codes(self):
        return [I.status(message) for message in self.tcp if H(message,'Call-ID') == D]

    def test_primary_incoming(self):
        self.switched()

    def test_primary_outgoing(self):
        self.switched(mo=True)

    def test_primary_early_acknowledgment_replayed_after_handoff(self):
        self.reliable = True
        self.switched()
        pracks = [m for m in self.tcp if H(m,'CSeq') == '2 PRACK']
        self.assertEqual(len(pracks),2)
        self.assertEqual(pracks[0],pracks[1])
        self.assertEqual(I.status(pracks[0]),200)
        self.assertEqual([I.status(m) for m in self.tcp if H(m,'CSeq') == '2 UPDATE'],[500])

    def test_register_during_hold(self):
        self.rekey = True
        self.switched()
        self.assertEqual([seconds for when, seconds in self.f.renewals],[600])
        self.assertIsNotNone(self.peer.final_received)
        self.assertEqual(self.s.ims.esp.name,'new')
        transactions = [(p.leg,p.message.partition(' ')[0]) for p in self.peer.sent
                        if p.message.startswith(('INVITE ','ACK '))]
        self.assertEqual(transactions,[('old','INVITE'),('new','ACK'),('new','INVITE'),('new','ACK')])

    def test_tcp_connection_replaced(self):
        self.expire = True
        self.play()
        self.assertEqual(self.stream_codes(),[100,180])
        self.assertNotIn('multi 2-2 active',self.events)
        self.assertIn('multi 2-2 ended failed-transport',self.events)
        self.assertEqual(self.events.count('multi 1-1 active'),2)
        self.assertEqual(self.voice[-2],('start',2,True,True))
        self.assertFalse(any(I.status(p.message) and H(p.message,'Call-ID')==D for p in self.peer.sent))

    def test_reject_preserves_primary(self):
        self.reject = True
        self.play()
        self.assertEqual(self.voice,[('start',2,True,False),('stop',True)])
        self.assertIn('multi 2-2 failed hold',self.events)
        self.assertEqual(self.stream_codes(),[100,180,200,487])

    def test_cancel_during_hold(self):
        self.cancel = True
        self.play(mo=True)
        self.assertEqual(self.stream_codes(),[100,180,200,487])
        self.assertNotIn('multi 2-2 active',self.events)
        self.assertEqual(self.events.count('multi 1-1 active'),2)
        self.assertEqual(self.voice,[('start',2,False,False),('stop',True),
                                     ('start',2,False,True),('stop',True)])

    def test_explicit_replacement(self):
        self.command = 'replace'
        self.play()
        self.assertIn('multi 1-1 ended local',self.events)
        self.assertNotIn('multi 1-1 held',self.events)
        self.assertEqual(self.voice,[('start',2,True,False),('stop',True),
                                     ('start',3,True,True),('stop',True)])

    def test_legacy_rejects_waiting(self):
        self.play(enabled=False)
        self.assertEqual(self.stream_codes(),[486])
        self.assertFalse(any(e.startswith('multi ') for e in self.events))
        self.assertEqual(self.voice,[('start',2,True,False),('stop',False)])


if __name__ == '__main__':
    unittest.main()
