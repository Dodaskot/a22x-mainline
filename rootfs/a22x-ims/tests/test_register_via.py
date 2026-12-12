"""Check the UE's UDP transport and SIP header ports with a synthetic IMS peer."""
import os
from pathlib import Path
import re
import socket
import struct
import sys
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import test_reauth as fixture

ims = fixture.ims
ESP = ims.Esp


def via_port(request):
    return int(re.fullmatch(r'SIP/2\.0/UDP \[[^]]+\]:(\d+);.*', ims.header(request, 'Via'))[1])


class RegisterPorts(unittest.TestCase):
    def setUp(self):
        fixture.Reauthentication.setUp(self)
        self.plain = []
        self.protected = []
        original_reply = self.registrar.reply
        original_send = fixture.Association.send

        def reply(request, association=None):
            if association is None:
                self.plain.append(request)
            return original_reply(request, association)

        def send(association, spi, src, dst, payload):
            self.protected.append((payload.decode(), src, dst))
            return original_send(association, spi, src, dst, payload)

        self.enterContext(patch.object(self.registrar, 'reply', side_effect=reply))
        self.enterContext(patch.object(fixture.Association, 'send', send))

    def assert_protected(self, row, active_client, active_server):
        request, src, dst = row
        self.assertEqual((src, dst), (active_client, fixture.PEER_SERVER_PORT))
        self.assertNotEqual(src, active_server)
        self.assertEqual(ims._contact_endpoint(ims.header(request, 'Contact').split('>')[0][1:])[2],
                         active_server)
        self.assertEqual(via_port(request), active_server)

    def test_initial_plain_udp_challenge(self):
        self.ua.register()
        self.assertEqual(len(self.plain), 1)
        self.assertEqual(via_port(self.plain[0]), 5060)
        udp = ims.socket.socket.return_value.__enter__.return_value
        self.assertEqual(udp.bind.call_args.args[0][1], 5060)

    def test_protected_initial(self):
        self.assertEqual(ims.status(self.ua.register()), 200)
        self.assert_protected(self.protected[-1], self.ua.pc, self.ua.ps)

    def test_natural_refresh(self):
        self.ua.register()
        self.assertEqual(ims.status(self.ua.refresh()), 200)
        self.assert_protected(self.protected[-1], self.ua.pc, self.ua.ps)

    def test_challenged_refresh_changes_transport_source(self):
        self.ua.register()
        original_client, original_server = self.ua.pc, self.ua.ps
        self.registrar.challenge_next = True
        self.assertEqual(ims.status(self.ua.refresh()), 200)
        self.assertNotEqual(original_client, self.ua.pc)
        self.assertEqual(original_server, self.ua.ps)
        self.assert_protected(self.protected[-2], original_client, original_server)
        self.assert_protected(self.protected[-1], self.ua.pc, original_server)

    def test_withdrawal(self):
        self.ua.register()
        self.assertTrue(self.ua.deregister())
        row = self.protected[-1]
        self.assertEqual(ims.header(row[0], 'Expires'), '0')
        self.assert_protected(row, self.ua.pc, self.ua.ps)

    def test_challenged_withdrawal(self):
        self.ua.register()
        original_client, original_server = self.ua.pc, self.ua.ps
        self.registrar.challenge_next = True
        self.assertTrue(self.ua.deregister())
        for row, src in zip(self.protected[-2:], (original_client, self.ua.pc)):
            self.assertEqual(ims.header(row[0], 'Expires'), '0')
            self.assert_protected(row, src, original_server)


class ProtectedResponse(unittest.TestCase):
    def test_real_decoder_accepts_pcscf_client_to_ue_server(self):
        ue_ip, pcscf_ip = '2001:db8::1', '2001:db8::2'
        key = b'x' * 16
        with patch.object(socket, 'socket') as ctor:
            ctor.side_effect = [Mock(), Mock()]
            sender = ESP(pcscf_ip, ue_ip, key)
            receiver = ESP(ue_ip, pcscf_ip, key)
        ua = ims.Ims.__new__(ims.Ims)
        ua.pc, ua.ps, ua.p_pc, ua.p_ps = 5061, 5062, 6201, 6202
        ua.spi_c, ua.spi_s, ua.p_spi_s = 101, 102, 202
        ua.esp = receiver
        request = ('REGISTER sip:example.invalid SIP/2.0\r\n'
                   'Via: SIP/2.0/UDP [2001:db8::1]:5062;branch=z9hG4bK-test;rport\r\n'
                   'Call-ID: unit@invalid\r\nCSeq: 2 REGISTER\r\nContent-Length: 0\r\n\r\n')
        response = fixture.response(request, '200 OK', [])
        sender.send(ua.spi_s, ua.p_pc, ua.ps, response.encode())
        frame = sender.out.sendto.call_args.args[0]
        self.assertEqual(struct.unpack_from('!I', frame)[0], ua.spi_s)
        self.assertEqual(struct.unpack_from('!HH', frame, 8), (ua.p_pc, ua.ps))
        receiver.out.recvfrom.return_value = (frame, (pcscf_ip, 0))
        with patch.object(ims.select, 'select', return_value=([receiver.out], [], [])):
            self.assertEqual(ua.request(request), response)
        outbound = receiver.out.sendto.call_args.args[0]
        self.assertEqual(struct.unpack_from('!I', outbound)[0], ua.p_spi_s)
        self.assertEqual(struct.unpack_from('!HH', outbound, 8), (ua.pc, ua.p_ps))


if __name__ == '__main__':
    unittest.main()
