"""Private in-process SIP peer. Every modem, socket and clock comes from the refresh fixture."""
import base64
from contextlib import ExitStack
import os
from pathlib import Path
import sys
import threading
import unittest
from unittest.mock import patch

sys.path.insert(0, os.environ.get('D13_VOLTE_DIR', str(Path(__file__).resolve().parent)))
import test_refresh_mt as peer

I = peer.I


class CancelRefresh(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.f = peer.Fixture(stack, 'controlled')
        self.ua = self.f.service.ims
        self.f.peer.send = self.f.peer.sent.append
        self.addCleanup(self.f.unexpected_socket.assert_not_called)
        self.addCleanup(self.ua.stop_refresh)

    def start(self):
        self.ua.start_refresh(7200, self.f.service.valid_until)
        return self.ua.refresh_exchange

    def grant(self, request):
        return peer.response(request, 200, 'Contact: ' + self.ua.contact() + ';expires=600\r\n')

    def challenge(self, exchange):
        nonce = base64.b64encode(bytes(32)).decode()
        extra = (f'WWW-Authenticate: Digest realm="example.invalid",nonce="{nonce}"\r\n'
                 'Security-Server: ipsec-3gpp;spi-c=401;spi-s=402;port-c=6201;port-s=6200\r\n')
        self.assertTrue(exchange.consume(exchange.old, peer.response(exchange.message, 401, extra)))

    def test_notify_ack_precedes_cancellation_and_old_grant_is_ignored(self):
        exchange = self.start()
        self.ua.reg_handler = self.on_own_loss
        notify = peer.request('NOTIFY', 'reg-dialog').replace('Content-Length:', 'Event: reg\r\nContent-Length:')
        self.f.peer.schedule('old', 0, notify)
        self.f.peer.schedule('old', 0.1, self.grant(exchange.message))
        probe = peer.request('OPTIONS', 'still-reachable')
        self.f.peer.schedule('old', 0.2, probe)
        self.assertIsNone(self.ua.receive(1))
        self.assertEqual(len(self.f.peer.replies('NOTIFY', 200)), 1)
        self.assertIsNone(self.ua.refresh_exchange)
        self.assertFalse(exchange.old.esp.closed)
        self.assertEqual(self.ua.transactions[False, I.transaction_key(notify)], exchange.old)
        self.assertIsNone(self.ua.receive(1))
        self.assertIsNone(self.ua.poll_refresh())
        self.assertEqual(self.ua.receive(1), probe)
        self.assertFalse(self.f.renewals)

    def on_own_loss(self, message):
        self.ua.answer(peer.response(message, 200))
        self.ua.cancel_refresh()
        return True

    def test_completed_but_unpublished_grant_cannot_extend_marker(self):
        exchange = self.start()
        grant = self.grant(exchange.message)
        self.assertTrue(exchange.consume(exchange.old, grant))
        self.assertTrue(exchange.done)
        self.assertEqual(exchange.response, grant)
        self.ua.cancel_refresh()
        self.ua.cancel_refresh()
        self.assertIsNone(exchange.response)
        self.assertIsNone(self.ua.poll_refresh())
        self.assertFalse(exchange.consume(exchange.old, grant))
        self.assertFalse(self.f.renewals)

    def test_fresh_register_accepts_only_its_own_final(self):
        previous = self.start()
        stale = self.grant(previous.message)
        self.ua.cancel_refresh()
        current = self.start()
        self.assertNotEqual(I.transaction_key(current.message), I.transaction_key(previous.message))
        current_grant = self.grant(current.message)
        self.f.peer.schedule('old', 0, stale)
        self.f.peer.schedule('old', 0.1, current_grant)
        self.assertIsNone(self.ua.receive(1))
        self.assertIsNone(self.ua.poll_refresh())
        self.assertIsNone(self.ua.receive(1))
        self.assertEqual(self.ua.poll_refresh(), current_grant)

    def test_loss_before_authenticated_200_disposes_only_candidate(self):
        exchange = self.start()
        self.challenge(exchange)
        exchange.keys.result(timeout=2)
        self.assertIsNone(self.ua.poll_refresh())
        self.assertIsNotNone(exchange.new)
        self.ua.cancel_refresh()
        self.assertTrue(exchange.new.esp.closed)
        self.assertIs(self.ua.esp, exchange.old.esp)
        self.assertFalse(exchange.old.esp.closed)
        self.assertNotIn(exchange.new, self.ua._paths())
        self.assertFalse(exchange.consume(exchange.new, self.grant(exchange.message)))
        self.assertIsNone(self.ua.poll_refresh())

    def test_cancel_during_sim_aka_is_nonblocking_and_serializes_subsequent_aka(self):
        started, release = threading.Event(), threading.Event()

        def sim(*unused):
            started.set()
            if not release.wait(2):
                raise AssertionError('cancel blocked while a simulated SIM command was in flight')
            raise RuntimeError('simulated SIM failure from the discarded transaction')

        with patch.object(I, 'aka', sim):
            self.addCleanup(release.set)
            exchange = self.start()
            self.challenge(exchange)
            self.assertTrue(started.wait(1))
            try:
                self.ua.cancel_refresh()
                future = self.ua.cancelled_aka
                self.assertFalse(future.done())
                self.assertIsNone(self.start())
                self.assertEqual(len(self.f.peer.sent), 1)
            finally:
                release.set()
            with self.assertRaises(RuntimeError):
                future.result(timeout=1)
            self.assertIsNotNone(self.start())
            self.assertIsNone(self.ua.cancelled_aka)
            self.assertEqual(len(self.f.peer.sent), 2)
            self.assertNotIn('new', self.f.peer.legs)

    def test_old_invite_cancel_and_failure_ack_keep_association_through_own_loss(self):
        dialog = 'outbound'
        self.ua.send(peer.request('INVITE', dialog))
        old = self.ua.protected_path()
        self.ua.esp = self.f.peer.create_esp()
        self.ua.pc, self.ua.p_spi_s, self.ua.p_ps = 5071, 402, 6200
        self.ua.retire(old, self.f.clock.now + 200)
        self.start()
        self.ua.cancel_refresh()
        self.assertIn(old, self.ua.old_paths)
        self.ua.send(peer.request('CANCEL', dialog))
        self.ua.send(peer.request('ACK', dialog))
        ack = peer.request('ACK', dialog).replace('branch=z9hG4bKoutbound1', 'branch=z9hG4bKfresh')
        self.ua.send(ack)
        self.ua.send(peer.request('CANCEL', 'other-dialog'))
        self.ua.send(peer.request('BYE', dialog, sequence=2))
        sent = self.f.peer.sent[-5:]
        self.assertEqual([p.leg for p in sent], ['old', 'old', 'new', 'new', 'new'])
        self.assertEqual([(p.spi, p.sport, p.dport) for p in sent[:2]], [(202, 5061, 6100)] * 2)
        self.f.clock.now += 33
        self.ua.send(peer.request('CANCEL', dialog))
        self.assertTrue(old.esp.closed)
        self.assertEqual(self.f.peer.sent[-1].leg, 'new')


if __name__ == '__main__':
    unittest.main()
