"""Private in-process P-CSCF, radio and clock around the candidate's real SIP service and transports."""
import base64
from collections import deque
from contextlib import ExitStack
from dataclasses import dataclass
import os
from pathlib import Path
import re
from tempfile import TemporaryDirectory
import time
from types import SimpleNamespace
import unittest
from unittest.mock import mock_open, patch
import sys

import a22x_ims as A

I = A.I_
OFFER = ('v=0\r\no=- 1 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\n'
         'm=audio 40000 RTP/AVP 96\r\na=rtpmap:96 AMR/8000/1\r\na=sendrecv\r\n')
PEER = '<sip:peer@example.invalid>;tag=peer'
UE = '<sip:terminal@example.invalid>'


def request(method, dialog='fixture-dialog', sequence=1, to=UE):
    body = OFFER if method == 'INVITE' else ''
    content_type = 'Content-Type: application/sdp\r\n' if body else ''
    return (f'{method} sip:terminal@example.invalid SIP/2.0\r\n'
            f'Via: SIP/2.0/UDP [2001:db8::9]:6000;branch=z9hG4bK{dialog}{sequence}\r\n'
            f'From: {PEER}\r\nTo: {to}\r\nCall-ID: {dialog}\r\nCSeq: {sequence} {method}\r\n'
            f'Contact: <sip:peer@example.invalid>\r\n{content_type}Content-Length: {len(body)}\r\n\r\n{body}')


def response(req, status, extra=''):
    reply = f'SIP/2.0 {status} Fixture\r\n'
    for name in ('Via', 'From', 'To', 'Call-ID', 'CSeq'):
        reply += f'{name}: {I.header(req, name)}\r\n'
    return reply + extra + 'Content-Length: 0\r\n\r\n'


class Clock:
    CLOCK_BOOTTIME = time.CLOCK_BOOTTIME

    def __init__(self):
        self.now = 100.0

    def time(self):
        return self.now

    monotonic = time

    def clock_gettime(self, clock_id):
        if clock_id != self.CLOCK_BOOTTIME:
            raise ValueError('unsupported fixture clock')
        return self.now

    def monotonic_ns(self):
        return int(self.now * 1_000_000_000)

    def sleep(self, seconds):
        self.now += seconds


@dataclass
class Reply:
    at: float
    leg: str
    spi: int
    sport: int
    dport: int
    message: str


class Leg:
    def __init__(self, network, name):
        self.network, self.name = network, name
        self.out = self
        self.closed = False

    def close(self):
        self.closed = True

    def send(self, spi, sport, dport, payload):
        if self.closed:
            raise AssertionError('sent through a closed fixture association')
        self.network.send(Reply(self.network.clock.now, self.name, spi, sport, dport, payload.decode()))

    def recv(self, spis, timeout):
        if self.closed:
            raise AssertionError('read from a closed fixture association')
        ready = self.network.select([self], [], [], timeout)[0]
        if self not in ready:
            return None
        for index, (at, owner, spi, message) in enumerate(self.network.queue):
            if owner == self.name and at <= self.network.clock.now:
                self.network.queue.pop(index)
                if spi not in spis:
                    raise AssertionError('read with the wrong inbound SPI')
                if (self.name, message) == self.network.grant:
                    self.network.final_received = self.network.clock.now
                return spi, message
        raise AssertionError('readiness without a fixture packet')


class Peer:
    def __init__(self, clock, case):
        self.clock, self.case = clock, case
        self.legs = {'old': Leg(self, 'old')}
        self.queue = []
        self.sent = []
        self.inbound_spi = {'old': 102}
        self.final_received = None
        self.final_at = None
        self.grant = None
        self.confirmed_retransmit_at = None
        self.started_on = set()

    def create_esp(self, *args):
        if 'new' in self.legs:
            raise AssertionError('unexpected replacement association')
        self.legs['new'] = Leg(self, 'new')
        return self.legs['new']

    def schedule(self, leg, delay, text):
        self.queue.append((self.clock.now + delay, leg, self.inbound_spi[leg], text))
        self.queue.sort(key=lambda item: item[0])

    def select(self, readers, writers, errors, timeout):
        time.sleep(0)  # Allow an independent mock-AKA worker to run while the call owns the SIP reader.
        now = self.clock.now
        available = {r.name for r in readers if isinstance(r, Leg) and not r.closed}
        at = next((t for t, name, _, _ in self.queue if name in available), None)
        stop = now + timeout
        self.clock.now = min(stop, max(at, now)) if at is not None else stop
        ready = {name for t, name, _, _ in self.queue if t <= self.clock.now}
        return [r for r in readers if isinstance(r, Leg) and r.name in ready and not r.closed], [], []

    def final(self, packet, delay, code=200, leg=None):
        self.final_at = self.clock.now + delay
        binding = 'Contact: ' + I.header(packet.message, 'Contact') + ';expires=600\r\n' if code == 200 else ''
        reply = response(packet.message, code, binding)
        if code == 200:
            self.grant = packet.leg, reply
        self.schedule(leg or packet.leg, delay, reply)

    def send(self, packet):
        self.sent.append(packet)
        text, leg = packet.message, packet.leg
        if not text.startswith('REGISTER '):
            if (self.case in ('old-answer', 'rekey-delayed-answer') and I.status(text) == 200
                    and I.header(text, 'CSeq') == '1 INVITE'):
                tag = I.header(text, 'To')
                next_leg = 'new' if self.case == 'rekey-delayed-answer' else leg
                self.schedule(next_leg, 0.01, request('ACK', to=tag))
                self.schedule(next_leg, 0.45, request('BYE', sequence=2, to=tag))
            return
        if leg in self.started_on:
            return
        self.started_on.add(leg)
        if self.case.startswith('rekey') and leg == 'old':
            self.inbound_spi['new'] = int(re.search(r'spi-s=(\d+)', I.header(text, 'Security-Client'))[1])
            nonce = base64.b64encode(bytes(32)).decode()
            fields = (f'WWW-Authenticate: Digest realm="example.invalid",nonce="{nonce}"\r\n'
                      'Security-Server: ipsec-3gpp;spi-c=401;spi-s=402;port-c=6201;port-s=6200\r\n')
            self.schedule(leg, 0.02, response(text, 401, fields))
            return
        if self.case == 'rekey-old':
            self.schedule('old', 0.01, request('INVITE'))
            self.schedule('old', 0.03, request('INVITE'))
            self.schedule('new', 0.04, request('OPTIONS', dialog='probe'))
            self.final(packet, 0.12)
            self.schedule('old', 0.21, request('CANCEL'))
            self.confirmed_retransmit_at = self.clock.now + 0.40
            self.schedule('new', 0.40, request('OPTIONS', dialog='probe'))
        elif self.case == 'rekey-wrong-response':
            short_binding = 'Contact: ' + I.header(text, 'Contact') + ';expires=9\r\n'
            wrong_sa = response(text, 200, short_binding)
            self.schedule('old', 0.02, wrong_sa)
            wrong_branch = re.sub(r'branch=[^;\r\n]+', 'branch=z9hG4bKstale', wrong_sa, count=1)
            self.schedule('new', 0.04, wrong_branch)
            self.schedule('new', 0.06, response(text, 403))
            self.final(packet, 0.15)
        elif self.case == 'rekey-delayed-answer':
            self.schedule('old', 0.01, request('INVITE'))
            self.final(packet, 0.10)
        elif self.case in ('rekey-new', 'rekey-refused'):
            self.schedule('new', 0.01, request('INVITE'))
            self.schedule('new', 0.02, request('INVITE'))
            self.schedule('old', 0.03, request('OPTIONS', dialog='probe'))
            if self.case == 'rekey-refused':
                self.final(packet, 0.15, 403, leg='old')
            else:
                self.final(packet, 0.15)
            if self.case == 'rekey-new':
                self.confirmed_retransmit_at = self.clock.now + 0.30
                self.schedule('new', 0.30, request('INVITE'))
                self.schedule('new', 0.40, request('CANCEL'))
        else:
            self.schedule('old', 0.01, request('INVITE'))
            self.schedule('old', 0.02, request('INVITE'))
            if self.case == 'old-cancel':
                self.schedule('old', 0.10, request('CANCEL'))
            self.final(packet, 0.25)

    def replies(self, method, status):
        return [p for p in self.sent if I.status(p.message) == status and
                I.header(p.message, 'CSeq').split()[-1] == method]


class Fixture:
    def __init__(self, stack, case):
        self.clock = Clock()
        self.peer = Peer(self.clock, case)
        self.events = []
        for mod in (A, I):
            stack.enter_context(patch.object(mod, 'time', self.clock))
        stack.enter_context(patch.object(A.select, 'select', self.peer.select))
        folder = stack.enter_context(TemporaryDirectory())
        stack.enter_context(patch.object(A, 'MARK', str(Path(folder) / 'registration')))
        stack.enter_context(patch.object(A, 'elapsed', self.clock.monotonic))
        stack.enter_context(patch.object(A, 'ims_session', return_value=('fixture-interface',)))
        stack.enter_context(patch.object(A, 'on_lte', return_value=True))
        stack.enter_context(patch.object(A, 'log', return_value=None))
        def say(text):
            self.events.append(text.split()[0:2])
            if text.startswith('incoming') and case == 'old-answer':
                self.service.cmds.queue.append(('answer', ''))
        stack.enter_context(patch.object(A, 'say', say))
        for name in ('modem', 'media_start', 'media_stop', 'call_list', 'ims_state'):
            stack.enter_context(patch.object(A.co, name, return_value=True))
        stack.enter_context(patch.object(I, 'aka', return_value=(bytes(8), bytes(16), bytes(16))))
        stack.enter_context(patch.object(I, 'Esp', self.peer.create_esp))
        stack.enter_context(patch.object(I, 'open', mock_open(read_data='2001:db8:ff::100 2001:db8::9 ::'), create=True))
        stack.enter_context(patch.object(I.subprocess, 'run', return_value=SimpleNamespace(stdout='inet6 2001:db8::1/64')))
        stack.enter_context(patch.object(I, 'imsi', return_value='001010000000000'))
        stack.enter_context(patch.object(I, 'home_plmn', return_value='00101'))
        self.unexpected_socket = stack.enter_context(patch.object(I.socket, 'socket',
            side_effect=AssertionError('unexpected network access outside the synthetic ESP transport')))
        ims = I.Ims()
        ims.__dict__.update(me='2001:db8::1', pcscf='2001:db8::9', imsi='fixture',
                            dom='example.invalid', impi='fixture@example.invalid', impu='sip:fixture@example.invalid',
                            pc=5061, ps=5062, spi_c=101, spi_s=102, p_pc=6101, p_ps=6100,
                            p_spi_c=201, p_spi_s=202, call='registration', tag='terminal', cseq=2,
                            client='ipsec-3gpp;spi-c=101;spi-s=102;port-c=5061;port-s=5062',
                            server='ipsec-3gpp;spi-c=201;spi-s=202;port-c=6101;port-s=6100',
                            identity='sip:fixture@example.invalid', realm='example.invalid', nonce='fixture',
                            res=bytes(8), nc=1, routes=[], esp=self.peer.legs['old'], pending=deque(maxlen=32),
                            sdp_id=7, sdp_ver=1)
        commands = A.Commands(-1)
        answered = False

        def poll(timeout=0):
            nonlocal answered
            if (case == 'rekey-delayed-answer' and not answered and self.peer.final_at is not None
                    and self.clock.now >= self.peer.final_at + 40):
                commands.queue.append(('answer', ''))
                answered = True

        commands.poll = poll
        self.service = A.Service(commands)
        self.service.ims = ims
        self.service.session = ('fixture-interface',)
        self.service.registered = True
        self.service.marker.confirmed(200)
        self.service.valid_until = self.service.marker.current
        self.renewals = []
        record_grant = self.service.marker.confirmed

        def renewed(seconds):
            self.renewals.append((self.clock.now, seconds))
            return record_grant(seconds)

        stack.enter_context(patch.object(self.service.marker, 'confirmed', renewed))
        self.service.refresh_at = self.clock.now
        # The failure cleanup is a separate transaction; this fixture checks candidate rollback/publication.
        stack.enter_context(patch.object(ims, 'deregister', return_value=True))

    def run(self):
        horizon = self.clock.now + 1
        for _ in range(500):
            self.service.step(timeout=0.02)
            if self.clock.now >= horizon:
                self.unexpected_socket.assert_not_called()
                return
        raise AssertionError('service made no simulated-time progress')


class RefreshMT(unittest.TestCase):
    def run_case(self, case):
        stack = ExitStack()
        self.addCleanup(stack.close)
        f = Fixture(stack, case)
        f.run()
        return f

    def checks(self, f, leg, answered=False):
        self.assertTrue(f.service.registered)
        self.assertIsNotNone(f.peer.final_received)
        self.assertGreater(f.service.valid_until, 650, 'REGISTER final lost during call')
        self.assertEqual(sum(event[0] == 'incoming' for event in f.events), 1)
        self.assertEqual(f.events.count(['ended', 'remote']), 1)
        self.assertEqual(sum(event[0] == 'active' for event in f.events), int(answered))
        expected = (leg, 202, 5061, 6100) if leg == 'old' else (leg, 402, 5071, 6200)
        for method, code in [('INVITE', 100), ('INVITE', 180), ('INVITE', 200 if answered else 487),
                             ('BYE' if answered else 'CANCEL', 200)]:
            packets = f.peer.replies(method, code)
            self.assertTrue(packets, (method, code))
            if method != 'INVITE' or code >= 200:
                self.assertEqual(len(packets), 1, (method, code))
            for packet in packets:
                self.assertEqual((packet.leg, packet.spi, packet.sport, packet.dport), expected)
        return f.peer.replies('INVITE', 180)[0].at

    def test_existing_sa_call_cancels_before_registration_final(self):
        f = self.run_case('old-cancel')
        ring = self.checks(f, 'old')
        self.assertLess(ring, f.peer.final_at)
        self.assertLess(f.peer.replies('CANCEL', 200)[0].at, f.peer.final_at)

    def test_answered_call_does_not_consume_registration_final(self):
        f = self.run_case('old-answer')
        self.checks(f, 'old', answered=True)
        self.assertLess(f.peer.replies('INVITE', 200)[0].at, f.peer.final_received)
        self.assertGreater(f.peer.replies('BYE', 200)[0].at, f.peer.final_received)

    def test_existing_dialog_stays_on_established_sa_through_rekey(self):
        f = self.run_case('rekey-old')
        ring = self.checks(f, 'old')
        self.assertLess(ring, f.peer.final_at)
        self.assertGreater(f.peer.replies('CANCEL', 200)[0].at, f.peer.final_at)
        options = f.peer.replies('OPTIONS', 200)
        self.assertEqual(len(options), 1)
        self.assertEqual((options[0].leg, options[0].spi, options[0].sport, options[0].dport),
                         ('new', 402, 5071, 6200))
        self.assertGreaterEqual(options[0].at, f.peer.confirmed_retransmit_at)

    def test_provisional_sa_invite_waits_for_confirmation(self):
        f = self.run_case('rekey-new')
        ring = self.checks(f, 'new')
        self.assertGreaterEqual(ring, f.peer.confirmed_retransmit_at)
        self.assertGreaterEqual(f.peer.replies('INVITE', 100)[0].at, f.peer.confirmed_retransmit_at)
        options = f.peer.replies('OPTIONS', 200)
        self.assertEqual(len(options), 1)
        self.assertEqual((options[0].leg, options[0].spi, options[0].sport, options[0].dport),
                         ('old', 202, 5061, 6100))
        self.assertLess(options[0].at, f.peer.final_at)

    def test_refused_provisional_sa_never_presents_invite(self):
        f = self.run_case('rekey-refused')
        self.assertFalse(any(event[0] == 'incoming' for event in f.events))
        self.assertEqual(f.peer.replies('INVITE', 100), [])
        self.assertEqual(f.peer.replies('INVITE', 180), [])
        self.assertTrue(f.peer.legs['new'].closed)
        self.assertEqual(len(f.peer.replies('OPTIONS', 200)), 1)

    def test_existing_invite_answered_forty_seconds_after_rekey(self):
        f = self.run_case('rekey-delayed-answer')
        self.assertIsNotNone(f.peer.final_received)
        self.assertEqual(sum(event[0] == 'incoming' for event in f.events), 1)
        self.assertEqual(f.events.count(['active']), 1)
        self.assertEqual(f.events.count(['ended', 'remote']), 1)
        ringing = f.peer.replies('INVITE', 180)
        self.assertTrue(ringing)
        self.assertLess(ringing[0].at, f.peer.final_received)
        self.assertEqual(ringing[0].leg, 'old')
        accepted = f.peer.replies('INVITE', 200)
        self.assertEqual(len(accepted), 1)
        answer = accepted[0]
        self.assertGreaterEqual(answer.at - f.peer.final_received, 39.9)
        self.assertTrue(f.peer.legs['old'].closed)
        self.assertEqual((answer.leg, answer.spi, answer.sport, answer.dport), ('new', 402, 5071, 6200))
        finished = f.peer.replies('BYE', 200)
        self.assertEqual(len(finished), 1)
        self.assertEqual((finished[0].leg, finished[0].spi, finished[0].sport, finished[0].dport),
                         ('new', 402, 5071, 6200))

    def test_candidate_grant_requires_correct_sa_and_register_transaction(self):
        f = self.run_case('rekey-wrong-response')
        self.assertTrue(f.service.registered)
        self.assertIsNotNone(f.peer.final_received)
        self.assertGreater(f.service.valid_until, 650)
        self.assertEqual(len(f.renewals), 1)
        self.assertEqual(f.renewals[0][1], 600)
        self.assertGreaterEqual(f.renewals[0][0], f.peer.final_received)


if __name__ == '__main__':
    unittest.main()
