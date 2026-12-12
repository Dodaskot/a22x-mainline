"""Local stream framing and routing tests. No phone, privileged network or remote traffic."""
import os
import socket
import time
import unittest
from unittest.mock import Mock,patch
import ims as I

def make(method='NOTIFY', body=b'', length=..., headers=b'', serial=1,compact=False):
    first=method.encode()+b' sip:case@example.invalid SIP/2.0\r\n'
    names=[b'Via',b'Call-ID',b'From',b'To',b'Content-Length'] if not compact else [b'v',b'i',b'f',b't',b'l']
    head=first+names[0]+b': SIP/2.0/TCP local;branch=fixture\r\n'+names[1]+b': example\r\n'
    head+=names[2]+b': <sip:a@example.invalid>;tag=test\r\n'+names[3]+b': <sip:b@example.invalid>\r\n'
    head+=b'CSeq: '+str(serial).encode()+b' '+method.encode()+b'\r\n'+headers
    if length is ...:length=str(len(body)).encode()
    if length is not None:head+=names[4]+b': '+length+b'\r\n'
    return head+b'\r\n'+body

class Framing(unittest.TestCase):
    def test_all_splits(self):
        message=make(body='вітаю\r\n\r\nтест'.encode())
        for n in range(len(message)+1):
            reader=I.SipRecords()
            self.assertEqual(reader.feed(message[:n])+reader.feed(message[n:]),[message.decode()])

    def test_joined_headers_and_body(self):
        payloads=[make('INVITE',b'hey'),make('CANCEL'),make(body=b'\r\n\r\n')]
        frames=I.SipRecords().feed(b'\r\n\r\n'+b'\r\n'.join(payloads))
        self.assertEqual(frames,[p.decode() for p in payloads])

    def test_pipelined_one_byte(self):
        messages=[make(body=('ü'*300).encode()),make('INVITE'),make('CANCEL')]
        frames=[]
        reader=I.SipRecords()
        for b in b''.join(messages): frames.extend(reader.feed(bytes([b])))
        self.assertEqual(frames,[r.decode() for r in messages])

    def test_incomplete(self):
        rd=I.SipRecords()
        self.assertEqual(rd.feed(make(length=b'8')+b'bytes'),[])
        self.assertEqual(len(rd.feed(b'123')),1)

    def test_compact_headers(self):
        self.assertEqual(I.SipRecords().feed(make(compact=True)),[make().decode()])

    def test_folded(self):
        msg=I.SipRecords().feed(make(headers=b'Supported: timer,\r\n\t100rel\r\n'))[0]
        self.assertEqual(I.header(msg,'Supported'),'timer, 100rel')

    def test_spacing(self):
        msg=make(body=b'a', length=b' \t0001\t').replace(b'Content-Length:',b'content-LENGTH :')
        self.assertEqual(len(I.SipRecords().feed(msg)),1)

    def test_unusable_length(self):
        for size in (None,b'',b'1 2',b'+1',b'-1',b'1.2',b'\x001',b'65536',b'1'*100):
            with self.subTest(size=size),self.assertRaises(ValueError):I.SipRecords().feed(make(length=size))

    def test_two_lengths(self):
        for h in (b'Content-Length: 0',b'L: 1',b'l: 0'):
            with self.subTest(h=h),self.assertRaises(ValueError):
                I.SipRecords().feed(make(headers=h+b'\r\n'))

    def test_header_bounds(self):
        for prefix in (b'X'*16388,b'\x00missing\r\n\r\n',b'INVITE bare\r\nContent-Length: 0\r\n\r\n',
                       make(headers=b'X: abc\x00xyz\r\n'),make(headers=b'X: 1\r\n'*170),
                       make(headers=b'X: 1\nX: 2\r\n'),make(headers=b'broken\r\n')):
            with self.assertRaises(ValueError):I.SipRecords().feed(prefix)

    def test_incomplete_envelope(self):
        for k in (b'Call-ID:',b'Via:',b'CSeq:',b'From:',b'To:'):
            with self.assertRaises(ValueError):I.SipRecords().feed(make().replace(k,b'Omitted:'))

    def test_large_valid(self):
        frames=I.SipRecords().feed(make(body=b'a'*65535))
        self.assertTrue(frames[0].endswith('a'*65535))

    def test_partial_next(self):
        rd=I.SipRecords()
        first,second=make(),make('INVITE',b'data')
        self.assertEqual(rd.feed(first+second[:-1]),[first.decode()])
        self.assertEqual(rd.feed(second[-1:]),[second.decode()])

    def test_too_many_combined(self):
        with self.assertRaises(ValueError):I.SipRecords().feed(make()*33)

class Server(unittest.TestCase):
    def setUp(self):
        self.seen=[]
        self.ch=I.ImsInbound('2001:db8::1','2001:db8::2',5100,5200,11,22,self.seen.append)
        self.addCleanup(self.ch.close)

    def remember(self,cmd='NOTIFY',serial=1):
        m=make(cmd,serial=serial).decode()
        self.ch.pending.append(m)
        spi,got=self.ch.take()
        self.assertEqual((spi,got),(11,m))
        return 'SIP/2.0 200 OK\r\n'+m.partition('\r\n')[2]

    def test_no_idle_descriptors(self):
        self.assertEqual(self.ch.readers(),[])
        self.ch.close()
        self.assertEqual(self.ch.readers(),[])

    def test_response_on_same_socket(self):
        a,b=socket.socketpair()
        self.addCleanup(b.close)
        self.ch.conn=a
        reply=self.remember()
        with patch.object(self.ch,'flush') as flush:self.assertTrue(self.ch.answer(reply,None))
        self.assertEqual(b.recv(4096),reply.encode())
        self.assertEqual(a.gettimeout(),0)
        self.assertIn('IMS stream reply-200',self.seen)
        flush.assert_called_once()

    def test_no_response_for_different_request(self):
        reply=self.remember()
        self.assertFalse(self.ch.answer(reply.replace('1 NOTIFY','2 NOTIFY'),None))
        self.assertFalse(self.ch.answer(reply.replace('branch=fixture','branch=other'),None))

    def test_expired_flow(self):
        reply=self.remember('INVITE')
        with self.assertRaises(OSError):self.ch.answer(reply,None)
        self.ch.epoch+=1
        self.ch.conn=Mock()
        with self.assertRaises(OSError):self.ch.answer(reply,None)
        self.ch.conn.sendall.assert_not_called()

    def test_write_failure(self):
        sock=self.ch.conn=Mock()
        sock.sendall.side_effect=socket.timeout
        with self.assertRaises(OSError):self.ch.answer(self.remember(),None)
        self.assertIsNone(self.ch.conn)
        sock.close.assert_called_once()

    def test_cache(self):
        for serial in range(270):self.remember('OPTIONS',serial)
        self.assertEqual(len(self.ch.replies),256)

    def test_log_labels(self):
        self.remember('PRIVATE')
        self.assertEqual(self.seen,['IMS stream rx-other'])

    def test_close_clears_inputs(self):
        self.ch.pending.append(make().decode())
        self.ch.records.feed(b'OPTIONS ')
        self.ch.disconnect()
        self.assertFalse(self.ch.pending)
        self.assertFalse(self.ch.records.parts)

    def test_invalid_association_never_allocates(self):
        with patch.object(I,'_private_listener') as start:
            for segment in (bytes(10),bytes(30),bytes(80)):
                for spi in (11,22):
                    self.assertFalse(self.ch.matches(spi,segment))
                    self.ch.receive(spi,segment,None)
            start.assert_not_called()

    def test_read_fragmented(self):
        a,b=socket.socketpair()
        self.addCleanup(b.close)
        self.ch.conn=a
        first=make('INVITE')
        b.sendall(first[:-1])
        self.ch.process([a],None)
        self.assertFalse(self.ch.pending)
        b.sendall(first[-1:]+make('CANCEL'))
        self.ch.process([a],None)
        self.assertEqual([self.ch.take()[1].partition(' ')[0] for _ in range(2)],['INVITE','CANCEL'])
        b.close()
        self.ch.process([a],None)
        self.assertIsNone(self.ch.conn)

    def test_malformed_stream_closes_only_stream(self):
        a,b=socket.socketpair()
        self.addCleanup(b.close)
        self.ch.conn=a
        b.sendall(make(length=None))
        self.ch.process([a],None)
        self.assertIsNone(self.ch.conn)
        self.assertIn('IMS stream framing-error',self.seen)

if __name__=='__main__':unittest.main()
