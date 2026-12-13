"""Exercise REGISTER, two SA changes and withdrawal against an in-memory registrar."""
import base64
import contextlib
from io import StringIO
import itertools
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock, mock_open, patch


sys.path.insert(0, str(Path(__file__).resolve().parent))
import ims


TEST_USER = '001010000000001'
FOREIGN = f'<sip:{TEST_USER}@[2001:db8::f]:5062>'
PEER_SERVER_PORT = 6200


def response(request, status, fields):
    headers = [f'SIP/2.0 {status}']
    for name in ('Via', 'Call-ID', 'CSeq'):
        headers.append(f'{name}: {ims.header(request, name)}')
    return '\r\n'.join([*headers, *fields, 'Content-Length: 0', '', ''])


def parameters(request):
    return dict(p.split('=', 1) for p in ims.header(request, 'Security-Client').split(';')[1:])


class Registrar:
    def __init__(self):
        self.bindings = {FOREIGN: 3600}
        self.challenge_next = False
        self.challenge_count = 0
        self.cseqs = []
        self.transports = []

    def reply(self, request, association=None):
        self.cseqs.append(int(ims.header(request, 'CSeq').split()[0]))
        if association is None or self.challenge_next:
            self.challenge_next = False
            self.challenge_count += 1
            generation = self.challenge_count
            nonce = base64.b64encode(bytes([generation]) * 32).decode()
            return response(request, '401 Unauthorized', [
                f'WWW-Authenticate: Digest realm="ims.example.invalid",nonce="{nonce}"',
                f'Security-Server: ipsec-3gpp;spi-c={20 + generation};spi-s={30 + generation};'
                f'port-c={6300 + generation};port-s={PEER_SERVER_PORT}',
            ])

        # A regular re-REGISTER may offer fresh parameters without changing
        # the established SA. Only the first send on a new transport installs it.
        if association.incoming_spi is None:
            association.incoming_spi = int(parameters(request)['spi-s'])
        contact = ims.header(request, 'Contact').partition('>')[0] + '>'
        expires = int(ims.header(request, 'Expires'))
        if expires:
            self.bindings[contact] = expires
        else:
            self.bindings.pop(contact, None)
        return response(request, '200 OK', [
            f'Contact: {uri};expires={life}' for uri, life in self.bindings.items()
        ])

    def make_transport(self, me, peer, key):
        association = Association(self, self.challenge_count)
        self.transports.append(association)
        return association


class Association:
    def __init__(self, registrar, generation):
        self.registrar = registrar
        self.generation = generation
        self.incoming_spi = None
        self.closed = False

    def send(self, spi, src, dst, payload):
        if self.closed or dst != PEER_SERVER_PORT or spi != 30 + self.generation:
            raise AssertionError('wrong active transport for protected REGISTER')
        request = payload.decode()
        if self.incoming_spi is None and src != int(parameters(request)['port-c']):
            raise AssertionError('client port differs from the accepted offer')
        self.reply = self.registrar.reply(request, self)

    def recv(self, spis, timeout):
        if self.incoming_spi not in spis:
            raise AssertionError('protected response did not use the negotiated SPI')
        return self.incoming_spi, self.reply

    def close(self):
        self.closed = True


class Reauthentication(unittest.TestCase):
    def setUp(self):
        self.registrar = Registrar()
        self.enterContext(contextlib.redirect_stdout(StringIO()))
        # The UDP socket and ESP transport are the network boundary. Production
        # registration, AKA message handling and transaction matching run intact.
        udp = self.enterContext(patch.object(ims.socket, 'socket')).return_value.__enter__.return_value
        udp.send.side_effect = lambda payload: setattr(udp, 'answer', self.registrar.reply(payload.decode()))
        udp.recv.side_effect = lambda size: udp.answer.encode()
        self.enterContext(patch.object(ims, 'Esp', side_effect=self.registrar.make_transport))
        self.enterContext(patch.object(ims, 'open', mock_open(read_data='2001:db8:ff::100 2001:db8::9 ::'), create=True))
        self.enterContext(patch.object(ims.subprocess, 'run', return_value=Mock(stdout='inet6 2001:db8::1/64')))
        self.enterContext(patch.object(ims, 'imsi', return_value=TEST_USER))
        self.enterContext(patch.object(ims, 'home_plmn', return_value='00101'))
        self.aka = self.enterContext(patch.object(ims, 'aka', return_value=(bytes(8), bytes(16), bytes(16))))
        self.enterContext(patch.object(ims.random, 'randint', side_effect=itertools.count(100_000)))
        self.ua = ims.Ims()

    def test_existing_then_two_new_associations_keep_contact(self):
        self.assertEqual(ims.status(self.ua.register()), 200)
        original_contact = self.ua.contact()
        original_server = self.ua.ps
        first_client = self.ua.pc
        first_spis = (self.ua.spi_c, self.ua.spi_s)
        first_transport = self.ua.esp
        self.assertEqual(ims.status(self.ua.refresh()), 200)
        self.assertIs(self.ua.esp, first_transport)
        self.assertEqual((self.ua.pc, self.ua.spi_c, self.ua.spi_s), (first_client, *first_spis))

        for generation in (2, 3):
            with self.subTest(generation=generation):
                old_spis = {self.ua.spi_c, self.ua.spi_s}
                old_client, old_transport = self.ua.pc, self.ua.esp
                self.registrar.challenge_next = True
                self.assertEqual(ims.status(self.ua.refresh()), 200)
                self.assertNotEqual(self.ua.pc, old_client)
                self.assertTrue(old_spis.isdisjoint({self.ua.spi_c, self.ua.spi_s}))
                self.assertTrue(old_transport.closed)
                self.assertIsNot(self.ua.esp, old_transport)
                self.assertEqual(self.ua.ps, original_server)
                self.assertTrue(self.ua.contact() == original_contact)
                self.assertEqual(len(self.registrar.bindings), 2)
        self.assertEqual(self.aka.call_count, 3)
        self.assertEqual(self.registrar.cseqs, list(range(1, 8)))

    def test_stop_after_two_challenges_preserves_only_foreign_binding(self):
        self.ua.register()
        self.ua.refresh()
        for _ in range(2):
            self.registrar.challenge_next = True
            self.ua.refresh()
        self.assertTrue(self.ua.deregister())
        self.assertTrue(self.registrar.bindings == {FOREIGN: 3600})


if __name__ == '__main__':
    unittest.main()
