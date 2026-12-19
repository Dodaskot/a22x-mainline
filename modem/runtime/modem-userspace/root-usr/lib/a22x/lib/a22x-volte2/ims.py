#!/usr/bin/env python3
"""IMS on the A22x: modem access, IMS AKA, userspace ESP. Formerly ims_register.py; IMS registration of the A22x (VoLTE, step V2), as stock Android's IMS service does it:
REGISTER → 401 with an AKA challenge → the SIM answers it through the modem (IPC 0509) → IPsec (3GPP TS 33.203: ESP
transport, HMAC-SHA1-96, no encryption, which the P-CSCF offers) → REGISTER over the protected ports → 200 OK.
The kernel has no ESP, so the four security associations are done here on raw sockets.
Prints status lines only: SIP messages carry the subscriber's identities."""
import errno
import ipaddress
import json
from pathlib import Path
from functools import lru_cache
import threading
import base64, copy, hashlib, hmac, os, random, re, select, socket, struct, subprocess, sys, time
from collections import OrderedDict, deque
from concurrent.futures import ThreadPoolExecutor
from typing import NamedTuple
from dialplan import home_plmn
S = '/sys/kernel/debug/a22x_sms/'
# 1C: one instance per SIM. Lane 1 = SIM2: commands on SIM2's port (raw1), its answers (sec ipc1), its own IMS
# interface a22x2 (module n083+) and SIM2's registration view. Lane 0 is the unchanged SIM1 client.
LANE = 1 if os.environ.get('A22X_IMS_LANE') == '1' else 0
PORT = 'ipc%d' % LANE
DEV = 'a22x%d' % (LANE + 1)
HERE = os.path.dirname(os.path.abspath(__file__))


class VoicePolicy(NamedTuple):
    client: int = 5061
    server: int = 5062
    ringing: int = 120
    ringback: int = 120
    subscription: int = 600000
    from_profile: bool = False


@lru_cache(maxsize=1)
def voice_table():
    # Store only public network prefixes, never the number of the SIM.
    return json.loads((Path(HERE)/'media-stock.json').read_bytes()).get('voice_by_plmn', {})


def voice_policy(home):
    if not isinstance(home, str) or not re.fullmatch('[0-9]{5,6}', home):
        return VoicePolicy()
    try:
        row = voice_table().get(home, {})
        values = [row[k] for k in ('secure_client_port', 'secure_server_port',
                                   'ringing_timer', 'ringback_timer', 'subscriber_timer')]
        limits = ((1024, 65525), (1024, 65535), (20, 300), (20, 300), (60, 604800))
        if not all(type(v) is int and a <= v <= b for v, (a, b) in zip(values, limits)):
            return VoicePolicy()
        pc, ps = values[:2]
        if len({pc, pc+10, ps, 5060}) != 4:
            return VoicePolicy()
        return VoicePolicy(*values, True)
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return VoicePolicy()

# -- modem
def command(text, wait_busy=True, primary=False):
    # primary: the device's own requests that the module answers only on SIM1's port (the IMEI receipt ims_me).
    if LANE and not primary and text.startswith('raw '):
        text = 'raw1 ' + text[4:]
    for _ in range(50):
        fd = os.open(S + 'calls', os.O_WRONLY)
        try:
            os.write(fd, text.encode()); return
        except OSError as e:
            if e.errno != 16 or not wait_busy:                       # busy: the previous command is on its way
                raise
            time.sleep(0.1)
        finally:
            os.close(fd)
    raise RuntimeError('modem busy')

def last_seq():
    with open(S + 'sec') as records:
        return max((int(line.split()[0]) for line in records), default=0)

def request(cmd_hex, prefix, timeout=8, primary_replies=()):
    n = last_seq()
    command('raw ' + cmd_hex)
    deadline = time.clock_gettime(time.CLOCK_BOOTTIME) + timeout
    while time.clock_gettime(time.CLOCK_BOOTTIME) < deadline:
        with open(S + 'sec') as records:
            entries = records.readlines()
        for l in entries:
            f = l.split()
            if len(f) >= 4 and f[0].isdigit() and int(f[0]) > n and f[3].startswith(prefix):
                if f[2] != PORT or (primary_replies and f[3] not in primary_replies):
                    continue
                return bytes.fromhex(f[4]) if len(f) > 4 else b''
        time.sleep(0.1)
    raise RuntimeError('no answer to ' + prefix)

def _equipment_snapshot():
    # One direct read of the owner's single-use response. No SMS or SIM ring.
    fd = os.open(S + 'ims_me', os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        data = os.read(fd, 64)
    finally:
        os.close(fd)
    match = re.fullmatch(rb'v1 (0|[1-9][0-9]{0,19}) ([0-6])(?: ([0-9]{14}))?\n', data)
    if not match or (match[2] == b'2') != bool(match[3]):
        raise ValueError('invalid equipment receipt')
    ident, phase = int(match[1]), int(match[2])
    if ident >= 1 << 64 or (ident == 0) != (phase == 0):
        raise ValueError('invalid equipment generation')
    return ident, phase, match[3]


def _equipment_radio():
    """Non-personal source generation for a new registration after a terminal observation."""
    status = Path('/sys/kernel/debug/a22x_ccci_runtime_probe/sim-card-status').read_text('ascii')
    slot, = (line for line in status.splitlines() if line.startswith('SIM1 '))
    match = re.fullmatch(r'SIM1 READY events=([1-9][0-9]{0,9}) latest=(?:READY|INIT_COMPLETE|PB_INIT_COMPLETE) query=[A-Z_]+', slot)
    if not match or int(match[1]) >= 1 << 32:
        raise ValueError('SIM not stable')
    keys = ('blocked', 'stop', 'finished', 'error', 'registered', 'act', 'state', 'pdn',
            't_first', 't_cfg', 't_up')
    values = {}
    for item in Path(S + 'state').read_text('ascii').split():
        key, _, value = item.partition('=')
        if key in keys:
            if key in values or not re.fullmatch('[0-9]{1,10}', value) or int(value) >= 1 << 32:
                raise ValueError('bad generation')
            values[key] = int(value)
    if (len(values) != len(keys) or any(values[k] for k in keys[:4]) or
            values['registered'] not in (8, 12) or values['act'] != 33 or
            values['state'] not in (2, 6) or values['pdn'] != 5 or
            not values['t_first'] or not 0 < values['t_cfg'] <= values['t_up']):
        raise ValueError('radio not stable')
    return int(match[1]), values['t_first'], values['t_cfg'], values['t_up']


def _equipment_quiet(before):
    """Allow one new registration after a stale ambiguous result, never replay a request."""
    # n063 v1 phase 4 is terminal. Unlike a pending reply it never ages out.
    # Require the same terminal generation beyond the kernel's 5 s window.
    # The kernel still rejects reuse of unresolved sequence numbers.
    try:
        radio = _equipment_radio()
    except (OSError, ValueError):
        # No eligible generation. Keep the existing optional fallback.
        return False
    boot = time.clock_gettime(time.CLOCK_BOOTTIME)
    mono = time.monotonic()
    time.sleep(5.125)
    elapsed = time.monotonic() - mono
    awake = time.clock_gettime(time.CLOCK_BOOTTIME) - boot
    if not (5 < elapsed < 6 and 5 < awake < 6 and abs(awake - elapsed) < 0.1):
        return None
    if radio != _equipment_radio() or _equipment_snapshot() != (before, 4, None):
        return None
    return radio


def equipment_instance():
    """Only for the current 3GPP registration. The second value is private."""
    now = lambda: time.clock_gettime(time.CLOCK_BOOTTIME)
    try:
        before, phase, _ = _equipment_snapshot()
        previous_phase = phase
        radio = None
        if phase == 4 and 0 < before < (1 << 64) - 1:
            try:
                radio = _equipment_quiet(before)
            except (OSError, ValueError, RuntimeError):
                return 'changed', None
            if radio is False:
                return 'occupied', None
            if radio is None:
                return 'changed', None
        elif phase not in (0, 3, 6):
            return 'occupied', None
        start = now()
        command('raw 0a030201', wait_busy=False, **({'primary': True} if LANE else {}))
        advanced = False
        # One request, bounded receipt reads. Ordinary service continues
        # without an instance if an older module has no such endpoint.
        for _ in range(100):
            current, phase, digits = _equipment_snapshot()
            if not 0 <= now() - start < 1:
                return 'late', None
            if current == before + 1 and phase == 2:
                if digits[:8] == b'00000000':
                    return 'invalid', None
                if radio is not None:
                    try:
                        if radio != _equipment_radio():
                            return 'changed', None
                    except (OSError, ValueError):
                        return 'changed', None
                    return 'recovered', digits.decode('ascii')
                return 'ready', digits.decode('ascii')
            # calls_write queues work. Until the modem worker publishes
            # this command, the old terminal receipt can still be visible.
            # Only wait on that exact receipt. A new ambiguous result is
            # final. A previous reply can never satisfy this registration.
            if current == before + 1:
                advanced = True
            if current == before + 1 and phase == 4:
                return 'ambiguous', None
            if ((current == before + 1 and phase in (1, 5)) or
                    (not advanced and current == before and phase == previous_phase)):
                time.sleep(0.01)
                continue
            return 'unconfirmed', None
        return 'late', None
    except FileNotFoundError:
        return 'unsupported', None
    except (OSError, ValueError, RuntimeError):
        return 'unavailable', None


def instance_parameter(digits):
    """RFC 7254/7255. No check digit or SVN in the URN."""
    if not isinstance(digits, str) or not re.fullmatch('[0-9]{14}', digits) or digits.startswith('00000000'):
        raise ValueError('unconfirmed device identity')
    return ';+sip.instance="<urn:gsma:imei:%s-%s-0>"' % (digits[:8], digits[8:])


def instance_echo(text, contact, digits):
    """Compare only our own binding. Never return an identifier or a raw parameter."""
    if not digits:
        return 'not-sent'
    return _feature_echo(text, contact, '+sip.instance', instance_parameter(digits).partition('=')[2])


def mmtel_echo(text, contact):
    """Classify an exact MMTel feature echo, without exporting any SIP fields."""
    return _feature_echo(text, contact, '+g.3gpp.icsi-ref', '"' + MMTEL_ICSI + '"')


MMTEL_ICSI = 'urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel'


def _feature_echo(text, contact, name, wanted):
    own = _contact_endpoint(contact.partition('<')[2].partition('>')[0])
    if not own:
        return 'ambiguous'
    head = re.sub(r'\r\n[ \t]+', ' ', text.partition('\r\n\r\n')[0])
    own_fields = []
    for field in headers(head, 'Contact') + headers(head, 'm'):
        # Replace quoted contents with fixed placeholders to avoid matching
        # a comma, a semicolon or a fake tag inside another feature value.
        def flag(m):
            return '"match"' if m[0] == wanted else '"other"'
        scrubbed = re.sub(r'"(?:\\.|[^"\\])*"', flag, field)
        if re.search(r'"', scrubbed.replace('"match"', '').replace('"other"', '')):
            return 'ambiguous'
        for item in re.findall(r'(?:<[^>]*>|[^,<])+', scrubbed):
            if '<' in item:
                uri, sep, params = item.partition('<')[2].partition('>')
                if not sep:
                    return 'ambiguous'
            else:
                uri, _, params = item.partition(';')
            if _contact_endpoint(uri.strip()) == own:
                own_fields.append(params)
    if len(own_fields) != 1:
        return 'ambiguous'
    values = [tag.partition('=')[2].strip() for tag in own_fields[0].split(';')
              if tag.partition('=')[0].strip().lower() == name]
    if not values:
        return 'absent'
    if len(values) != 1:
        return 'ambiguous'
    return 'matched' if values[0] == '"match"' else 'different'


def packet_lte(path):
    if LANE:
        # SIM2: its own registration sample (sim2_v2), packet domain registered on LTE.
        try:
            words = dict(w.split('=', 1) for w in Path(S + 'sim2_v2').read_text('ascii').split() if '=' in w)
            return words.get('status') == 'READY' and words.get('ps') in ('2', '6') and words.get('ps_act') == '33'
        except (OSError, ValueError):
            return False
    try:
        with open(path) as state:
            for line in state:
                if line.startswith('registered='):
                    fields = dict(word.split('=', 1) for word in line.split())
                    return fields['act'] == '33' and bool(int(fields['registered']) & 8)
    except (OSError, KeyError, ValueError):
        return False
    return False


def pani_from_network_info(data):
    # 1618 GET, LTE reply on the primary IMS channel: type, PLMN, ACT, TAC, LAC, ECI.
    # This modem version's extended NR report has a different layout.
    if len(data) != 37 or data[0] != 1 or data[7] not in (0x21, 0x23):
        return ''
    plmn = data[1:7]
    if plmn[-1] in (0xff, ord('#')):
        plmn = plmn[:-1]
    tac, _, eci = struct.unpack_from('<HHI', data, 8)
    if (not plmn.isdigit() or plmn.startswith(b'000') or tac in (0, 0xfffe, 0xffff)
            or not 0 < eci < 1 << 28):
        return ''
    # DZC3 OutOfTransManager::GeneratePani maps this ACT to the LTE duplex mode.
    duplex = 'FDD' if data[7] == 0x21 else 'TDD'
    return '3GPP-E-UTRAN-%s;utran-cell-id-3gpp=%s%04X%07X' % (duplex, plmn.decode('ascii'), tac, eci)


# n063 gives each received row a sequence but does not publish the SIPC aseq.
# While a timed-out GET is unaccounted for, suppress later GETs. Keep only the
# receive sequence watermark. A late reply is discarded before a new transaction.
_pani_lock = threading.Lock()
_pani_pending = None


def _pani_reply(after):
    with open(S + 'sec') as records:
        for row in records:
            fields = row.split()
            if (len(fields) >= 4 and fields[2:4] == [PORT, '1618/2']
                    and int(fields[0]) > after):
                return bytes.fromhex(fields[4]) if len(fields) == 5 else b''
    return None


def pani():
    """Query this serving cell once. Never persist or log location data."""
    global _pani_pending
    state = S + 'state'
    if not packet_lte(state) or not _pani_lock.acquire(blocking=False):
        return ''
    try:
        if _pani_pending is not None and _pani_reply(_pani_pending) is None:
            return ''
        _pani_pending = None
        watermark = last_seq()
        command('raw 16180201', wait_busy=False)
        _pani_pending = watermark
        deadline = time.monotonic() + 0.25
        while time.monotonic() < deadline:
            answer = _pani_reply(watermark)
            if answer is not None:
                _pani_pending = None
                return pani_from_network_info(answer) if packet_lte(state) else ''
            time.sleep(0.01)
    except (OSError, ValueError, IndexError):
        pass
    finally:
        _pani_lock.release()
    return ''


def pani_header():
    value = pani()
    return 'P-Access-Network-Info: %s\r\n' % value if value else ''


def imsi():
    """The SIM's IMSI: IPC_MISC_ME_IMSI (0a02 GET, as the stock RIL's IpcTxGetImsi; the answer is the length and the
    digits). A SIM change or unavailable reply is retried by the registration backoff."""
    data = request('0a0202', '0a02', timeout=3, primary_replies=('0a02/2', '0a02/3'))
    if data and 6 <= data[0] <= 15 and len(data) >= 1 + data[0]:
        digits = data[1:1 + data[0]]
        if digits.isdigit():
            return digits.decode('ascii')
    raise RuntimeError('invalid SIM identity reply')

def aka(rand, autn):
    """IPC_SEC_IMS_AUTH (0509), as stock: 02 10 RAND 10 AUTN → 02 00 len RES 10 CK 10 IK."""
    d = request('050902' + (b'\x02\x10' + rand + b'\x10' + autn).hex(), '0509')
    if len(d) < 3 or d[1] != 0:
        raise RuntimeError('SIM refused the challenge')
    n = d[2]; res = d[3:3 + n]; o = 3 + n
    if not 4 <= n <= 16 or len(d) < o + 34 or d[o] != 16 or d[o + 17] != 16:
        raise RuntimeError('unexpected AKA answer layout')
    return res, d[o + 1:o + 17], d[o + 18:o + 34]

# -- IPsec ESP (transport, HMAC-SHA1-96, null encryption) over raw IPv6 sockets
def csum(data):
    if len(data) % 2: data += b'\0'
    s = sum(struct.unpack('!%dH' % (len(data) // 2), data))
    while s >> 16: s = (s & 0xffff) + (s >> 16)
    return (~s) & 0xffff

def udp(src, dst, sport, dport, payload):
    ln = 8 + len(payload)
    pseudo = socket.inet_pton(socket.AF_INET6, src) + socket.inet_pton(socket.AF_INET6, dst) + struct.pack('!I3xB', ln, 17)
    c = csum(pseudo + struct.pack('!HHHH', sport, dport, ln, 0) + payload) or 0xffff
    return struct.pack('!HHHH', sport, dport, ln, c) + payload

class ArrivalClock:
    """Optional Linux software RX times for one socket. Never log packet data or absolute times."""
    OPTION = 64  # SO_TIMESTAMPNS_NEW on arm64 and x86_64
    SOCKET = socket.socket
    MAX_DRIFT_NS = 2_000_000

    @staticmethod
    def sample():
        left = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        now = time.time_ns()
        right = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        if not 0 <= right - left <= 1_000_000:
            return None
        return right, now, now - (left + right) // 2

    @classmethod
    def enable(cls, sock):
        try:
            if (sys.platform != 'linux' or os.uname().machine not in ('aarch64', 'x86_64')
                    or type(sock) is not cls.SOCKET or not hasattr(sock, 'recvmsg')):
                return None
            initial = cls.sample()
            if initial is None:
                return None
            clock = cls()
            clock.since, clock.offset = initial[1], initial[2]
            clock.space = socket.CMSG_SPACE(16)
            sock.setsockopt(socket.SOL_SOCKET, cls.OPTION, 1)
            return clock
        except (OSError, ValueError, AttributeError, OverflowError):
            return None

    def observe(self, control, flags):
        try:
            now = self.sample()
            if now is None or flags & (socket.MSG_CTRUNC | socket.MSG_TRUNC):
                return None
            boot, wall, offset = now
            if abs(offset - self.offset) > self.MAX_DRIFT_NS:
                # The wall clock may have stepped. Discard old queued timestamps.
                self.since, self.offset = wall, offset
                return None
            stamps = [v for level, opt, v in control if level == socket.SOL_SOCKET and opt == self.OPTION]
            if len(stamps) != 1 or len(stamps[0]) != 16:
                return None
            sec, ns = struct.unpack('=qq', stamps[0])
            if not 0 <= ns < 10**9:
                return None
            created = sec * 10**9 + ns
            age = wall - created
            if created < self.since or not 0 <= age < 60 * 10**9:
                return None
            return boot, age
        except (OSError, ValueError, AttributeError, OverflowError, TypeError, struct.error):
            return None


class ArrivedText(str):
    """Keep local timing with its own pending request, including deferred dispatch."""
    __slots__ = ('timing',)

    @classmethod
    def attach(cls, text, timing):
        if timing is None or not text.startswith(('INVITE ', 'CANCEL ')):
            return text
        msg = cls(text)
        msg.timing = timing
        return msg


class DeliveryTimes:
    """Report only the type and relative time of a local IMS transport event."""
    def __init__(self, observe, peer_client, server, server_spi):
        self.observe = observe
        self.expected = (peer_client, server, server_spi)
        self.start = None
        self.remaining = 0

    def emit(self, event, timing):
        try:
            now = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
            at = now
            if timing is not None:
                received, age = timing
                if 0 <= age <= received <= now:
                    at = received - age
            if self.start is None or now - self.start >= 60 * 10**9:
                self.start = at
                self.remaining = 24
            if self.remaining and 0 <= at - self.start < 120 * 10**9:
                self.remaining -= 1
                self.observe('IMS delivery %s offset_ms %d' % (event, (at - self.start) // 10**6))
        except Exception:
            pass

    def tcp(self, spi, body, end, timing):
        # Inspect a validated, integrity-protected header only. No stream data.
        if end < 28 or not 20 <= (body[20] >> 4) * 4 <= end - 8:
            return
        local = (*struct.unpack_from('!HH', body, 8), spi) == self.expected
        opening = body[21] & 0x17 == 0x02
        self.emit('tcp-open' if local and opening else 'tcp-other', timing)

    def udp(self, message, timing):
        if message.startswith('SIP/2.0 200 ') and re.search(
                r'^CSeq:[ \t]*[0-9]+[ \t]+SUBSCRIBE[ \t]*\r?$',
                message.partition('\r\n\r\n')[0], re.M | re.I):
            self.emit('udp-subscribe-ok', timing)
        elif message.startswith('NOTIFY '):
            self.emit('udp-notify', timing)
        elif message.startswith('INVITE '):
            self.emit('udp-invite', timing)
        elif message.startswith('CANCEL '):
            self.emit('udp-cancel', timing)


# BEGIN PRIVATE IMS TCP
# Linux TCP endpoint for the server side of an authenticated IMS association.
# This helper creates only a transient private network namespace. The only
# network device in it besides lo is a nonpersistent TUN with one host route.
# No address, port or subscriber data is passed on a command line.
_LINK_SETUP = r"""
import fcntl, ipaddress, os, socket, struct, subprocess, sys
control = socket.socket(fileno=0)
def setup():
    source, remote, port = control.recv(256).decode('ascii').split()
    source, remote = map(ipaddress.IPv6Address, (source, remote))
    if (source == remote or not 1 <= int(port) <= 65535 or
            any(x.is_multicast or x.is_unspecified or x.is_loopback or x.scope_id or
                x.is_link_local or x.ipv4_mapped for x in (source, remote))):
        raise ValueError()
    before = os.readlink('/proc/self/ns/net')
    os.unshare(os.CLONE_NEWNET)
    if os.readlink('/proc/self/ns/net') == before:
        raise RuntimeError()
    tun = os.open('/dev/net/tun', os.O_RDWR | os.O_NONBLOCK | os.O_CLOEXEC)
    # TUNSETIFF, IFF_TUN | IFF_NO_PI, Linux arm64 and x86_64.
    fcntl.ioctl(tun, 0x400454ca, struct.pack('16sH22x', b'imslink', 0x1001))
    commands = (f'link set dev imslink mtu 1280 up\n'
                f'address add {source}/128 dev imslink nodad\n'
                f'route add {remote}/128 dev imslink src {source} advmss 1120\n')
    subprocess.run(['ip','-6','-batch','-'], input=commands.encode('ascii'),
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=1)
    server = socket.socket(socket.AF_INET6, socket.SOCK_STREAM)
    server.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 1)
    server.setsockopt(socket.IPPROTO_TCP, socket.TCP_MAXSEG, 1120)
    server.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    server.setblocking(False)
    server.bind((str(source), int(port)))
    server.listen(1)
    socket.send_fds(control, [b'OK'], [tun, server.fileno()])
try:
    setup()
except Exception as exc:
    control.send(type(exc).__name__.encode('ascii')[:24])
    sys.exit(1)
"""


def _private_listener(local, peer, port):
    """Return one nonblocking TUN and one listening socket. No helper stays alive."""
    fds = []
    own, child = socket.socketpair(type=socket.SOCK_SEQPACKET)
    with own, child:
        own.settimeout(2.5)
        try:
            with subprocess.Popen([sys.executable, '-IB', '-c', _LINK_SETUP], stdin=child,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                  env={'PATH':'/usr/sbin:/usr/bin:/sbin:/bin'}, close_fds=True) as task:
                child.close()
                try:
                    own.sendall(('%s %s %d' % (local, peer, port)).encode('ascii'))
                    reply, fds, flags, _ = socket.recv_fds(own, 32, 2, socket.MSG_CMSG_CLOEXEC)
                    result = task.wait(timeout=1)
                finally:
                    if task.poll() is None:
                        task.kill()
                        task.wait()
            if result or reply != b'OK' or len(fds) != 2 or flags & (socket.MSG_CTRUNC|socket.MSG_TRUNC):
                raise OSError('private TCP listener unavailable')
            os.set_inheritable(fds[0], False)
            os.set_inheritable(fds[1], False)
            listener = socket.socket(fileno=fds[1])
            fds.pop()
            try:
                listener.setblocking(False)
                return fds.pop(), listener
            except BaseException:
                listener.close()
                raise
        finally:
            for descriptor in fds:
                os.close(descriptor)


class SipRecords:
    """RFC 3261 §18.3. Delimit by octets, even if a body contains CRLF CRLF."""
    HEADER = 16384
    BODY = 65535
    COMPACT = {b'v': b'Via', b'f': b'From', b't': b'To', b'i': b'Call-ID', b'l': b'Content-Length',
               b'c': b'Content-Type', b'm': b'Contact', b'k': b'Supported', b'o': b'Event'}

    def __init__(self):
        self.parts = bytearray()

    def feed(self, chunk):
        self.parts.extend(chunk)
        messages = []
        while self.parts:
            # Leading CRLFs can separate stream messages. Never strip from a body.
            if self.parts.startswith(b'\r\n'):
                n = 2
                while self.parts[n:n+2] == b'\r\n':
                    n += 2
                del self.parts[:n]
                continue
            at = self.parts.find(b'\r\n\r\n')
            if at > self.HEADER or (at < 0 and len(self.parts) > self.HEADER + 3):
                raise ValueError('SIP header too long')
            if at < 0:
                break
            lines = re.sub(rb'\r\n[ \t]+', b' ', bytes(self.parts[:at])).split(b'\r\n')
            if (not re.fullmatch(rb'[A-Z][A-Z0-9._!%*+~\x27-]{0,31} [^\s\x00]+ SIP/2\.0', lines[0])
                    or len(lines) > 160):
                raise ValueError('unexpected SIP stream request')
            header_lines = [lines[0]]
            size = None
            for line in lines[1:]:
                name, colon, item = line.partition(b':')
                name = name.rstrip(b' \t')
                if (not colon or not re.fullmatch(rb"[A-Za-z0-9.!%*_+~'-]+", name)
                        or b'\n' in item or b'\r' in item or b'\0' in item):
                    raise ValueError('invalid SIP header')
                name = self.COMPACT.get(name.lower(), name)
                if name.lower() == b'content-length':
                    if size is not None or not re.fullmatch(rb'[0-9]{1,8}', item.strip(b' \t')):
                        raise ValueError('ambiguous length')
                    size = int(item)
                header_lines.append(name + b':' + item)
            if size is None or size > self.BODY:
                raise ValueError('missing or excessive length')
            end = at + 4 + size
            if len(self.parts) < end:
                break
            raw = b'\r\n'.join(header_lines) + bytes(self.parts[at:end])
            message = raw.decode('utf-8', errors='replace')
            if not all(transaction_key(message)) or not header(message, 'From') or not header(message, 'To'):
                raise ValueError('incomplete transaction')
            messages.append(message)
            if len(messages) > 32:
                raise ValueError('too many messages')
            del self.parts[:end]
        return messages


class ImsInbound:
    """One local TCP listener per IMS server association, driven by the existing select loop.

    Linux owns connection state, flow control, retransmission and segmentation.
    Only the IPsec-protected server/client pair negotiated for this registration
    crosses the boundary of the private TCP namespace (TS 33.203 §7).
    """
    def __init__(self, me, peer, server, client, server_spi, client_spi, observe):
        self.me, self.peer = me, peer
        self.local = socket.inet_pton(socket.AF_INET6, me)
        self.remote = socket.inet_pton(socket.AF_INET6, peer)
        self.ports = server, client
        self.server_spi, self.client_spi = server_spi, client_spi
        self.observe = observe
        self.tun = self.listener = self.conn = None
        self.pending = deque()
        self.epoch = 0
        self.replies = OrderedDict()
        self.records = SipRecords()
        self.last = self.retry = None

    def note(self, label):
        if self.observe:
            try:
                self.observe('IMS stream ' + label)
            except Exception:
                pass

    def readers(self):
        if self.tun is None:
            return []
        return [self.tun, self.listener] + ([self.conn] if self.conn is not None else [])

    def disconnect(self):
        if self.conn is not None:
            self.conn.close()
            self.conn = None
            self.note('closed')
        self.records = SipRecords()
        self.pending.clear()

    def close(self):
        self.disconnect()
        if self.listener is not None:
            self.listener.close()
            self.listener = None
        if self.tun is not None:
            os.close(self.tun)
            self.tun = None

    def matches(self, spi, segment):
        return (spi == self.server_spi and len(segment) >= 20
                and 20 <= (segment[12] >> 4) * 4 <= len(segment)
                and struct.unpack_from('!HH', segment) == self.ports[::-1])

    def receive(self, spi, segment, timing):
        if not self.matches(spi, segment):
            return
        if self.tun is None:
            if (segment[13] & 0x17) != 0x02:
                return
            now = time.clock_gettime(time.CLOCK_BOOTTIME)
            if self.retry is not None and now < self.retry:
                return
            self.retry = now + 30
            try:
                self.tun, self.listener = _private_listener(self.me, self.peer, self.ports[0])
            except (OSError, ValueError, subprocess.SubprocessError):
                self.note('unavailable')
                return
            self.retry = None
            self.note('listener')
        ip = struct.pack('!IHBB', 6 << 28, len(segment), socket.IPPROTO_TCP, 64)
        packet = ip + self.remote + self.local + segment
        try:
            if os.write(self.tun, packet) != len(packet):
                raise OSError('TCP link write')
            self.last = timing
        except BlockingIOError:
            self.note('queue-full')
        except OSError:
            self.close()
            self.note('link-error')

    def flush(self, esp):
        if self.tun is None:
            return
        for _ in range(32):
            try:
                data = os.read(self.tun, 65575)
            except BlockingIOError:
                return
            if not data:
                raise OSError('TCP link closed')
            if (len(data) < 60 or data[0] >> 4 != 6 or data[6] != socket.IPPROTO_TCP
                    or data[8:24] != self.local or data[24:40] != self.remote
                    or struct.unpack_from('!H', data, 4)[0] != len(data)-40
                    or struct.unpack_from('!HH', data, 40) != self.ports):
                continue
            esp._send_inner(self.client_spi, socket.IPPROTO_TCP, data[40:])

    def process(self, ready, esp):
        try:
            if self.tun in ready:
                self.flush(esp)
            if self.conn is not None and self.conn in ready:
                incoming = self.conn.recv(16384)
                if not incoming:
                    self.disconnect()
                else:
                    for message in self.records.feed(incoming):
                        if len(self.pending) >= 32:
                            raise ValueError('SIP stream backlog')
                        self.pending.append(ArrivedText.attach(message, self.last))
            if self.listener in ready:
                sock, addr = self.listener.accept()
                if (self.conn is not None or socket.inet_pton(socket.AF_INET6, addr[0]) != self.remote
                        or addr[1] != self.ports[1]):
                    sock.close()
                    return
                self.conn = sock
                sock.setblocking(False)
                self.epoch += 1
                self.note('connected')
        except BlockingIOError:
            pass
        except ValueError:
            self.note('framing-error')
            self.disconnect()
        except OSError:
            self.note('io-error')
            self.close()

    def take(self):
        message = self.pending.popleft()
        key = transaction_key(message)
        self.replies[key] = self.epoch
        self.replies.move_to_end(key)
        if len(self.replies) > 256:
            self.replies.popitem(last=False)
        method = message.partition(' ')[0]
        self.note('rx-' + (method if method in ('NOTIFY','INVITE','CANCEL','ACK','PRACK','UPDATE','BYE','OPTIONS')
                            else 'other'))
        return self.server_spi, message

    def answer(self, text, esp):
        key = transaction_key(text)
        if key not in self.replies:
            return False
        if self.replies[key] != self.epoch or self.conn is None:
            raise OSError('original connection ended')
        try:
            self.conn.settimeout(0.25)
            self.conn.sendall(text.encode())
            self.conn.setblocking(False)
            self.flush(esp)
        except OSError:
            self.note('tx-error')
            self.disconnect()
            raise
        self.note('reply-' + str(status(text)))
        return True
# END PRIVATE IMS TCP


class Esp:
    delivery = None
    stream = None

    def __init__(self, me, peer, ik):
        self.me, self.peer, self.key = me, peer, ik + b'\0' * 4      # IK_ESP = IK || 32 zero bits (TS 33.203)
        self.seq = {}
        self.received = {}
        self.peer_address = socket.inet_pton(socket.AF_INET6, peer)
        self.out = socket.socket(socket.AF_INET6, socket.SOCK_RAW, 50)
        self.out.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, DEV.encode()); self.out.bind((me, 0))
        self.arrival_clock = ArrivalClock.enable(self.out)

    def enable_stream(self, server, client, server_spi, client_spi, observe):
        self.stream = ImsInbound(self.me, self.peer, server, client, server_spi, client_spi, observe)

    def send(self, spi, sport, dport, payload):
        self._send_inner(spi, socket.IPPROTO_UDP, udp(self.me, self.peer, sport, dport, payload))

    def _send_inner(self, spi, protocol, inner):
        pad = (-(len(inner) + 2)) % 4
        self.seq[spi] = self.seq.get(spi, 0) + 1
        body = struct.pack('!II', spi, self.seq[spi]) + inner + bytes(range(1, pad + 1)) + bytes([pad, protocol])
        self.out.sendto(body + hmac.new(self.key, body, hashlib.sha1).digest()[:12], (self.peer, 0))

    def close(self):
        try:
            if self.stream is not None:
                self.stream.close()
            self.out.close()
        except OSError:
            pass

    def _accept_sequence(self, spi, sequence):
        # Each inbound SA has its own 64-packet anti-replay window (RFC 4303).
        highest, seen = self.received.get(spi, (0, 0))
        distance = highest - sequence
        if sequence == 0 or distance >= 64:
            return False
        if distance < 0:
            seen = 0 if distance <= -64 else (seen << -distance) & ((1 << 64) - 1)
            self.received[spi] = sequence, seen | 1
        else:
            bit = 1 << distance
            if seen & bit:
                return False
            self.received[spi] = highest, seen | bit
        return True

    def recv(self, spis, timeout):
        deadline = time.monotonic() + timeout
        stream = self.stream
        # A nonblocking pass can span TCP segments and local socket events.
        scans = 32 if stream and stream.tun is not None else 1
        while scans > 0 or time.monotonic() < deadline:
            scans -= 1
            if stream and stream.pending:
                return stream.take()
            remaining = max(0, deadline - time.monotonic())
            descriptors = [self.out] + (stream.readers() if stream else [])
            ready, _, _ = select.select(descriptors, [], [], remaining)
            if not ready:
                return None
            if stream and any(fd != self.out for fd in ready):
                stream.process(ready, self)
                if stream.pending:
                    return stream.take()
            if self.out not in ready:
                continue
            timing = None
            clock = getattr(self, 'arrival_clock', None)
            if clock is None:
                pkt, src = self.out.recvfrom(65535)
            else:
                pkt, control, flags, src = self.out.recvmsg(65535, clock.space)
                timing = clock.observe(control, flags)
            if len(pkt) < 30 or socket.inet_pton(socket.AF_INET6, src[0]) != self.peer_address:
                continue
            spi, seq = struct.unpack_from('!II', pkt)
            body, icv = pkt[:-12], pkt[-12:]
            if spi not in spis or not hmac.compare_digest(hmac.digest(self.key, body, 'sha1')[:12], icv):
                continue
            pad, protocol = body[-2:]
            end = len(body) - 2 - pad
            if end < 16 or body[end:-2] != bytes(range(1, pad + 1)):
                continue
            if protocol != 17:
                if protocol == socket.IPPROTO_TCP and stream is not None:
                    segment = body[8:end]
                    if not stream.matches(spi, segment) or not self._accept_sequence(spi, seq):
                        continue
                    stream.receive(spi, segment, timing)
                if protocol == 6 and self.delivery is not None:
                    try:
                        self.delivery.tcp(spi, body, end, timing)
                    except Exception:
                        pass
                continue
            _, _, length, _ = struct.unpack_from('!HHHH', body, 8)
            if length != end - 8 or not self._accept_sequence(spi, seq):
                continue
            message = body[16:end].decode(errors='replace')
            if stream and stream.replies and not status(message):
                stream.replies.pop(transaction_key(message), None)
            if self.delivery is not None:
                try:
                    self.delivery.udp(message, timing)
                except Exception:
                    pass
            return spi, ArrivedText.attach(message, timing)


# -- SIP
def header(text, name):
    return next(iter(headers(text, name)), '')

def headers(text, name):
    head = text.partition('\r\n\r\n')[0]
    return [m.group(1).strip() for m in re.finditer(r'^%s:[ \t]*([^\r\n]*)' % re.escape(name), head, re.M | re.I)]

def registration_aor(response):
    """Use only the registrar's default public identity, first in P-Associated-URI."""
    head = re.sub(r'\r\n[ \t]+', ' ', response.partition('\r\n\r\n')[0])
    field = header(head, 'P-Associated-URI')
    first = re.match(r'^(?:"(?:\\.|[^"\\])*"|[^",<>]+)?\s*<(sip:[^\x00-\x20<>,\x7f]+)>', field, re.I)
    return first[1] if first else None


def subscription_packet(message):
    if message.startswith('NOTIFY '):
        event = header(message, 'Event') or header(message, 'o')
        return event.partition(';')[0].strip().lower() == 'reg'
    return bool(message.startswith('SIP/2.0 ') and
                re.fullmatch(r'[0-9]+[ \t]+SUBSCRIBE', header(message, 'CSeq')))


def _contact_endpoint(uri):
    """The numeric IPv6 SIP endpoint format emitted by Ims.contact()."""
    match = re.fullmatch(r'sip:([^@;?<>\s]+)@\[([a-f0-9:.]+)\]:(\d+)', uri, re.I)
    if match:
        try:
            return match[1], ipaddress.IPv6Address(match[2]), int(match[3])
        except ValueError:
            pass
    return None

def _peer_profile(own, count, peer, grant):
    """Classify the *other* REGISTER item, never return any of its fields."""
    if not count:
        return 'none', 'unknown'
    if count > 1:
        return 'multiple', 'unknown'
    endpoint, params = peer
    if endpoint is None or not 1 <= endpoint[2] <= 65535:
        return 'format', 'unknown'
    kind = 'port' if endpoint[:2] == own[:2] else 'different'
    # Only an explicit unambiguous per-contact expiry is diagnostic.
    expires = []
    for part in params.split(';'):
        key, _, value = part.partition('=')
        if key.strip().lower() == 'expires':
            expires.append(value.strip())
    if len(expires) != 1 or not re.fullmatch(r'[0-9]{1,10}', expires[0]):
        return kind, 'unknown'
    seconds = int(expires[0])
    if seconds > 0xffffffff:
        return kind, 'unknown'
    if not seconds:
        return kind, 'zero'
    return kind, 'shorter' if seconds < grant else 'equal' if seconds == grant else 'longer'


def _withdrawal_head(message):
    # A missing or ambiguous field is not evidence that our binding is gone.
    head, end, _ = message.partition('\r\n\r\n')
    if not end:
        raise ValueError('incomplete withdrawal response')
    head = re.sub(r'\r\n[ \t]+', ' ', head)
    return re.sub(r'(?im)^(Contact|m|Expires|Call-ID|i|CSeq|Via|v)[ \t]+:', r'\1:', head)


def binding_lifetime(response, contact, requested, observe=None):
    """Read our own binding's expiry from the registrar's list of current bindings."""
    own = _contact_endpoint(contact.partition('<')[2].partition('>')[0])
    if own is None:
        raise ValueError('invalid local registration Contact')
    head = re.sub(r'\r\n[ \t]+', ' ', response.partition('\r\n\r\n')[0])
    if requested == 0:
        head = _withdrawal_head(response)
        if len(headers(head, 'Expires')) > 1:
            raise ValueError('ambiguous withdrawal expiry')
    default = header(head, 'Expires')
    durations = []
    own_params = ''
    others = 0
    peer = None
    for field in headers(head, 'Contact') + headers(head, 'm'):
        # Commas and semicolons inside a quoted label or feature value are data.
        unquoted = re.sub(r'"(?:\\.|[^"\\])*"', '""', field)
        entries = re.findall(r'(?:<[^>]*>|[^,<])+', unquoted)
        if requested == 0 and (not entries or ','.join(entries) != unquoted):
            raise ValueError('incomplete withdrawal Contact list')
        for item in entries:
            # A missing comma must not hide a second (possibly local) binding.
            if requested == 0 and (item.count('<') > 1 or item.count('>') > 1 or
                                   len(re.findall(r'(?:^|[< \t])sips?:', item, re.I)) > 1):
                raise ValueError('ambiguous withdrawal Contact item')
            if '<' in item:
                uri, _, params = item.partition('<')[2].partition('>')
            else:
                uri, _, params = item.partition(';')
            endpoint = re.split(r'[;?]', uri.strip(), maxsplit=1)
            parsed = _contact_endpoint(endpoint[0])
            if requested == 0 and parsed is None and not re.fullmatch(
                    r'sips?:[^@,<>\s]+@[a-z0-9.-]+(?::[0-9]{1,5})?', endpoint[0], re.I):
                raise ValueError('unresolved withdrawal Contact')
            if parsed != own:
                others += 1
                if observe and others == 1:
                    peer = parsed, params
                continue
            if len(endpoint) != 1:
                # The client emits a plain URI. A rewritten URI with our
                # address and port is ambiguous, including during removal.
                raise ValueError('local registration URI parameters unconfirmed')
            own_params = params
            lifetimes = [part.partition('=')[2].strip() for part in params.split(';')
                         if part.partition('=')[0].strip().lower() == 'expires']
            if requested == 0 and len(lifetimes) > 1:
                raise ValueError('ambiguous local withdrawal expiry')
            expires = lifetimes[0] if lifetimes else default
            if not re.fullmatch(r'[0-9]+', expires):
                raise ValueError('registration Contact expiry missing or invalid')
            durations.append(int(expires))
    print('registration bindings: local=%d other=%d' % (len(durations), others))
    if requested == 0:
        if any(durations):
            raise ValueError('local registration Contact still active')
        return 0
    if not durations or min(durations) <= 0:
        raise ValueError('local registration Contact missing or expired')
    grant = min(durations)
    if observe:
        try:
            kind, ttl = _peer_profile(own, others, peer, grant)
            observe(f'registration peer kind={kind} ttl={ttl}')
            # Only classify unquoted Contact features on a known local binding.
            # No peer values leave this function or participate in routing.
            if 'audio' in contact.partition('>')[2].split(';'):
                tags = [s for s in own_params.split(';') if s.partition('=')[0].strip().lower() == 'audio']
                echo = ('ambiguous' if len(durations) != 1 or len(tags) > 1 else
                        'absent' if not tags else 'parameter' if '=' in tags[0] else 'bare')
                same = 'unknown'
                if kind in ('different', 'port'):
                    same = 'yes' if peer[0][0] == own[0] else 'no'
                observe(f'registration audio_echo={echo} peer_user_match={same}')
        except Exception:
            # Failure to report an optional observation cannot undo a grant.
            pass
    return grant

def status(text):
    m = re.match(r'SIP/2\.0 ([1-6][0-9]{2})(?: |\r?\n|$)', text)
    return int(m.group(1)) if m else 0

def matches_response(request_text, response):
    if status(response) < 200:
        return False
    if request_text.startswith('REGISTER ') and header(request_text, 'Expires') == '0':
        try:
            response = _withdrawal_head(response)
        except ValueError:
            return False
        vias = headers(response, 'Via') + headers(response, 'v')
        if (len(headers(response, 'Call-ID') + headers(response, 'i')) != 1
                or len(headers(response, 'CSeq')) != 1 or len(vias) != 1 or ',' in vias[0]
                or len(re.findall(r'(?:^|;)[ \t]*branch[ \t]*=', vias[0], re.I)) != 1):
            return False
    def branch(message):
        via = header(message, 'Via') or header(message, 'v')
        match = re.search(r'(?:^|;)[ \t]*branch=([^;, \t]+)', via.split(',', 1)[0], re.I)
        return match.group(1) if match else None
    expected = branch(request_text)
    return bool(expected and branch(response) == expected
                and (header(response, 'Call-ID') or header(response, 'i')) == header(request_text, 'Call-ID')
                and header(response, 'CSeq') == header(request_text, 'CSeq'))


class ProtectedPath(NamedTuple):
    esp: object
    client_spi: int
    server_spi: int
    peer_spi: int
    port: int
    peer_port: int

    def send(self, message):
        self.esp.send(self.peer_spi, self.port, self.peer_port, message.encode())

    def recv(self, timeout):
        return self.esp.recv({self.client_spi, self.server_spi}, timeout)

    def stream(self):
        channel = getattr(self.esp, 'stream', None)
        return channel if isinstance(channel, ImsInbound) else None

    def readers(self):
        channel = self.stream()
        return [self.esp.out] + (channel.readers() if channel else [])

    def buffered(self):
        channel = self.stream()
        return bool(channel and channel.pending)


class RefreshExchange:
    """A positive re-REGISTER progresses on the thread that owns the SIP reader."""
    def __init__(self, ua, expires, old_valid_until):
        self.ua = ua
        self.old_valid_until = old_valid_until
        self.expires = expires
        self.candidate, message = ua._refresh_offer(expires)
        self.old = ua.protected_path()
        self.new = None
        self.keys = None
        self.worker = None
        self.done = False
        self.response = None
        self.error = None
        self.leg(self.old, message, 4)

    def leg(self, path, message, interval):
        self.path, self.message, self.interval = path, message, interval
        self.attempts = 0
        self.transmit()

    def transmit(self):
        self.path.send(self.message)
        self.attempts += 1
        self.deadline = time.monotonic() + self.interval

    def wait_time(self):
        if self.done:
            return 0
        if self.keys is not None:
            return 0.05
        return max(0, self.deadline - time.monotonic())

    def tick(self):
        if self.done:
            return
        try:
            if self.keys is not None:
                if not self.keys.done():
                    return
                keys = self.keys.result()
                self.keys = None
                message = self.candidate._authenticated_request(keys, self.expires, None)
                self.new = self.candidate.protected_path()
                self.ua.cseq = self.candidate.cseq
                self.leg(self.new, message, 6)
            elif time.monotonic() >= self.deadline:
                if self.attempts >= 3:
                    raise RuntimeError('no answer to REGISTER')
                self.transmit()
        except Exception as error:
            self.error = error
            self.done = True

    def consume(self, path, message):
        if self.done or not matches_response(self.message, message):
            return False
        code = status(message)
        if self.new is None and (path != self.old or self.keys is not None):
            return True
        if self.new is not None:
            # TS 33.203 §7.4.1a: SM12 succeeds on the new SA. An error on
            # the authenticated retry can arrive on the existing association.
            if (code == 200 and path != self.new) or (code != 200 and path != self.old):
                return True
        try:
            if code == 401 and self.new is None:
                self.candidate.cseq = self.ua.cseq
                challenge = self.candidate._challenge(message)
                self.worker = ThreadPoolExecutor(max_workers=1)
                self.keys = self.worker.submit(aka, *challenge)
            elif code == 200:
                binding_lifetime(message, self.ua.contact(), self.expires)
                if self.new is not None:
                    self.candidate._accepted(message, self.expires, None)
                    self.ua._adopt(self.candidate)
                    self.ua.retire(self.old, self.old_valid_until)
                self.response, self.done = message, True
            else:
                raise RuntimeError('re-REGISTER status %d' % code)
        except Exception as error:
            self.error, self.done = error, True
        return True

    def close(self, wait=True):
        if self.worker is not None:
            self.worker.shutdown(wait=wait, cancel_futures=True)
        esp = self.candidate.esp
        if esp is not None and esp is not self.ua.esp and esp is not self.old.esp:
            esp.close()


def transaction_key(message):
    via = header(message, 'Via') or header(message, 'v')
    return (header(message, 'Call-ID') or header(message, 'i'), header(message, 'CSeq'), via)


def advertised_proxies(alias):
    """The driver places a link-local address before its two P-CSCF slots."""
    words = alias.split()
    if len(words) != 3:
        return []
    peers = []
    for field in words[1:]:
        try:
            address = ipaddress.IPv6Address(field)
        except ValueError:
            continue
        if (address.is_unspecified or address.is_multicast or address.is_loopback
                or address.ipv4_mapped is not None or address.scope_id is not None):
            continue
        peer = str(address)
        if peer not in peers:
            peers.append(peer)
    return peers


class Ims:
    """One registration with its security associations; requests from our client port, requests to our server port."""
    def __init__(self):
        with open('/sys/class/net/%s/ifalias' % DEV) as alias:
            self.proxies = advertised_proxies(alias.read())
        if not self.proxies:
            raise RuntimeError('no proxy advertised')
        self.pcscf = self.proxies[0]
        out = subprocess.run(['ip', '-6', '-o', 'addr', 'show', 'dev', DEV, 'scope', 'global'], capture_output=True, text=True).stdout
        self.me = re.search(r'inet6 ([0-9a-f:]+)/', out).group(1)
        self.imsi = imsi()
        home = home_plmn(self.imsi)
        if home is None:
            raise RuntimeError('SIM home PLMN is unknown or ambiguous')
        self.home_plmn = home
        self.dom = 'ims.mnc%s.mcc%s.3gppnetwork.org' % (home[3:].zfill(3), home[:3])
        self.impi = '%s@%s' % (self.imsi, self.dom); self.impu = 'sip:' + self.impi
        self.voice_policy = voice_policy(home)
        self.pc, self.ps = self.voice_policy.client, self.voice_policy.server
        self.spi_c, self.spi_s = random.randint(0x10000, 2**31), random.randint(0x10000, 2**31)
        self.call, self.tag, self.cseq = '%x@a22x' % random.getrandbits(64), '%x' % random.getrandbits(32), 0
        self.client = 'ipsec-3gpp;alg=hmac-sha-1-96;ealg=null;spi-c=%d;spi-s=%d;port-c=%d;port-s=%d' % (self.spi_c, self.spi_s, self.pc, self.ps)
        self.esp = None; self.identity = self.impu; self.routes = []
        self.use_equipment = False
        self._equipment = None
        self.pending = deque(maxlen=32)
        self.reg_handler = None
        self.refresh_exchange = None
        self.cancelled_aka = None
        self.old_paths = {}
        self.transactions = OrderedDict()

    def contact(self):
        # without +g.3gpp.smsip: the client takes no SMS over IMS (SIP MESSAGE), so the network keeps sending SMS the
        # ordinary way (SGs/CS), where the modem module receives them, also during a VoLTE call
        # GSMA IR.92 §2.2.1 / RFC 3840. Audio is a Contact feature, outside the URI.
        return '<sip:%s@[%s]:%d>;audio;+g.3gpp.icsi-ref="%s"' % (self.imsi, self.me, self.ps, MMTEL_ICSI)

    def _registered_device(self):
        home = getattr(self, 'home_plmn', '')
        return (re.fullmatch(r'[0-9]{5,6}', home) and self.imsi.startswith(home)
                and self.dom == 'ims.mnc%s.mcc%s.3gppnetwork.org' % (home[3:].zfill(3), home[:3])
                and self.pcscf in self.proxies)

    def _register(self, port, auth, extra, expires, binding_contact=None, protected=False):
        observe = getattr(self, 'registration_observer', None)
        contact = binding_contact or self.contact()
        if '+sip.instance' in contact.lower():
            raise ValueError('unexpected registration parameter')
        # 3GPP IMS REGISTER only, after negotiation of the protected path.
        # contact() also builds dialog and subscription requests and must
        # never carry the private identifier.
        if protected and getattr(self, '_equipment', None):
            if (self.esp is None or port != self.ps or not self._registered_device() or
                    'Security-Verify:' not in extra or contact != self.contact()):
                raise ValueError('wrong registration context')
            contact += instance_parameter(self._equipment)
        if observe and 'Security-Verify:' in extra:
            observe('protected REGISTER PANI ' + ('present' if 'P-Access-Network-Info:' in extra else 'omitted'))
        self.cseq += 1
        return ('REGISTER sip:%s SIP/2.0\r\n' % self.dom +
                'Via: SIP/2.0/UDP [%s]:%d;branch=z9hG4bK%x;rport\r\n' % (self.me, port, random.getrandbits(48)) +
                'Max-Forwards: 70\r\nFrom: <%s>;tag=%s\r\nTo: <%s>\r\nCall-ID: %s\r\nCSeq: %d REGISTER\r\n' % (self.impu, self.tag, self.impu, self.call, self.cseq) +
                'Contact: %s\r\nExpires: %d\r\n' % (contact, expires) +
                'Supported: path,sec-agree\r\nRequire: sec-agree\r\nProxy-Require: sec-agree\r\n' + extra +
                'Authorization: %s\r\nUser-Agent: A22x Debian\r\n' % auth +
                'Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,MESSAGE,OPTIONS,NOTIFY,REFER\r\nContent-Length: 0\r\n\r\n')

    def register(self, expires=7200):
        self._finish_cancelled_aka(wait=True)
        if expires and getattr(self, 'use_equipment', False) and self._equipment is None and self._registered_device():
            result, self._equipment = equipment_instance()
            observer = getattr(self, 'registration_observer', None)
            if observer:
                observer('registration equipment ' + result)
            if result == 'changed':
                raise RuntimeError('radio changed before registration')
        first = self._register(5060, 'Digest username="%s",realm="%s",uri="sip:%s",nonce="",response=""' % (self.impi, self.dom, self.dom),
                               'Security-Client: %s\r\n' % self.client, expires)
        for slot, proxy in enumerate(self.proxies, start=1):
            with socket.socket(socket.AF_INET6, socket.SOCK_DGRAM) as sock:
                sock.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, DEV.encode())
                sock.bind((self.me, 5060))
                try:
                    sock.connect((proxy, 5060))
                    answer = self.initial_response(sock, first)
                except (ConnectionRefusedError, TimeoutError):
                    answer = None
                except OSError as error:
                    if error.errno not in (errno.ENETUNREACH, errno.EHOSTUNREACH):
                        raise
                    answer = None
                if answer is not None:
                    self.pcscf = proxy
                    print('registration challenge exchange: response from proxy slot', slot)
                    return self._complete(answer, expires)
            print('registration challenge exchange: no matching response from proxy slot', slot)
        raise RuntimeError('no matching answer from the P-CSCF')

    @staticmethod
    def initial_response(sock, first):
        for _ in range(3):
            sock.send(first.encode())
            deadline = time.monotonic() + 4
            while (remaining := deadline - time.monotonic()) > 0:
                sock.settimeout(remaining)
                try:
                    response = sock.recv(65535).decode(errors='replace')
                except socket.timeout:
                    break
                if matches_response(first, response):
                    return response
        return None

    def _new_client(self):
        """TS 33.203 §7.4.0: change the protected client port, retain the server port bound to Contact."""
        primary = getattr(self, 'voice_policy', VoicePolicy()).client
        self.pc = primary if self.pc != primary else primary + 10
        self.spi_c, self.spi_s = random.randint(0x10000, 2**31), random.randint(0x10000, 2**31)
        self.client = 'ipsec-3gpp;alg=hmac-sha-1-96;ealg=null;spi-c=%d;spi-s=%d;port-c=%d;port-s=%d' % (self.spi_c, self.spi_s, self.pc, self.ps)

    def _refresh_offer(self, expires):
        candidate = copy.copy(self)
        candidate.reg_handler = None
        candidate._new_client()
        text = self._register(self.ps, self.authorization(),
                              'Security-Client: %s\r\nSecurity-Verify: %s\r\n' % (candidate.client, self.server) + pani_header(), expires, None, True)
        return candidate, text

    def refresh(self, expires=7200):
        """Re-registration (TS 33.203): over the present associations, offering new ones; the network either accepts
        (200) or challenges again (401), and then the new associations take over."""
        # Advertise a new association without changing the existing binding's Contact.
        # It must still be reachable (and removable) after a timeout or refusal.
        self._finish_cancelled_aka(wait=True)
        candidate, text = self._refresh_offer(expires)
        response = self.request(text, timeout=4)
        code = status(response)
        if code == 200:
            if expires == 0:
                binding_lifetime(response, self.contact(), 0)
            return response
        if code != 401:
            raise RuntimeError('re-REGISTER status %d' % code)
        candidate.cseq = self.cseq
        try:
            done = candidate._complete(response, expires, self.contact() if expires == 0 else None)
        except BaseException:
            # A failed exchange still consumed its sequence numbers.
            self.cseq = candidate.cseq
            if candidate.esp is not self.esp:
                candidate.esp.close()
            raise
        self.esp.close()
        candidate.reg_handler = getattr(self, 'reg_handler', None)
        self.__dict__.update(candidate.__dict__)
        return done

    def _complete(self, text, expires, binding_contact=None):
        challenge = self._challenge(text)
        register = self._authenticated_request(aka(*challenge), expires, binding_contact)
        return self._accepted(self.request(register), expires, binding_contact)

    def _challenge(self, text):
        if status(text) != 401:
            raise RuntimeError('expected registration challenge')
        www, self.server = header(text, 'WWW-Authenticate'), header(text, 'Security-Server')
        realm_field = re.search(r'\brealm="([^"]+)"', www, re.I)
        nonce_field = re.search(r'\bnonce="([^"]+)"', www, re.I)
        if not realm_field or not nonce_field:
            raise RuntimeError('missing registration challenge')
        realm, nonce = realm_field.group(1), nonce_field.group(1)
        raw = base64.b64decode(nonce, validate=True)
        if len(raw) < 32:
            raise RuntimeError('incomplete AKA challenge')
        self.realm, self.nonce = realm, nonce
        return raw[:16], raw[16:32]

    def _authenticated_request(self, keys, expires, binding_contact):
        res, ck, ik = keys
        sv = dict(kv.split('=') for kv in self.server.split(';')[1:] if '=' in kv)
        self.p_spi_c, self.p_spi_s, self.p_pc, self.p_ps = int(sv['spi-c']), int(sv['spi-s']), int(sv['port-c']), int(sv['port-s'])
        self.esp = Esp(self.me, self.pcscf, ik)
        if getattr(self, 'incoming_stream', False) and hasattr(type(self.esp), 'enable_stream'):
            self.esp.enable_stream(self.ps, self.p_pc, self.spi_s, self.p_spi_c,
                                   getattr(self, 'delivery_observer', None))
        if getattr(self, 'delivery_observer', None):
            self.esp.delivery = DeliveryTimes(self.delivery_observer, self.p_pc, self.ps, self.spi_s)
        self.res, self.nc = res, 0
        return self._register(self.ps, self.authorization(), 'Security-Client: %s\r\nSecurity-Verify: %s\r\n' % (self.client, self.server) + pani_header(), expires, binding_contact, protected=True)

    def _accepted(self, text, expires, binding_contact):
        if status(text) != 200:
            raise RuntimeError('REGISTER status %d' % status(text))
        if expires == 0:
            binding_lifetime(text, binding_contact or self.contact(), 0)
        assoc = [u.strip('<> ') for h in headers(text, 'P-Associated-URI') for u in h.split(',')]
        self.identity = next((u for u in assoc if u.startswith('tel:')), assoc[0] if assoc else self.impu)
        self.routes = [r for h in headers(text, 'Service-Route') for r in h.split(',')]
        return text

    @property
    def auth(self):
        return self.authorization()

    def authorization(self):
        """Digest AKAv1-MD5 with RES as the password; every request counts up nc (a repeated nc is a replay)."""
        self.nc += 1; uri = 'sip:%s' % self.dom; cnonce = '%x' % random.getrandbits(64); nc = '%08x' % self.nc
        ha1 = hashlib.md5(('%s:%s:' % (self.impi, self.realm)).encode() + self.res).hexdigest()
        ha2 = hashlib.md5(('REGISTER:%s' % uri).encode()).hexdigest()
        resp = hashlib.md5(('%s:%s:%s:%s:auth:%s' % (ha1, self.nonce, nc, cnonce, ha2)).encode()).hexdigest()
        return ('Digest username="%s",realm="%s",nonce="%s",uri="%s",response="%s",algorithm=AKAv1-MD5,qop=auth,nc=%s,cnonce="%s"'
                % (self.impi, self.realm, self.nonce, uri, resp, nc, cnonce))

    def protected_path(self):
        return ProtectedPath(self.esp, self.spi_c, self.spi_s, self.p_spi_s, self.pc, self.p_ps)

    def _finish_cancelled_aka(self, wait):
        # A SIM operation already submitted to the modem cannot be recalled.
        # Consume its result before issuing another AKA; never adopt its keys.
        future = getattr(self, 'cancelled_aka', None)
        if future is not None:
            if not wait and not future.done():
                return False
            try:
                future.result()
            except Exception:
                pass
            self.cancelled_aka = None
        return True

    def start_refresh(self, expires, old_valid_until):
        if self.refresh_exchange is None and self._finish_cancelled_aka(wait=False):
            self.refresh_exchange = RefreshExchange(self, expires, old_valid_until)

    def poll_refresh(self):
        exchange = self.refresh_exchange
        if exchange is None:
            return None
        exchange.tick()
        if not exchange.done:
            return None
        self.refresh_exchange = None
        exchange.close()
        if exchange.error is not None:
            raise exchange.error
        return exchange.response

    def cancel_refresh(self):
        """Drop the positive REGISTER without disturbing call or NOTIFY transactions."""
        exchange, self.refresh_exchange = self.refresh_exchange, None
        if exchange is None:
            return
        exchange.done = True
        exchange.response = exchange.error = None
        if exchange.keys is not None:
            self.cancelled_aka = exchange.keys
        exchange.close(wait=False)

    def stop_refresh(self):
        self.cancel_refresh()
        self._finish_cancelled_aka(wait=True)
        for path in self.old_paths:
            path.esp.close()
        self.old_paths.clear()
        self.transactions.clear()

    def _adopt(self, candidate):
        # Only registration and protected transport are replaced. Media/dialog
        # and the service's transaction ownership may have changed concurrently.
        for field in ('pc', 'spi_c', 'spi_s', 'client', 'cseq', 'server', 'p_spi_c', 'p_spi_s',
                      'p_pc', 'p_ps', 'esp', 'realm', 'nonce', 'res', 'nc', 'identity', 'routes'):
            setattr(self, field, getattr(candidate, field))

    def retire(self, path, old_valid_until):
        # Keep a bounded overlap, capped at the old lease including suspend.
        now = time.clock_gettime(time.CLOCK_BOOTTIME)
        deadline = min(now + 32, old_valid_until)
        if deadline > now and path in self.transactions.values():
            self.old_paths[path] = deadline
        else:
            path.esp.close()

    def _paths(self):
        now = time.clock_gettime(time.CLOCK_BOOTTIME)
        for path, end in list(self.old_paths.items()):
            if now >= end:
                del self.old_paths[path]
                path.esp.close()
                for key in [key for key, route in self.transactions.items() if route == path]:
                    del self.transactions[key]
        paths = [self.protected_path(), *self.old_paths]
        exchange = self.refresh_exchange
        if exchange is not None and not exchange.done and exchange.new is not None:
            paths.append(exchange.new)
        return paths

    def read_sockets(self):
        return [fd for path in self._paths() for fd in path.readers()]

    def read_timeout(self, timeout, wake_completed=True):
        exchange = self.refresh_exchange
        if exchange is not None and (wake_completed or not exchange.done):
            timeout = min(timeout, exchange.wait_time())
        if self.old_paths:
            timeout = min(timeout, max(0, min(self.old_paths.values()) - time.clock_gettime(time.CLOCK_BOOTTIME)))
        return timeout

    def _remember(self, response, key, path):
        transactions = self.transactions
        transactions[response, key] = path
        transactions.move_to_end((response, key))
        if len(transactions) > 256:
            transactions.popitem(last=False)

    def _read_network(self, timeout):
        # When used as a standalone client, Ims has no live refresh dispatcher.
        if not hasattr(self, 'transactions'):
            got = self.esp.recv({self.spi_c, self.spi_s}, timeout)
            return got[1] if got else None
        paths = self._paths()
        timeout = self.read_timeout(timeout, wake_completed=False)
        if len(paths) == 1:
            got = paths[0].recv(timeout)
            packets = [(paths[0], got)]
        else:
            readers = [(path, path.readers()) for path in paths]
            sockets = [fd for _, group in readers for fd in group]
            ready = select.select(sockets, [], [], 0 if any(p.buffered() for p in paths) else timeout)[0]
            packets = ((p, p.recv(0)) for p, group in readers if p.buffered() or any(fd in ready for fd in group))
        for path, got in packets:
            if not got:
                continue
            message = got[1]
            exchange = self.refresh_exchange
            if exchange is not None and exchange.consume(path, message):
                continue
            if exchange is not None and path == exchange.new and path != self.protected_path():
                # Only the authenticated REGISTER response is usable on a tentative SA.
                continue
            if header(message, 'CSeq').endswith(' REGISTER') and status(message):
                # Late finals for an earlier REGISTER belong to no dialog.
                continue
            key = transaction_key(message)
            response = bool(status(message))
            if path in self.old_paths and self.transactions.get((response, key)) != path:
                # A CANCEL/non-2xx ACK can finish its pending INVITE transaction.
                seq, _, method = key[1].partition(' ')
                invite = (key[0], seq + ' INVITE', key[2])
                if response or method not in ('ACK', 'CANCEL') or self.transactions.get((False, invite)) != path:
                    continue
            if not response:
                self._remember(False, key, path)
            return message
        return None

    def send(self, text):
        """A request from our client port to the P-CSCF's server port."""
        if hasattr(self, 'transactions') and not text.startswith('REGISTER '):
            key = transaction_key(text)
            current = self._paths()[0]
            prior = self.transactions.get((True, key))
            number, _, method = key[1].partition(' ')
            if prior is None and method in ('CANCEL', 'ACK'):
                # CANCEL and a non-2xx ACK reuse the INVITE's top Via and
                # CSeq number. A 2xx ACK uses a new branch and cannot match.
                invite = (key[0], number + ' INVITE', key[2])
                prior = self.transactions.get((True, invite))
            path = prior if prior is not None and prior in self.old_paths else current
            self._remember(True, key, path)
            path.send(text)
        else:
            self.esp.send(self.p_spi_s, self.pc, self.p_ps, text.encode())

    def answer(self, text):
        """Use the protected association on which this server transaction arrived."""
        if hasattr(self, 'transactions'):
            current = self._paths()[0]
            prior = self.transactions.get((False, transaction_key(text)))
            # The old association may already have expired when the user answers.
            path = prior if prior is not None and prior in self.old_paths else current
            channel = path.stream()
            if channel and channel.answer(text, path.esp):
                return
            if re.match(r'^SIP/2\.0/TCP\b', header(text, 'Via') or header(text, 'v'), re.I):
                raise OSError('TCP server transaction expired')
            path.send(text)
        else:
            self.send(text)

    def has_pending(self):
        if getattr(self, 'pending', None):
            return True
        return bool(getattr(self, 'esp', None) and hasattr(self, 'transactions')
                    and any(p.buffered() for p in self._paths()))

    def queued_cancel(self, invite):
        """Check already available deliveries before committing an incoming answer.

        A modem transaction can take time. Preserve unrelated requests and
        their ordering; do not throw away anything to make room for a read.
        """
        call_id = header(invite, 'Call-ID')
        seq = re.fullmatch(r'([0-9]{1,10})[ \t]+INVITE', header(invite, 'CSeq'))
        branch = re.search(r';[ \t]*branch=([^;\s,]+)', header(invite, 'Via'), re.I)
        if not (call_id and seq and branch):
            return None

        def matches(message):
            if not message.startswith('CANCEL ') or header(message, 'Call-ID') != call_id:
                return False
            number = re.fullmatch(r'([0-9]{1,10})[ \t]+CANCEL', header(message, 'CSeq'))
            via = re.search(r';[ \t]*branch=([^;\s,]+)', header(message, 'Via'), re.I)
            return bool(number and via and int(number[1]) == int(seq[1]) and via[1] == branch[1])

        for i, queued in enumerate(self.pending):
            if matches(queued):
                del self.pending[i]
                return queued
        for _ in range(min(8, self.pending.maxlen - len(self.pending))):
            incoming = self._read_network(0)
            if incoming is None:
                break
            if matches(incoming):
                return incoming
            self.pending.append(incoming)
        return None

    def _defer_request(self, text):
        if not text.startswith('SIP/2.0') and text not in self.pending:
            self.pending.append(text)

    def receive(self, timeout):
        if getattr(self, 'pending', None):
            incoming = self.pending.popleft()
        else:
            incoming = self._read_network(timeout)
        handler = getattr(self, 'reg_handler', None)
        if incoming and handler and subscription_packet(incoming) and handler(incoming):
            return None
        return incoming

    def request(self, text, timeout=6):
        """Send a request and wait for its final response (1xx are skipped)."""
        for _ in range(3):
            self.send(text)
            deadline = time.monotonic() + timeout
            while (remaining := deadline - time.monotonic()) > 0:
                if text.startswith('REGISTER ') or not hasattr(self, 'transactions'):
                    got = self.esp.recv({self.spi_c, self.spi_s}, remaining)
                    if got is None:
                        break
                    incoming = got[1]
                else:
                    if self.refresh_exchange is not None:
                        self.refresh_exchange.tick()
                    incoming = self._read_network(remaining)
                    if incoming is None:
                        continue
                if matches_response(text, incoming):
                    return incoming
                if subscription_packet(incoming):
                    handler = getattr(self, 'reg_handler', None)
                    if handler:
                        handler(incoming)
                    continue
                # A call may arrive during re-registration. Leave its signaling for
                # the service loop, and continue reading this transaction's socket.
                if (header(incoming, 'Call-ID') or header(incoming, 'i')) != header(text, 'Call-ID') or not status(incoming):
                    if incoming not in self.pending:
                        self.pending.append(incoming)
        raise RuntimeError('no answer to ' + text.split()[0])

    def deregister(self):
        """Expires 0 as a re-registration over the present associations; if that fails, as a fresh registration."""
        try:
            self.refresh(0)
            return True
        except Exception as e:
            print('deregister over current association:', type(e).__name__)
        retry = None
        try:
            retry = Ims()
            if self.pc != retry.pc:
                retry._new_client()
            # A successful REGISTER for a different contact would not remove this one.
            if self.contact() != retry.contact() or self.dom != retry.dom:
                return False
            retry._equipment = getattr(self, '_equipment', None)
            retry.register(expires=0)
            return True
        except Exception as e:
            print('deregister with fresh association:', type(e).__name__)
            return False
        finally:
            if retry and retry.esp:
                retry.esp.close()
