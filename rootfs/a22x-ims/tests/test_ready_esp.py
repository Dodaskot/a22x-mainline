"""Use real ready file descriptors to exercise the two-association polling primitive."""
from contextlib import ExitStack
import socket
import select
import unittest
from unittest.mock import Mock, patch

from test_refresh_mt import I


class PrivateDatagram:
    def __init__(self, sock, peer):
        self.sock, self.peer = sock, peer

    def fileno(self):
        return self.sock.fileno()

    def recvfrom(self, size):
        return self.sock.recv(size), (self.peer, 0)


class ReadyReceiver(unittest.TestCase):
    def test_receive_once_after_select_on_two_associations(self):
        ue, peer = '2001:db8::1', '2001:db8::9'
        with ExitStack() as stack:
            readers, writers = [], []
            for key, spi in [(b'a' * 16, 11), (b'b' * 16, 22)]:
                rx, tx = socket.socketpair(type=socket.SOCK_DGRAM)
                stack.callback(rx.close)
                stack.callback(tx.close)
                with patch.object(socket, 'socket', return_value=Mock()):
                    sender, receiver = I.Esp(peer, ue, key), I.Esp(ue, peer, key)
                receiver.out = PrivateDatagram(rx, peer)
                readers.append((receiver, spi))
                writers.append((sender, tx))

            for sender, spi, event in [(writers[0][0], 11, 'old'), (writers[1][0], 22, 'new')]:
                sender.send(spi, 6100, 5062, event.encode())
                wire = sender.out.sendto.call_args.args[0]
                for _, tx in writers:
                    tx.send(wire)

            # IP protocol sockets can both see a copy. Each instance verifies
            # its own SPI, key and sequence while the caller drives select().
            seen = []
            for _ in range(2):
                ready, _, _ = select.select([receiver.out for receiver, spi in readers], [], [], 0)
                self.assertEqual(len(ready), 2)
                for receiver, spi in readers:
                    msg = receiver.recv({spi}, 0)
                    if msg:
                        seen.append(msg)
            self.assertEqual(seen, [(11, 'old'), (22, 'new')])


if __name__ == '__main__':
    unittest.main()
