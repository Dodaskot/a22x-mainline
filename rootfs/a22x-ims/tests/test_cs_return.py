"""Offline registration, clock, command pipe and datagram scenarios. No modem or network access."""
from pathlib import Path
import os
import socket
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))
import a22x_ims as A

real_on_lte = A.on_lte


class SilentProxy(unittest.TestCase):
    def test_existing_deregister_waits_for_current_and_two_advertised_proxies(self):
        clock = [0.0]
        peer = object.__new__(A.I_.Ims)
        peer.pc, peer.ps, peer.spi_c, peer.spi_s = 5061, 5062, 1, 2
        peer.server, peer.cseq, peer.dom, peer.client = 'fixture', 1, 'fixture', 'fixture'
        peer.send, peer.contact = Mock(), lambda: 'fixture'
        peer.authorization, peer._register = lambda: 'fixture', lambda *args: 'REGISTER fixture'
        def drop_protected(spis, remaining):
            clock[0] += remaining
        peer.esp = Mock()
        peer.esp.recv.side_effect = drop_protected
        retry = object.__new__(A.I_.Ims)
        retry.proxies, retry.esp = ('first', 'second'), None
        retry.pc, retry.impi, retry.dom, retry.client, retry.me = peer.pc, 'fixture', peer.dom, peer.client, 'fixture'
        retry._register, retry.contact = peer._register, peer.contact
        sock = Mock()
        def drop_plain(size):
            clock[0] += sock.settimeout.call_args.args[0]
            raise socket.timeout()
        sock.recv.side_effect = drop_plain
        from unittest.mock import MagicMock
        opened = MagicMock()
        opened.__enter__.return_value = sock
        with patch.object(A.time, 'monotonic', lambda: clock[0]), patch.object(A.I_, 'Ims', lambda: retry), \
                patch.object(socket, 'socket', return_value=opened), patch('builtins.print'):
            self.assertFalse(peer.deregister())
        self.assertEqual(clock[0], 36)
        self.assertEqual(peer.send.call_count, 3)
        self.assertEqual(sock.send.call_count, 6)


class RadioClock(unittest.TestCase):
    def setUp(self):
        self.now = 100.0
        self.lte = True
        self.pdn = ('proxy-A', 'local-A')
        self.controls = []
        self.network = Mock()
        self.sock, self.peer = socket.socketpair()
        self.addCleanup(self.peer.close)
        self.addCleanup(self.sock.close)
        self.network.esp.out = self.sock
        self.network.esp.close.side_effect = self.sock.close
        self.network.has_pending.return_value = False
        self.network.receive.side_effect = lambda _: self.sock.recv(32).decode()
        self.network.contact.return_value = '<sip:fixture@[2001:db8::1]:5062>'
        self.network.register.return_value = 'SIP/2.0 200 OK\r\nContact: %s;expires=100\r\n\r\n' % self.network.contact()
        r, self.writer = os.pipe()
        self.addCleanup(os.close, r)
        self.addCleanup(os.close, self.writer)
        self.temp = self.enterContext(tempfile.TemporaryDirectory())
        for module, name, value in [(A, 'MARK', self.temp + '/mark'), (A, 'elapsed', lambda: self.now),
                                    (A.time, 'monotonic', lambda: self.now), (A.time, 'time', lambda: self.now),
                                    (A, 'on_lte', lambda: self.lte), (A, 'ims_session', lambda: self.pdn),
                                    (A.I_, 'Ims', lambda: self.network), (A.co, 'modem', Mock()),
                                    (A.co, 'ims_state', Mock(return_value=True)),
                                    (A, 'say', self.controls.append), (A, 'log', Mock())]:
            self.enterContext(patch.object(module, name, value))
        self.s = A.Service(A.Commands(r))
        self.s.upkeep()

    def edge(self):
        self.lte = False
        self.now += A.CHECK
        self.s.step(0)
        self.assertTrue(self.s.registered)
        self.network.deregister.assert_not_called()

    def dial(self):
        self.s.outgoing = Mock()
        os.write(self.writer, b'call 555\n')
        self.s.step(0)
        self.s.outgoing.assert_not_called()
        self.assertEqual(self.controls[-1], 'fallback not-registered')

    def test_return_and_incoming_before_next_periodic_radio_check(self):
        self.edge()
        self.lte = True
        self.now += 3
        self.peer.send(b'INVITE fixture')
        self.s.idle_request = Mock()
        self.s.step(0)
        self.s.idle_request.assert_called_once_with('INVITE fixture')
        self.network.register.assert_called_once()
        self.network.deregister.assert_not_called()

    def test_readable_while_edge_stays_queued_for_return(self):
        self.edge()
        self.peer.send(b'INVITE fixture')
        self.s.idle_request = Mock()
        with patch.object(self.s.cmds, 'poll') as poll:
            self.s.step(0)
            poll.assert_any_call(A.READY_RADIO_RECHECK)
        self.network.receive.assert_not_called()
        self.s.idle_request.assert_not_called()
        self.lte = True
        self.s.step(0)
        self.s.idle_request.assert_called_once_with('INVITE fixture')

    def test_edge_makes_outgoing_fall_back_without_network_wait(self):
        self.edge()
        self.dial()
        self.network.deregister.assert_not_called()

    def test_pdn_removed_exits_even_inside_grace(self):
        self.edge()
        self.pdn = None
        self.s.step(0)
        self.assertFalse(self.s.registered)
        self.network.esp.close.assert_called_once()
        self.network.deregister.assert_not_called()
        self.assertTrue(Path(A.MARK).exists())

    def test_pdn_changed_on_return_closes_association_before_invite(self):
        self.edge()
        self.lte = True
        self.pdn = ('proxy-B', 'local-B')
        self.peer.send(b'INVITE old')
        self.s.idle_request = Mock()
        self.s.step(0)
        self.s.idle_request.assert_not_called()
        self.network.esp.close.assert_called_once()
        self.network.deregister.assert_not_called()

    def test_long_loss_yields_without_blocking_for_deregister(self):
        self.edge()
        self.now += A.CS_RETURN_GRACE + 1
        self.s.step(0)
        self.assertFalse(self.s.registered)
        self.assertTrue(Path(A.MARK).exists())
        self.network.deregister.assert_not_called()
        self.lte = True
        self.now += A.CHECK
        replacement = Mock()
        replacement.contact.return_value = self.network.contact.return_value
        replacement.register.return_value = self.network.register.return_value
        with patch.object(A.I_, 'Ims', return_value=replacement) as created:
            self.s.upkeep()
        created.assert_called_once_with()
        self.network.deregister.assert_not_called()
        replacement.refresh.assert_not_called()
        replacement.register.assert_called_once_with(A.EXPIRES)
        self.assertIs(self.s.ims, replacement)

    def test_return_after_grace_blocks_queued_dial(self):
        self.edge()
        self.now += A.CS_RETURN_GRACE + 1
        self.lte = True
        self.dial()

    def test_registered_mask_requires_n063_packet_domain(self):
        state = Path(self.temp) / 'state'
        with patch.object(A, 'STATE', str(state)):
            for mask, act, wanted in [(0,33,False),(4,33,False),(8,33,True),(12,33,True),(12,3,False)]:
                state.write_text(f'registered={mask} domain=3 state=2 act={act} scg=0\n')
                self.assertEqual(real_on_lte(), wanted)

    def test_lease_expiry_blocks_queued_dial_before_upkeep(self):
        self.now = self.s.valid_until
        self.dial()
        self.s.step(0)
        self.assertFalse(self.s.registered)

    def test_existing_dialog_not_ended_by_new_call_admission_deadline(self):
        self.now = self.s.valid_until
        self.network.refresh.return_value = self.network.register.return_value
        self.s.check_session()
        self.assertTrue(self.s.registered)
        self.network.refresh.assert_called_once()

    def test_different_pdn_blocks_queued_dial_before_upkeep(self):
        self.pdn = ('proxy-B', 'local-B')
        self.dial()

    def test_lease_expiry_blocks_return_after_suspend(self):
        self.edge()
        self.lte = True
        self.now += 100
        self.peer.send(b'INVITE stale')
        self.s.idle_request = Mock()
        self.s.step(0)
        self.s.idle_request.assert_not_called()
        self.assertFalse(self.s.registered)

    def test_return_grace_and_journal_share_the_refreshed_local_binding_lifetime(self):
        self.network.refresh.return_value = ('SIP/2.0 200 OK\r\n'
            'Contact: <sip:other@[2001:db8::2]:5062>;expires=7100\r\n'
            'Contact: %s;expires=25\r\n\r\n' % self.network.contact())
        self.s.refresh()
        self.assertEqual(self.s.valid_until, self.now + 25)
        self.assertEqual(self.s.valid_until, self.s.marker.current)
        self.assertEqual(Path(A.MARK).read_bytes(), b'ttl 25\n')
        self.edge()
        self.assertEqual(self.s.cs_return_until, self.s.valid_until)
        self.now = self.s.valid_until + 1
        self.s.step(0)
        self.assertFalse(self.s.registered)
        self.assertFalse(Path(A.MARK).exists())
        self.network.deregister.assert_not_called()

    def test_no_refresh_or_busy_wait_when_due_on_edge(self):
        self.edge()
        self.s.refresh_at = self.now - 1
        with patch.object(A.select, 'select', return_value=([], [], [])) as select_call:
            self.s.step()
        self.network.refresh.assert_not_called()
        self.assertGreater(select_call.call_args.args[-1], 0.1)

    def test_quit_on_edge_preserves_cleanup_marker(self):
        self.edge()
        os.write(self.writer, b'quit\n')
        self.s.run()
        self.assertFalse(self.s.registered)
        self.network.esp.close.assert_called_once()
        self.network.deregister.assert_not_called()
        self.assertTrue(Path(A.MARK).exists())

    def test_quit_on_usable_pdn_removes_binding(self):
        self.s.deregister()
        self.network.deregister.assert_called_once()
        self.assertFalse(Path(A.MARK).exists())


if __name__ == '__main__':
    unittest.main()
