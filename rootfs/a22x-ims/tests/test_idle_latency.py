"""In-memory modem and peer exercising the packaged service on local socket pairs."""
from contextlib import ExitStack
import hashlib
import os
from pathlib import Path
import select
import socket
import sys
import threading
import time
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from test_refresh_mt import A, Fixture, I, request, response
from test_reg_event_with_mt import notification

REAL_SELECT = select.select
REAL_ESP = I.Esp


class Wire:
    def __init__(self, fd, peer):
        self.fd = fd
        self.peer = peer

    def fileno(self):
        return self.fd.fileno()

    def recvfrom(self, size):
        return self.fd.recv(size), (self.peer, 0)

    def sendto(self, data, target):
        return self.fd.send(data)


def association(fd, local, peer):
    transport = REAL_ESP.__new__(REAL_ESP)
    transport.me, transport.peer = local, peer
    transport.peer_address = socket.inet_pton(socket.AF_INET6, peer)
    transport.seq, transport.received, transport.key = {}, {}, bytes(20)
    transport.out = Wire(fd, peer)
    return transport


class Dispatch(unittest.TestCase):
    def setUp(self):
        a, b = socket.socketpair(type=socket.SOCK_DGRAM)
        self.addCleanup(a.close)
        self.addCleanup(b.close)
        self.fd_ue, self.fd_peer = a, b
        stack = self.enterContext(ExitStack())
        self.fixture = Fixture(stack, 'idle')
        self.s = self.fixture.service
        self.ua = self.s.ims
        self.s.refresh_at = self.fixture.clock.now + 600
        self.s.cmds.closed = True  # no control descriptor in these simulated tests
        self.enterContext(patch.object(self.ua, 'register', return_value=(
            'SIP/2.0 200 Fixture\r\nP-Associated-URI: <sip:fixture@example.invalid>\r\n'
            f'Contact: {self.ua.contact()};expires=600\r\nContent-Length: 0\r\n\r\n')))
        self.enterContext(patch.object(I, 'Ims', return_value=self.ua))
        self.s.register()
        self.sub = self.s.subscription
        self.assertTrue(self.sub.pending.startswith('SUBSCRIBE '))

    def schedule(self, delay, text):
        self.fixture.peer.schedule('old', delay, text)

    def final(self):
        return response(self.sub.pending, 200, 'Expires: 600\r\n')

    def test_notify_before_and_queued_with_subscribe_final(self):
        self.schedule(0, notification(self.sub, 1))
        self.schedule(0, self.final())
        start = self.fixture.clock.now
        self.s.step()
        self.s.step()
        self.assertEqual(self.sub.last_seq, 1)
        self.assertFalse(self.sub.pending)
        self.assertEqual(self.fixture.clock.now, start)

    def test_notify_after_final_does_not_wait_for_idle_timer(self):
        self.schedule(.01, self.final())
        self.schedule(.2, notification(self.sub, 1))
        start = self.fixture.clock.now
        self.s.step()
        self.s.step()
        self.assertEqual(self.sub.last_seq, 1)
        self.assertAlmostEqual(self.fixture.clock.now - start, .2)

    def test_first_notify_sent_after_12_seconds(self):
        self.schedule(0, self.final())
        self.schedule(12, notification(self.sub, 1))
        start = self.fixture.clock.now
        for _ in range(3):
            self.s.step()
        self.assertEqual(self.sub.last_seq, 1)
        self.assertEqual(self.fixture.clock.now - start, 12)

    def test_preexisting_deferred_invite_after_initial_registration(self):
        self.schedule(0, self.final())
        self.ua._defer_request(request('INVITE'))
        self.schedule(.013, request('CANCEL'))
        start = self.fixture.clock.now
        self.s.step()
        self.assertTrue(self.fixture.peer.replies('INVITE', 180))
        self.assertTrue(self.fixture.peer.replies('INVITE', 487))
        self.assertAlmostEqual(self.fixture.clock.now - start, .013)

    def test_queued_invite_keeps_ringing_window_after_lte_returns(self):
        self.schedule(0, self.final())
        self.s.step()
        start = self.fixture.clock.now
        self.s.checked = start
        self.s.cs_return_until = start + A.CS_RETURN_GRACE
        self.s.cmds.poll = self.fixture.clock.sleep
        self.enterContext(patch.object(A, 'on_lte', side_effect=lambda: self.fixture.clock.now >= start + .020))
        self.schedule(0, request('INVITE'))
        self.schedule(.400, request('CANCEL'))
        self.s.step()
        self.assertFalse(self.fixture.peer.replies('INVITE', 180))
        for _ in range(10):
            self.s.step()
            if self.fixture.peer.replies('INVITE', 487):
                break
        ring = self.fixture.peer.replies('INVITE', 180)[0].at - start
        end = self.fixture.peer.replies('INVITE', 487)[0].at - start
        print(f'simulated radio return at 20 ms, ring at {ring * 1000:.0f} ms, CANCEL processed at {end * 1000:.0f} ms')
        self.assertGreaterEqual(ring, .020)
        self.assertGreater(end - ring, .250)

    def test_existing_select_wakes_on_real_local_authenticated_datagram(self):
        self.schedule(0, self.final())
        self.s.step()
        self.enterContext(patch.object(A.select, 'select', REAL_SELECT))
        self.enterContext(patch.object(I, 'time', time))
        self.ua.esp = association(self.fd_ue, self.ua.me, self.ua.pcscf)
        peer = association(self.fd_peer, self.ua.pcscf, self.ua.me)
        sent = []

        def deliver():
            sent.append(time.monotonic())
            peer.send(self.ua.spi_s, self.ua.p_pc, self.ua.ps, notification(self.sub, 1).encode())

        timer = threading.Timer(.2, deliver)
        timer.start()
        self.addCleanup(timer.join)
        self.s.step(timeout=1.5)
        elapsed = time.monotonic() - sent[0]
        self.assertEqual(self.sub.last_seq, 1)
        reply = peer.recv({self.ua.p_spi_s}, .05)
        self.assertIsNotNone(reply)
        self.assertEqual(I.status(reply[1]), 200)
        self.assertLess(elapsed, .5)
        print(f'local socket: NOTIFY handled and 200 sent within {elapsed * 1000:.1f} ms of injection')


class Provenance(unittest.TestCase):
    def test_qualified_service_and_transport(self):
        for module, digest in [(I, '4dffe2cadb7600f65f07886772d9a4abc930d252a3979d03e335ab7b4ad5f249'),
                               (A, '1746472bf7accb4249e97c0dd3df07a49ed31ed23cca66705d16e9c9daf7b6a3')]:
            self.assertEqual(hashlib.sha256(Path(module.__file__).read_bytes()).hexdigest(), digest)


if __name__ == '__main__':
    unittest.main()
