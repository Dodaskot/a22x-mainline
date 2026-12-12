"""Only numeric time between idle readiness and admitting reads, never a request identity."""
import unittest
from unittest.mock import patch, Mock
import test_cs_return as radio

A=radio.A


class RadioWait(unittest.TestCase):
    setUp = radio.RadioClock.setUp
    edge = radio.RadioClock.edge

    def rows(self):
        return [v.args for v in A.log.call_args_list if v.args[0].startswith('idle radio')]

    def test_wait_observed_once(self):
        self.edge()
        self.peer.send(b'OPTIONS test')
        self.s.idle_request=Mock()
        with patch.object(self.s.cmds,'poll') as poll:
            for _ in range(3):
                self.s.step(0)
                self.now+=.1
            self.assertEqual([x.args[0] for x in poll.call_args_list if x.args[0]], [.1]*3)
        self.network.receive.assert_not_called()
        self.assertEqual(self.rows(),[('idle radio wait','socket')])
        self.lte=True
        self.s.step(0)
        self.assertEqual(self.rows()[-1],('idle radio resumed ms',300))
        self.assertIsNone(self.s.ready_since)
        self.s.idle_request.assert_called_once_with('OPTIONS test')

    def test_no_socket_data_no_extra_wait(self):
        self.edge()
        with patch.object(self.s.cmds,'poll') as poll:
            self.s.step(0)
            poll.assert_called_once_with(0)
        self.assertFalse(self.rows())

    def test_pending_superseded(self):
        self.edge()
        self.network.has_pending.return_value=True
        with patch.object(self.s.cmds,'poll'):
            self.s.step(0)
        self.assertEqual(self.rows(),[('idle radio wait','pending')])
        self.pdn=None
        self.s.step(0)
        self.assertIsNone(self.s.ready_since)
        self.assertFalse(self.s.registered)
        self.assertEqual(self.rows(),[('idle radio wait','pending')])

    def test_normal_lte(self):
        self.peer.send(b'OPTIONS test')
        self.s.idle_request=Mock()
        self.s.step(0)
        self.s.idle_request.assert_called_once_with('OPTIONS test')
        self.assertFalse(self.rows())

    def wait_on_socket(self):
        self.edge()
        self.peer.send(b'OPTIONS test')
        self.s.idle_request=Mock()
        with patch.object(self.s.cmds,'poll'):
            self.s.step(0)
        self.assertIsNotNone(self.s.ready_since)

    def test_outgoing_reader_resets_the_interval(self):
        self.wait_on_socket()
        self.lte=True
        self.s.outgoing=lambda _:self.sock.recv(32)
        self.s.cmds.queue.append(('call','fixture'))
        self.s.step(0)
        self.assertIsNone(self.s.ready_since)
        self.now+=120
        self.assertEqual(self.rows(),[('idle radio wait','socket')])

    def test_no_more_data_invalidates_wait(self):
        self.wait_on_socket()
        self.sock.recv(32)
        with patch.object(A.select,'select',return_value=([],[],[])) as select:
            self.s.step()
            self.assertEqual(select.call_args.args[-1],0)
        self.assertIsNone(self.s.ready_since)

    def test_pending_replaces_socket(self):
        self.wait_on_socket()
        self.network.has_pending.return_value=True
        self.lte=True
        self.s.step(0)
        self.s.idle_request.assert_called_once()
        self.assertIsNone(self.s.ready_since)
        self.assertEqual(self.rows(),[('idle radio wait','socket')])

    def test_log_write_error_does_not_stop_reception(self):
        def fail_only_diagnostic(*args):
            if args[0].startswith('idle radio'):
                raise OSError('fixture')
        A.log.side_effect = fail_only_diagnostic
        self.wait_on_socket()
        self.lte=True
        self.s.step(0)
        self.s.idle_request.assert_called_once()
        self.assertTrue(self.s.registered)


if __name__=='__main__':unittest.main()
