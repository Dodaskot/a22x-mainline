"""Local time accounting. No public socket, modem, call, or power change."""
from collections import deque
import socket
import struct
import time
import unittest
from unittest.mock import patch

import a22x_ims as A
import ims as I

C=I.ArrivalClock
N=10**9
M=10**6


class Timing(unittest.TestCase):
    def setUp(self):
        self.c=C()
        self.c.since=99*N
        self.c.offset=50*N
        self.c.sample=lambda:(50*N,100*N,50*N)
        self.data=[(socket.SOL_SOCKET, C.OPTION,struct.pack('=qq',99,980*M))]

    def test_valid(self):
        self.assertEqual(self.c.observe(self.data,0),(50*N,20*M))

    def test_duplicate_truncated_and_broken(self):
        for data,flags in (([],0),(self.data*2,0),(self.data,socket.MSG_CTRUNC),
                           (self.data,socket.MSG_TRUNC),([(0, C.OPTION,bytes(16))],0),
                           ([(socket.SOL_SOCKET,C.OPTION,b'bad')],0)):
            self.assertIsNone(self.c.observe(data,flags))

    def test_invalid_times(self):
        for sec,ns in [(98,0),(100,1),(99,-1),(99,N)]:
            records=[(socket.SOL_SOCKET,C.OPTION,struct.pack('=qq',sec,ns))]
            self.assertIsNone(self.c.observe(records,0))

    def test_wall_step(self):
        self.c.sample=lambda:(50*N+4*M,100*N,50*N-4*M)
        self.assertIsNone(self.c.observe(self.data,0))
        self.assertIsNone(self.c.observe(self.data,0))
        self.c.sample=lambda:(50*N+24*M,100*N+20*M,50*N-4*M)
        self.assertEqual(self.c.observe([(socket.SOL_SOCKET,C.OPTION,struct.pack('=qq',100,3*M))],0),
                         (50*N+24*M,17*M))

    def test_slow_sample(self):
        with patch.object(time,'clock_gettime_ns',side_effect=[1000,2000001]):
            self.assertIsNone(C.sample())

    def test_disabled_at_creation(self):
        with patch.object(C,'sample',side_effect=OSError()),socket.socket(socket.AF_UNIX,socket.SOCK_DGRAM) as fd:
            self.assertIsNone(C.enable(fd))

    def test_queue_keeps_individual_times(self):
        client=object.__new__(I.Ims)
        client.pending=deque()
        for event,delay in [('INVITE ',11),('CANCEL ',3)]:
            text=I.ArrivedText.attach(event+'fixture',(50*N,delay*M))
            self.assertEqual(text,event+'fixture')
            client.pending.append(text)
        i,c=client.receive(0),client.receive(0)
        self.assertEqual(i.timing,(50*N,11*M))
        self.assertEqual(c.timing,(50*N,3*M))
        with patch.object(A,'log') as sink:
            A.report_mt_timing(i,c,50*N+2*M,50*N+86*M,50*N+22*M,50*N+72*M)
            self.assertEqual(' '.join(sink.call_args.args),
                'MT timing ms invite_rx 11 invite_dispatch 2 ring 20 notify 50 cancel_rx 3 cancel_dispatch 86')

    def test_unknown_never_reports_false_zero(self):
        with patch.object(A,'log') as sink:
            A.report_mt_timing('INVITE fixture','CANCEL fixture',None,None,None,None)
            self.assertEqual(' '.join(sink.call_args.args).count('unknown'),6)
            self.assertNotIn('fixture',' '.join(sink.call_args.args))

    def test_ordinary_messages_unmodified(self):
        for r in ['OPTIONS foo', 'ACK foo','SIP/2.0 200 OK','NOTIFY foo']:
            self.assertIs(I.ArrivedText.attach(r,(11,22)),r)
        self.assertIs(type(I.ArrivedText.attach('INVITE x',None)),str)

    def test_broken_diagnostic_cannot_end_call(self):
        with patch.object(A,'log',side_effect=OSError()):
            A.report_mt_timing('INVITE fixture','CANCEL fixture',1,2,3,4)

    def test_bad_optional_clock_leaves_time_unknown(self):
        with patch.object(A.time,'clock_gettime_ns',side_effect=TypeError()):
            self.assertIsNone(A.mt_clock())

    def test_kernel_control_data_on_private_socketpair(self):
        rx,tx=socket.socketpair(type=socket.SOCK_DGRAM)
        self.addCleanup(rx.close)
        self.addCleanup(tx.close)
        clock=C.enable(rx)
        self.assertIsNotNone(clock)
        tx.send(b'local')
        time.sleep(.025)
        pkt,control,flags,src=rx.recvmsg(65535,clock.space)
        self.assertEqual(pkt,b'local')
        stamp=clock.observe(control,flags)
        self.assertIsNotNone(stamp)
        self.assertGreaterEqual(stamp[1],20*M)


if __name__=='__main__':unittest.main()
