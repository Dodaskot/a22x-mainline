"""Clock and label tests for IMS delivery. No device, subscriber data or network traffic."""
import struct
import unittest
from unittest.mock import patch
import ims as I

N=10**9
M=10**6

class Delivery(unittest.TestCase):
    def setUp(self):
        self.events=[]
        self.obs=I.DeliveryTimes(self.events.append,5001,5002,7)
        self.now=5*N
        self.enterContext(patch.object(I.time,'clock_gettime_ns',side_effect=lambda kind:self.now))

    def ctrl(self,flags=2,offset=5,spi=7,first=5001,last=5002,extent=28):
        stub=bytearray(28)
        struct.pack_into('!HH',stub,8,first,last)
        stub[20]=offset<<4
        stub[21]=flags
        self.obs.tcp(spi,stub,extent,None)

    def test_local_opening(self):
        self.ctrl()
        self.assertEqual(self.events,['IMS delivery tcp-open offset_ms 0'])

    def test_options_ecn(self):
        self.ctrl(0xc2,offset=8,extent=40)
        self.assertEqual(self.events,['IMS delivery tcp-open offset_ms 0'])

    def test_unrelated_not_counted_as_open(self):
        for args in ({'spi':8},{'first':5003},{'last':5004},{'flags':0x12},{'flags':0x4},{'flags':0x10}):
            self.ctrl(**args)
        self.assertEqual(self.events,['IMS delivery tcp-other offset_ms 0']*6)

    def test_runt(self):
        self.ctrl(extent=25)
        self.ctrl(offset=4)
        self.ctrl(offset=8)
        self.assertFalse(self.events)

    def test_scoped_payload(self):
        for st in ('SUBSCRIBE','OTHER','OPTIONS','INVITEX','SIP/2.0 200 OK\r\n\r\nCSeq: 20 SUBSCRIBE\r\n',
                   'SIP/2.0 200 OK\r\nCSeq: 2 INVITE\r\n','SIP/2.0 202 X\r\nCSeq: 2 SUBSCRIBE\r\n'):
            self.obs.udp(st,None)
        self.assertFalse(self.events)

    def test_gap(self):
        self.obs.udp('SIP/2.0 200 OK\r\nCSeq: 2 SUBSCRIBE\r\n\r\n', (self.now,8*M))
        self.now+=24*M
        self.ctrl()
        self.now+=7011*M
        self.obs.udp('NOTIFY sip:private@example.invalid SIP/2.0\r\n\r\n', (self.now,2*M))
        self.assertEqual(self.events,['IMS delivery udp-subscribe-ok offset_ms 0',
                                      'IMS delivery tcp-open offset_ms 32',
                                      'IMS delivery udp-notify offset_ms 7041'])

    def test_plain_labels_only(self):
        for method in ('INVITE','CANCEL'):
            self.obs.udp(method+' sip:private@example.invalid SIP/2.0\r\nDate: not-shared\r\n\r\n',None)
        self.assertEqual(self.events,['IMS delivery udp-invite offset_ms 0','IMS delivery udp-cancel offset_ms 0'])

    def test_case(self):
        self.obs.udp('SIP/2.0 200 OK\r\ncseq:\t12 SUBSCRIBE\r\n\r\n', None)
        self.assertEqual(self.events,['IMS delivery udp-subscribe-ok offset_ms 0'])

    def test_limit(self):
        for _ in range(56):self.ctrl()
        self.assertEqual(len(self.events),24)
        self.now+=60*N
        self.ctrl()
        self.assertEqual(len(self.events),25)
        self.assertEqual(self.events[-1],'IMS delivery tcp-open offset_ms 0')

    def test_bad_clock(self):
        with patch.object(I.time,'clock_gettime_ns',side_effect=OSError):
            self.ctrl()
        self.assertEqual(self.events,[])

    def test_observer_failure(self):
        def fail(_):raise BrokenPipeError()
        self.obs.observe=fail
        self.ctrl()
        self.obs.udp('NOTIFY ',None)

if __name__=='__main__':unittest.main()
