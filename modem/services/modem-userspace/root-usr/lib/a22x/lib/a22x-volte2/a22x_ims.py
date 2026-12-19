#!/usr/bin/env python3
"""a22x-ims: the phone's VoLTE service (D13), started and spoken to by a22x-modemd.

It stays registered in IMS while the phone is on LTE (re-registering before the registration runs out), tells the
modem the registration state as stock Android does (1608 and the frames around it), takes calls to the phone that come
over IMS, and makes calls over the same registration. Without a registration (2G, no IMS session, refusals) calls go the
ordinary way: a22x-modemd decides that from the lines below.

USSI shares the process pipes through the ussi command and event. Its data must never be logged.
stdin, one command per line:  call @ID NUMBER | answer | hangup | busy | quit
D14 negotiated extension:    multi enable -> multi ready
                             multi hold|accept|replace|drop KEY | multi drop-all
                             multi KEY waiting|active|held|ended|failed [DETAIL] | multi done
stdout, one event per line:   registered | unregistered WHY | incoming NUMBER |
                              active | ended WHY (incoming)
                              out ID EVENT (outgoing progress, ringing, active, ended WHY or fallback WHY)
Each outgoing ID belongs to one command on this pipe. Only a matching pre-INVITE fallback can request CS.
SIP outline and the modem's verdicts go to /run/a22x-ims.txt (root only); SIP messages carry identities, so they are
never written out in full. The service waits in select() between events: no polling while idle (standby current)."""
import math, os, random, re, select, signal, sys, tempfile, time
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import ims as I_                      # noqa: E402  (tests replace I_.Ims)
import call_out as co                 # noqa: E402  (tests replace the modem functions)
import volte_in as vi                 # noqa: E402

LOG = '/run/a22x-ims.txt' if not I_.LANE else '/run/a22x-ims2.txt'
MARK = '/var/lib/a22x-modem/volte-registered' + ('2' if I_.LANE else '')
STATE = '/sys/kernel/debug/a22x_sms/state'
ALIAS = '/sys/class/net/%s/ifalias' % I_.DEV
IF_INET6 = '/proc/net/if_inet6'
EXPIRES = 7200                  # asked for; the network's 200 OK says what it grants
RETRY = [30, 60, 120, 300, 600, 900]
CHECK = 10.0                    # seconds between looks at LTE and the IMS session while idle
READY_RADIO_RECHECK = 0.1        # only while an ESP packet is queued and the radio gate is closed
CS_RETURN_GRACE = 45.0          # keep the bound ESP socket across a short CS excursion on the same PDN
RING_MAX = 120                  # an unanswered incoming call is given up (the network normally cancels it first)
# Only report fallback before attempting INVITE. A SIP status alone
# provides neither a CS retry instruction nor fresh dual-domain attachment.
ENDED = {486: 'busy', 600: 'busy', 603: 'declined', 404: 'no-such-number', 484: 'no-such-number', 604: 'no-such-number',
         480: 'unavailable', 487: 'local'}
from dialplan import full_number
from reg_event import Subscription
from reginfo import uri_key

ctl = sys.stdout
# RFC 3261 §17.2.2, Timer J on this UDP transport (64 * the default T1).
NOTIFY_TRANSACTION_LIFE = 32


class Stop(BaseException):
    """SIGTERM or "quit": leave whatever is going on (its cleanup runs) and deregister."""


class SessionLost(RuntimeError):
    pass


def say(*a):
    try:
        print(*a, file=ctl, flush=True)
    except (OSError, ValueError):
        pass


def _unquoted_parts(value, separator):
    """Split a SIP header outside quoted strings. Ignore an incomplete trailing value."""
    quoted = escaped = False
    start = 0
    for i, char in enumerate(value):
        if escaped:
            escaped = False
        elif quoted and char == '\\':
            escaped = True
        elif char == '"':
            quoted = not quoted
        elif not quoted and char == separator:
            yield value[start:i].strip()
            start = i + 1
    if not quoted:
        yield value[start:].strip()


def cancel_codes(message):
    """Only numeric SIP and Q.850 causes. Never return free text or arbitrary parameters."""
    head = re.sub(r'\r\n[ \t]+', ' ', message.partition('\r\n\r\n')[0])
    found = {'sip': set(), 'q.850': set()}
    for value in I_.headers(head, 'Reason'):
        for item in _unquoted_parts(value, ','):
            fields = iter(_unquoted_parts(item, ';'))
            proto = next(fields, '').lower()
            if proto not in found:
                continue
            for field in fields:
                m = re.fullmatch(r'cause\s*=\s*([0-9]{1,3})', field, re.I)
                if m:
                    code = int(m[1])
                    if (100 <= code <= 699 if proto == 'sip' else 1 <= code <= 127):
                        found[proto].add(code)
    return tuple('none' if not codes else str(next(iter(codes))) if len(codes) == 1
                 else 'multiple' for codes in found.values())


def cancel_relation(invite, cancel):
    """Describe the top Via and CSeq correspondence without exposing their values."""
    def via(message):
        h = I_.header
        value = next(_unquoted_parts(h(message, 'Via') or h(message, 'v'), ','), '')
        fields = iter(_unquoted_parts(value, ';'))
        first = re.fullmatch(r'SIP/2\.0/[A-Za-z0-9]+[ \t]+(\S+)', next(fields, ''), re.I)
        branches = [f.partition('=')[2].strip() for f in fields
                    if f.partition('=')[0].strip().lower() == 'branch']
        if first and len(branches) == 1 and branches[0].startswith('z9hG4bK'):
            return first[1].lower(), branches[0]
    a, b = via(invite), via(cancel)
    orig = re.fullmatch(r'([0-9]{1,10})[ \t]+INVITE', I_.header(invite, 'CSeq'))
    end = re.fullmatch(r'([0-9]{1,10})[ \t]+CANCEL', I_.header(cancel, 'CSeq'))
    if not (a and b and orig and end):
        return 'unknown'
    if a != b:
        return 'via-differs'
    return 'same' if int(orig[1]) == int(end[1]) else 'cseq-differs'


def log(*a):
    print(time.strftime('%H:%M:%S'), *a, flush=True)


class RegistrationMarker:
    """Keep only an upper bound on the remaining lifetime, or 'unknown'.

    On restart a full saved interval is waited again. This deliberately
    overestimates the lifetime across reboots and wall-clock changes.
    """
    def __init__(self):
        self.current = 0
        try:
            with open(MARK, 'rb') as saved:
                match = re.fullmatch(rb'ttl ([1-9][0-9]{0,9})\n', saved.read(64))
        except FileNotFoundError:
            self.prior = 0
        else:
            self.prior = elapsed() + int(match[1]) if match else math.inf

    @staticmethod
    def write(deadline):
        directory = os.path.dirname(MARK)
        if deadline:
            remaining = 0 if math.isinf(deadline) else max(1, math.ceil(deadline - elapsed()))
            value = 'ttl %d\n' % remaining if remaining else 'unknown\n'
            tmp = tempfile.NamedTemporaryFile(mode='w', dir=directory, delete=False)
            try:
                with tmp:
                    tmp.write(value)
                    tmp.flush()
                    os.fsync(tmp.fileno())
                os.replace(tmp.name, MARK)
            finally:
                if os.path.exists(tmp.name):
                    os.unlink(tmp.name)
        else:
            try:
                os.unlink(MARK)
            except FileNotFoundError:
                return
        fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def begin(self):
        # A peer may commit even if the answer never reaches this process.
        self.write(math.inf)
        self.current = math.inf

    def confirmed(self, seconds):
        self.current = elapsed() + seconds
        self.write(max(self.prior, self.current))

    def finish(self, removed):
        # A timed-out positive request may have raced a withdrawal over
        # a replacement association. Its grant was never established.
        if not removed or math.isinf(self.current):
            self.prior = max(self.prior, self.current)
        self.current = 0
        if not self.expire_prior():
            self.write(self.prior)

    def expire_prior(self):
        if self.prior and elapsed() >= self.prior:
            self.write(self.current)
            self.prior = 0
            log('previously granted registration lifetime elapsed')
            return True
        return False


def on_lte():
    return I_.packet_lte(STATE)


def ims_session():
    """Return all advertised proxies and our global address, or None before both are available."""
    import ipaddress
    try:
        with open(ALIAS) as alias, open(IF_INET6) as ifaddrs:
            peers = tuple(I_.advertised_proxies(alias.read()))
            lines = ifaddrs.readlines()
        for line in lines:
            f = line.split()
            if len(f) >= 6 and f[5] == I_.DEV and f[3] == '00' and peers:
                a = f[0]
                return peers, str(ipaddress.IPv6Address(':'.join(a[i:i + 4] for i in range(0, 32, 4))))
    except (OSError, ValueError):
        pass
    return None


def refresh_delay(life):
    if life <= 0:
        raise ValueError('registration expired')
    return min(life / 2, max(60, life - 600))


def elapsed():
    return time.clock_gettime(time.CLOCK_BOOTTIME)  # includes suspend, unaffected by wall-clock adjustments


def body_of(text):
    return text.split('\r\n\r\n', 1)[1] if '\r\n\r\n' in text else ''


def _outgoing_headers(message):
    """Expand RFC 3261 short names in a received dialog header, never in SDP."""
    names = {'i': 'Call-ID', 'f': 'From', 't': 'To', 'v': 'Via', 'm': 'Contact'}
    head, separator, body = message.partition('\r\n\r\n')
    def field(m):
        key = m[1]
        return '\r\n' + names.get(key.lower(), key) + ':'
    fixed = re.sub(r'\r\n([iftvm]|Call-ID|From|To|Via|Contact|CSeq)[ \t]*:', field, head, flags=re.I)
    return fixed + separator + body if fixed != head else message


def _outgoing_bye(request, cid, local_tag, remote_tag):
    """Return no decision on a broken request. Only the established dialog can end."""
    if not re.fullmatch(r'BYE [^ \t\r\n]+ SIP/2\.0', request.partition('\r\n')[0]):
        return None
    try:
        _seq(request, 'BYE')
        remote, local = _tag(_one(request, 'From')), _tag(_one(request, 'To'))
        received_id = _one(request, 'Call-ID')
        vias = I_.headers(request, 'Via')
        if not vias or not all(vias):
            return None
        return bool(remote and local and received_id == cid and remote == remote_tag and local == local_tag)
    except ValueError:
        return None


def outgoing_command(value):
    """Keep the reply key local to the command, including a rejected collision."""
    token, sep, number = value.partition(' ')
    if sep and re.fullmatch(r'@[1-9][0-9]*', token):
        return number, lambda event: say('out ' + token[1:] + ' ' + event)
    return value, say


class Commands:
    """modemd's lines on stdin, read from the descriptor itself (a buffered readline could keep a second line out of
    select's sight)."""
    def __init__(self, fd=0):
        self.fd, self.buf, self.queue, self.closed = fd, b'', [], False

    def poll(self, timeout=0):
        if self.closed:
            return
        try:
            if not select.select([self.fd], [], [], timeout)[0]:
                return
            data = os.read(self.fd, 4096)
        except (OSError, ValueError):
            data = b''
        if not data:
            self.closed = True
            self.queue.append(('quit', ''))
            return
        self.buf += data
        while b'\n' in self.buf:
            line, self.buf = self.buf.split(b'\n', 1)
            w, _, rest = line.decode(errors='replace').strip().partition(' ')
            if w:
                self.queue.append((w, rest.strip()))

    def take(self, *words):
        """The first queued command of these words (removed), or None."""
        for i, (w, rest) in enumerate(self.queue):
            if w in words:
                del self.queue[i]
                return w, rest
        return None

    def drop(self, *words):
        self.queue = [c for c in self.queue if c[0] not in words]


def idle_observation(*args):
    try:
        log(*args)
    except (OSError, ValueError):
        pass


def report_mt_timing(invite, cancel, at_offer, at_cancel, sent, notified):
    """Only numeric durations. Emitted after the remote end has reached the UI pipe."""
    def value(ns):
        return str(ns // 1000000) if ns is not None and 0 <= ns < 60000000000 else 'unknown'
    def delay(message, called):
        timing = getattr(message, 'timing', None)
        if timing is None or called is None:
            return 'unknown', 'unknown'
        received, age = timing
        return value(age), value(called - received)
    try:
        rx_in, dispatch_in = delay(invite, at_offer)
        rx_end, dispatch_end = delay(cancel, at_cancel)
        ring = value(sent - at_offer) if sent is not None and at_offer is not None else 'unknown'
        ui = value(notified - sent) if notified is not None and sent is not None else 'unknown'
        idle_observation('MT timing ms', 'invite_rx', rx_in, 'invite_dispatch', dispatch_in,
                         'ring', ring, 'notify', ui, 'cancel_rx', rx_end, 'cancel_dispatch', dispatch_end)
    except Exception:
        pass


def mt_clock():
    try:
        return time.clock_gettime_ns(time.CLOCK_BOOTTIME)
    except (OSError, AttributeError, TypeError, ValueError, OverflowError):
        return None


def offer_age(message, received_wall):
    """Coarse Date comparison only. A peer clock is not a trusted timer."""
    dates = I_.headers(message, 'Date')
    if not dates:
        return 'absent'
    if len(dates) != 1 or not re.fullmatch(
            r'[A-Za-z]{3}, [0-9]{2} [A-Za-z]{3} [0-9]{4} [0-9:]{8} GMT', dates[0]):
        return 'invalid'
    try:
        from email.utils import parsedate_to_datetime
        age = received_wall - parsedate_to_datetime(dates[0]).timestamp()
        return ('future' if age < -2 else 'lt3' if age < 3 else 'lt15' if age < 15 else
                'lt46' if age < 46 else 'older')
    except (ValueError, TypeError, OverflowError, OSError):
        return 'invalid'


def arrival(message):
    try:
        received, age = message.timing
        if type(received) is int and type(age) is int and 0 <= age <= received:
            return received - age
    except (AttributeError, TypeError, ValueError):
        pass
    return None


def report_offer(invite, wall, at_offer, st, reliable, preconditions):
    """Emit only intervals and categories after the dialog is finished."""
    def diff(end, start):
        if type(end) is int and type(start) is int and 0 <= end - start < 60000000000:
            return str((end - start) // 1000000)
        return 'unknown'

    try:
        start = arrival(invite)
        forwarded = any(I_.header(invite, k) for k in ('History-Info', 'Diversion'))
        idle_observation('MT offer ms trying', diff(st.get('trying_boot'), at_offer),
                         'prepare', diff(st.get('prepared_boot'), st.get('prepare_boot')),
                         'rx_to_ring', diff(st.get('ring_boot'), start),
                         'rx_to_cancel', diff(st.get('cancel_arrival'), start),
                         'reliable', int(reliable), 'preconditions', int(preconditions),
                         'history', int(forwarded), 'date', offer_age(invite, wall))
    except Exception:
        pass


class RegistrationWake:
    """One absolute, nonrepeating IMS deadline. No direct writes to the shared RTC."""
    CLOCK = 9  # Linux UAPI CLOCK_BOOTTIME_ALARM, including on arm64.
    ABSOLUTE = 1  # TFD_TIMER_ABSTIME

    POWERD = '/run/t2-powerd.sock'
    waiting_for_radio = False

    def __init__(self):
        self.lease = None
        self.fd = None
        self.due = None
        self.set_ns = None
        try:
            if sys.platform != 'linux':
                raise OSError()
            flags = os.O_CLOEXEC | os.O_NONBLOCK
            if hasattr(os, 'timerfd_create') and hasattr(os, 'timerfd_settime_ns'):
                self.set_ns = os.timerfd_settime_ns
                self.fd = os.timerfd_create(self.CLOCK, flags=flags)
            else:
                self._older_python(flags)
            if not 0 <= self.fd < 1024:
                raise ValueError()
        except (ImportError, OSError, AttributeError, ValueError, OverflowError):
            self.close()
            idle_observation('IMS wake timer unavailable')

    def _older_python(self, flags):
        # LP64 Linux: timespec has two signed long fields in both structures.
        import ctypes as ct
        if ct.sizeof(ct.c_long) != 8:
            raise OSError()
        spec = ct.c_long * 4
        libc = ct.CDLL(None)
        create = libc.timerfd_create
        create.argtypes, create.restype = (ct.c_int, ct.c_int), ct.c_int
        setter = libc.timerfd_settime
        setter.argtypes = (ct.c_int, ct.c_int, ct.POINTER(spec), ct.c_void_p)
        setter.restype = ct.c_int
        def set_ns(fd, *, flags, initial):
            seconds, nanos = divmod(initial, 10**9)
            value = spec(0, 0, seconds, nanos)
            if setter(fd, flags, ct.byref(value), None):
                raise OSError()
        fd = create(self.CLOCK, flags)
        if fd < 0:
            raise OSError()
        self.fd, self.set_ns = fd, set_ns

    def plan(self, when):
        if self.fd is None or when == self.due:
            return
        try:
            ns = 0 if when is None else math.ceil(when * 10**9)
            if not 0 <= ns < 2**63:
                raise ValueError()
            self.set_ns(self.fd, flags=self.ABSOLUTE, initial=ns)
            self.due = when
            if when is not None:
                idle_observation('IMS wake timer set')
        except (OSError, ValueError, OverflowError):
            self.close()
            idle_observation('IMS wake timer unavailable')

    def consume(self):
        try:
            data = os.read(self.fd, 8)
            if len(data) != 8 or int.from_bytes(data, sys.byteorder) != 1:
                raise OSError()
        except BlockingIOError:
            return
        except OSError:
            self.close()
            idle_observation('IMS wake timer unavailable')
            return
        self.due = None
        idle_observation('IMS wake timer elapsed')

    def power_request(self, command):
        # t2-powerd owns the display and RTC. The timed lease expires there
        # even if this process crashes or its control connection disappears.
        import socket
        attempted = False
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as ctrl:
                ctrl.settimeout(.025)
                ctrl.connect(self.POWERD)
                attempted = True
                ctrl.sendall(command.encode('ascii') + b'\n')
                reply = b''
                deadline = elapsed() + .025
                while len(reply) < 3:
                    remain = deadline - elapsed()
                    if remain <= 0:
                        return None
                    ctrl.settimeout(remain)
                    part = ctrl.recv(3 - len(reply))
                    if not part:
                        return None
                    reply += part
                return True if reply == b'ok\n' else False if reply == b'err' else None
        except OSError:
            return None if attempted else False

    def hold(self, *, for_radio=False):
        # One bounded wait for LTE on the original IMS session. When the
        # transaction starts, renew that same lease once for the exchange.
        if self.waiting_for_radio == for_radio and (for_radio or self.lease):
            return
        self.waiting_for_radio = for_radio
        name = self.lease or 'a22x-ims-%016x' % random.getrandbits(64)
        accepted = self.power_request('block ' + name + ' 45 IMS')
        # A lost acknowledgement can still leave a timed block at the broker.
        if accepted is not False:
            self.lease = name
        if not accepted:
            idle_observation('IMS wake lease unavailable')

    def release(self):
        self.waiting_for_radio = False
        if self.lease:
            name, self.lease = self.lease, None
            if not self.power_request('unblock ' + name):
                idle_observation('IMS wake lease expiry pending')

    def close(self):
        self.release()
        fd, self.fd, self.due = self.fd, None, None
        if fd is not None:
            try:
                os.close(fd)
            except OSError:
                pass


# D14. This section is assembled into a22x_ims.py, beside its single reader.
# The controlling process must first negotiate the additional command set.
import ipaddress as _ip
from types import SimpleNamespace as _Record


def _one(message, name, optional=False):
    values = I_.headers(message, name)
    if not values and optional:
        return ''
    if len(values) != 1 or not values[0] or re.search(r'[\r\n\x00]', values[0]):
        raise ValueError('missing or ambiguous SIP header')
    return values[0]


def _tag(address):
    # A URI parameter or quoted display name is not a dialog tag.
    tail = address.rpartition('>')[2]
    items = [x.partition('=')[2].strip() for x in _unquoted_parts(tail, ';')
             if x.partition('=')[0].strip().lower() == 'tag']
    if not items:
        return ''
    if len(items) != 1 or not re.fullmatch(r"[a-zA-Z0-9!%*+.~_\x60'\-]{1,256}", items[0]):
        raise ValueError('invalid tag')
    return items[0]


def _target(message, optional=False):
    value = _one(message, 'Contact', optional)
    if not value:
        return None
    address = re.fullmatch(r'(?:[^<>,]*<(?P<angle>sip:[^<>\s]+)>[ \t]*(?:;[^<>,]*)?|(?P<plain>sip:[^<>,;\s]+))',
                           value, re.I)
    if not address:
        raise ValueError('unsupported contact')
    return address['angle'] or address['plain']


def _routes(message, incoming):
    route = []
    for value in I_.headers(message, 'Record-Route'):
        entries = list(_unquoted_parts(value, ','))
        if not entries:
            raise ValueError('unusable route')
        for address in entries:
            if not (re.fullmatch(r'[^<>]*<sip:[^<>\s]+>(?:;[^<>\s]+)?', address, re.I)
                    and re.search(r';lr(?:[;>]|=)', address, re.I)):
                raise ValueError('only loose IMS routing supported')
            route.append(address)
    return route if incoming else list(reversed(route))


def _seq(message, method):
    m = re.fullmatch(r'([0-9]{1,10})[ \t]+' + re.escape(method), _one(message, 'CSeq'))
    if not m or int(m[1]) >= 2**31:
        raise ValueError('invalid CSeq')
    return int(m[1])


def _via_branch(message):
    via = next(_unquoted_parts(I_.header(message, 'Via'), ','), '')
    fields = [v.partition('=')[2] for v in _unquoted_parts(via, ';')
              if v.partition('=')[0].lower() == 'branch']
    if len(fields) != 1 or not re.fullmatch(r"z9hG4bK[a-zA-Z0-9!%*+.~_\x60'\-]+", fields[0]):
        raise ValueError('missing transaction branch')
    return fields[0]


def _remote_id(invite):
    dest = invite.split(' ', 2)[1]
    called = I_.headers(invite, 'P-Called-Party-ID')
    if not called:
        return dest
    if len(called) == 1:
        m = re.fullmatch(r'(?:(?:"(?:\\.|[^"\\])*"|[\w .-]+)?\s*<([^<>\s,]+)>|([^<>\s,]+))', called[0])
        if m:
            return m[1] or m[2]
    return ''


def _display_number(invite):
    if any(v.strip().lower() in ('id', 'user', 'header') for field in I_.headers(invite, 'Privacy')
           for v in field.split(';')):
        return ''
    value = I_.header(invite, 'P-Asserted-Identity') or I_.header(invite, 'From')
    m = re.search(r'(?:^|<)(?:tel:|sip:)(\+?[0-9]{1,32})(?=[@;>]|$)', value, re.I)
    return m[1] if m else ''


def _sdp_body(message):
    if _one(message, 'Content-Type').partition(';')[0].strip().lower() != 'application/sdp':
        raise ValueError('unsupported content type')
    return body_of(message)


class _Audio:
    """One IPv6 AMR media stream, without a second channel or media transport."""
    directions = {'sendrecv', 'sendonly', 'recvonly', 'inactive'}

    def __init__(self, body):
        if not body.isascii() or '\x00' in body or len(body) > 32768:
            raise ValueError('unsupported SDP')
        lines = body.splitlines()
        if not lines or lines[0] != 'v=0' or sum(x.startswith('m=') for x in lines) != 1:
            raise ValueError('one audio stream required')
        origins = [x.split() for x in lines if x.startswith('o=')]
        if len(origins) != 1 or len(origins[0]) != 6 or not all(
                re.fullmatch(r'[0-9]{1,20}', part) for part in origins[0][1:3]):
            raise ValueError('invalid session origin')
        self.origin = origins[0]
        if any(int(field) >= 2**64 for field in self.origin[1:3]):
            raise ValueError('unsupported origin')
        self.version = int(self.origin[2])
        self.identity = tuple(self.origin[:2] + self.origin[3:])
        if sum(x.startswith('c=') for x in lines) != 1:
            raise ValueError('ambiguous address')
        endpoint = co.sdp_remote('\r\n\r\n' + body)
        if not endpoint:
            raise ValueError('invalid audio endpoint')
        addr = _ip.IPv6Address(endpoint[0])
        if addr.is_unspecified or addr.is_multicast or addr.is_loopback or addr.ipv4_mapped:
            raise ValueError('unsupported audio endpoint')
        self.endpoint = (str(addr), endpoint[1])
        self.body = body
        modes = [x[2:] for x in lines if x[2:] in self.directions and x.startswith('a=')]
        if len(modes) > 1:
            raise ValueError('ambiguous direction')
        self.mode = modes[0] if modes else 'sendrecv'
        media = next(line for line in lines if line.startswith('m='))
        if not re.fullmatch(r'm=audio [1-9][0-9]{0,4} RTP/AVP(?: [0-9]{1,3})+', media):
            raise ValueError('unsupported audio line')
        pts, maps, pt = co.audio_codec(body)
        if media.split()[3:] != pts:
            raise ValueError('invalid audio format list')
        self.codec = pt, maps[pt].upper().removesuffix('/1')
        self.mappings = {p: maps[p].upper().removesuffix('/1') for p in pts if p in maps}
        if (len(pts) != len(self.mappings)
                or len([x for x in lines if x.startswith('a=rtpmap:')]) != len(self.mappings)
                or any(x.startswith(('a=crypto:', 'a=fingerprint:', 'a=ice-', 'a=candidate:',
                                     'a=rtcp-mux', 'a=rtcp:', 'a=group:BUNDLE')) for x in lines)):
            raise ValueError('unsupported media negotiation')

    def describe(self, direction, version):
        if direction not in self.directions or not self.version < version <= 2**64 - 1:
            raise ValueError('invalid SDP update')
        lines = []
        for line in self.body.splitlines():
            if line.startswith('o='):
                line = ' '.join(self.origin[:2] + [str(version)] + self.origin[3:])
            if not (line.startswith('a=') and line[2:] in self.directions):
                lines.append(line)
        return '\r\n'.join(lines + ['a=' + direction, ''])

    def offered(self, answer):
        return all(self.mappings.get(pt) == codec for pt, codec in answer.mappings.items())

    def precedes(self, other):
        return (self.identity == other.identity and
                (self.version < other.version or self.version == other.version and self.body == other.body))


class _BriefSession(ValueError):
    """The offered session interval is shorter than the supported minimum."""


def _lifetime(message):
    raw = _one(message, 'Session-Expires', optional=True)
    if not raw:
        return None
    m = re.fullmatch(r'([0-9]{1,8})(?:\s*;\s*refresher=(uac|uas))?', raw, re.I)
    if not m:
        raise ValueError('unsupported session timer')
    if int(m[1]) < 90:
        raise _BriefSession()
    return int(m[1]), (m[2] or 'uac').lower()


class _Leg:
    """Per-dialog direction, sequence numbers and media. No registration state."""
    def __init__(self, incoming, invite, answer, number, identity, local_sdp, remote_sdp, *,
                 cseq=0, tag=None, ack=None, local_routes=None):
        self.incoming, self.invite, self.number, self.identity = incoming, invite, number, identity
        self.key = None
        self.cid = _one(invite, 'Call-ID')
        self.invite_seq = _seq(invite, 'INVITE')
        self.remote_seq = self.invite_seq if incoming else -1
        self.cseq = cseq
        self.local = (_one(invite, 'To') + ';tag=' + tag if incoming else _one(invite, 'From'))
        self.peer = _one(invite, 'From') if incoming else _one(answer, 'To')
        self.to_tag = _tag(self.local)
        self.from_tag = _tag(self.peer)
        if not self.to_tag or not self.from_tag or incoming and _tag(_one(invite, 'To')):
            raise ValueError('missing dialog tags')
        self.target = _target(invite if incoming else answer)
        self.routes = _routes(invite if incoming else answer, incoming) or list(local_routes or ())
        self.sdp = _Audio(local_sdp)
        self.peer_sdp = _Audio(remote_sdp)
        # An MT dialog can originate its own re-INVITE later. Media then
        # follows the new SDP answer, independently of the initial direction.
        self.negotiated = self.sdp if incoming else self.peer_sdp
        self.version = self.sdp.version
        if not (self.peer_sdp.offered(self.sdp) if incoming else self.sdp.offered(self.peer_sdp)):
            raise ValueError('incompatible audio')
        if self.sdp.mode != 'sendrecv' or self.peer_sdp.mode != 'sendrecv':
            raise ValueError('non-duplex primary')
        self.state = 'active' if answer else 'waiting'
        self.ack = ack
        self.answer = answer
        self.expires = self.renew = self.refresh = None
        self.se = None
        self.rseq = self.repeat = None
        self.prack = False
        self.pending_resume = False
        self.manual_hold = False
        self.awaiting_ack = None
        self.local_stop = False
        if answer:
            self.timer(answer, not incoming)

    def timer(self, message, sent_request):
        info = _lifetime(message)
        if not info:
            # RFC 4028 section 7.2. A peer can omit the timer on renewal.
            # Continue refreshing our requested interval as UAC.
            if self.se is None or not sent_request:
                return
            info = self.se, 'uac'
        self.se, refresher = info
        self.renew = (refresher == 'uac') == sent_request
        self.refresh = elapsed() + self.se / 2 if self.renew else None
        self.expires = elapsed() + self.se

    def timing(self, sent_request):
        if self.se is None:
            return 'Supported: timer\r\n'
        role = 'uac' if self.renew == sent_request else 'uas'
        return f'Supported: timer\r\nSession-Expires: {self.se};refresher={role}\r\n'

    def matches(self, message, response):
        local = _tag(_one(message, 'From' if response else 'To'))
        remote = _tag(_one(message, 'To' if response else 'From'))
        return _one(message, 'Call-ID') == self.cid and local == self.to_tag and remote == self.from_tag

    def request(self, ims, method, *, sdp='', ref=None, success=False):
        if ref is None:
            self.cseq += 1
            if self.cseq >= 2**31:
                raise ValueError('CSeq exhausted')
            n = self.cseq
        else:
            n = _seq(ref, 'INVITE')
        same = ref is not None and not success
        uri = ref.split(' ', 2)[1] if same else self.target
        via = (I_.header(ref, 'Via') if same else
               'SIP/2.0/UDP [%s]:%d;branch=z9hG4bK%x;rport' % (ims.me, ims.pc, random.getrandbits(64)))
        route = ''.join('Route: %s\r\n' % row for row in self.routes)
        extra = ''
        if method in ('INVITE', 'UPDATE'):
            extra = 'Contact: %s\r\n' % ims.contact() + self.timing(True)
        if method == 'INVITE':
            extra += 'Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS\r\n'
        if sdp:
            extra += 'Content-Type: application/sdp\r\n'
        if same:
            security = _one(ref, 'Security-Verify')
        else:
            security = ims.server
            extra += 'Proxy-Require: sec-agree\r\nRequire: sec-agree\r\n'
        return (f'{method} {uri} SIP/2.0\r\nVia: {via}\r\nMax-Forwards: 70\r\n{route}'
                f'From: {self.local}\r\nTo: {self.peer}\r\nCall-ID: {self.cid}\r\nCSeq: {n} {method}\r\n'
                f'Security-Verify: {security}\r\n{extra}Content-Length: {len(sdp.encode())}\r\n\r\n{sdp}')

    def new_sdp(self, direction):
        self.version += 1
        return _Audio(self.sdp.describe(direction, self.version))


class _MediaUncertain(RuntimeError):
    """The modem has not confirmed release. Do not send new call media."""


class _MultiVoice:
    """One reader, one modem media owner and at most two confirmed or early dialogs.

    No synchronous request() calls here. The underlying Ims client handles
    registration responses and event subscriptions ahead of this dispatcher.
    """
    t1 = 0.5
    lifetime = 32.0

    def __init__(self, service, first):
        self.service = service
        self.ims = service.ims
        self.legs = {}
        self.playing = first
        self.change = self.retry = self.choice = None
        self.finished = False
        self.replies = {}
        self.acks = {}
        self.ended_offers = {}
        self.refreshes = {}
        self.byes = {}
        self.add(first)
        if first.incoming:
            self.remember(first.invite, first.answer)

    def add(self, leg):
        self.service.multi_serial += 1
        used = {leg.key.split('-')[0] for leg in self.legs.values()}
        slot = next(slot for slot in ('1', '2') if slot not in used)
        leg.key = '%s-%d' % (slot, self.service.multi_serial)
        self.legs[leg.key] = leg

    def alive(self, leg):
        return leg is not None and self.legs.get(leg.key) is leg

    def remaining(self, state):
        return next((leg for leg in self.legs.values() if leg.state == state), None)

    def event(self, leg, state, detail=''):
        # The number is used only on the private control pipe. It is never logged.
        say(('multi %s %s %s' % (leg.key, state, detail)).rstrip())

    def deadline(self, packet, kind):
        return _Record(packet=packet, start=elapsed(), next=elapsed()+self.t1, gap=self.t1,
                       kind=kind)

    def cache(self, registry, key, item):
        if len(registry) >= 48 and key not in registry:
            del registry[next(iter(registry))]
        registry[key] = (elapsed() + self.lifetime, item)

    @staticmethod
    def reply_key(request):
        return (I_.transaction_key(request), request.partition('\r\n')[0],
                I_.header(request, 'From'), I_.header(request, 'To'))

    def remember(self, request, response):
        self.cache(self.replies, self.reply_key(request), (request, response))

    def answer(self, request, code, text, extra='', body='', tag=None):
        try:
            response = self.service.reply(request, code, text, extra, body, tag)
        except (OSError, RuntimeError):
            idle_observation('IMS additional dialog reply unavailable')
            return None
        if code >= 180:
            self.remember(request, response)
        return response

    def replay(self, response):
        try:
            self.ims.answer(response)
            return True
        except (OSError, RuntimeError):
            return False

    def send(self, packet):
        try:
            self.ims.send(packet)
            return True
        except (RuntimeError, ValueError, OSError):
            return False

    def release(self):
        if self.playing is None:
            return
        self.playing = None
        try:
            co.media_stop(strict=True)
        except (co.MediaRefused, OSError, RuntimeError):
            raise _MediaUncertain('unconfirmed stop') from None

    def acquire(self, leg):
        if self.playing is not None or not self.alive(leg):
            raise _MediaUncertain('media ownership conflict')
        self.playing = leg
        try:
            # 1606 and 1612 are the same local setup for MO and MT on D13.
            co.incoming_prepare(self.ims, strict=True)
            co.media_start(self.ims, *leg.peer_sdp.endpoint, body=leg.negotiated.body,
                           incoming=leg.incoming, strict=True)
            co.call_list(leg.number, 1, incoming=leg.incoming)
            return True
        except (OSError, RuntimeError, ValueError):
            self.release()
            return False

    def bye(self, leg):
        request = leg.request(self.ims, 'BYE')
        self.send(request)
        self.byes[leg.cid] = self.deadline(request, 'bye')

    def interrupt(self, tx):
        # A concurrent local or remote hangup can remove the holder while
        # the controller still owns a pending action on the other dialog.
        if not tx.aborted and tx.kind == 'hold' and self.alive(tx.target):
            self.event(tx.target, 'failed', 'interrupted')
        tx.aborted = True

    def leave(self, leg, cause, *, notify_peer=False, recover=True):
        if not self.alive(leg):
            return
        if notify_peer and leg.state != 'waiting':
            self.bye(leg)
        if self.playing is leg:
            self.release()
        self.refreshes.pop(leg.cid, None)
        if self.retry and (self.retry.leg is leg or
                           self.retry.kind == 'hold' and self.retry.target is leg):
            self.interrupt(self.retry)
            self.retry = None
        if self.choice and self.choice[0] is leg:
            self.choice = None
        if self.change and self.change.leg is leg:
            # A final response crossed a BYE. It may still require an ACK.
            self.interrupt(self.change)
            self.cache(self.ended_offers, self.change.packet, self.change)
            self.change = None
        del self.legs[leg.key]
        self.event(leg, 'ended', cause)
        if not recover or self.finished:
            return
        if self.playing is None and self.change is None:
            self.recover()

    def recover(self):
        if self.playing or self.change or self.retry or self.finished:
            return
        held = self.remaining('held')
        if (held and len(self.legs) == 1 and not held.local_stop and not held.manual_hold and
                not self.service.dialog_rejected(held.identity)):
            if held.awaiting_ack is not None or held.cid in self.refreshes:
                held.pending_resume = True
            else:
                self.offer(held, 'resume')

    def reject(self, leg, code, text, cause):
        if self.alive(leg):
            self.answer(leg.invite, code, text, tag=leg.to_tag)
            self.leave(leg, cause)

    def cancelled(self, leg):
        poll = getattr(type(self.ims), 'queued_cancel', None)
        if poll:
            message = poll(self.ims, leg.invite)
            if message:
                self.inbound(message)
        return not self.alive(leg)

    def offer(self, leg, action, target=None, again=False):
        if (self.change or self.retry or not self.alive(leg) or leg.awaiting_ack is not None
                or leg.cid in self.refreshes or self.finished or leg.local_stop):
            return False
        if (action == 'hold') != (leg is self.playing):
            return False
        leg.pending_resume = False
        try:
            proposal = leg.new_sdp('sendonly' if action == 'hold' else 'sendrecv')
            request = leg.request(self.ims, 'INVITE', sdp=proposal.body)
        except ValueError:
            self.event(target if action == 'hold' and self.alive(target) else leg, 'failed', 'offer')
            if action == 'resume' and self.alive(target) and target.state == 'held':
                self.offer(target, 'resume')
            return True
        self.change = self.deadline(request, action)
        self.change.leg = leg
        self.change.target = target
        self.change.again = again
        self.change.sdp = proposal
        self.change.aborted = False
        self.change.provisional = False
        if not self.send(request):
            self.refused(503)
        return True

    def command(self, value):
        action, _, key = value.partition(' ')
        leg = self.legs.get(key)
        if not leg or action not in ('accept', 'replace', 'drop', 'hold'):
            return
        if action == 'drop':
            if leg.state == 'waiting':
                self.reject(leg, 486, 'Busy Here', 'busy')
            elif leg.awaiting_ack is not None or (self.change and self.change.leg is leg):
                # MT 2xx must be acknowledged or time out before sending BYE.
                leg.local_stop = True
                if self.playing is leg:
                    self.release()
            else:
                self.leave(leg, 'local', notify_peer=True)
            return
        if self.choice or self.change or self.retry or self.service.binding_loss or self.finished:
            self.event(leg, 'failed', 'pending')
            return
        if action == 'hold':
            if leg.state == 'held':
                self.event(leg, 'held', 'manual' if leg.manual_hold else '')
            elif (len(self.legs) != 1 or leg.state != 'active' or self.playing is not leg
                  or leg.awaiting_ack is not None or leg.cid in self.refreshes or leg.local_stop):
                self.event(leg, 'failed', 'pending')
            else:
                self.offer(leg, 'hold')
            return
        if leg.state not in ('held', 'waiting') or leg.local_stop:
            self.event(leg, 'failed', 'state')
            return
        current = self.playing
        if current and (current.awaiting_ack or current.local_stop):
            self.event(leg, 'failed', 'pending')
            return
        if leg.awaiting_ack is not None or leg.cid in self.refreshes:
            self.event(leg, 'failed', 'pending')
            return
        if leg.state == 'waiting':
            if self.cancelled(leg):
                return
            if leg.rseq and not leg.prack:
                self.choice = (leg, action)
                return
        if action == 'replace' and current:
            self.leave(current, 'local', notify_peer=True, recover=False)
            current = None
        if current:
            if current.cid in self.refreshes:
                self.event(leg, 'failed', 'session-refresh')
                return
            self.offer(current, 'hold', leg)
        else:
            self.connect(leg)

    def connect(self, leg, previous=None):
        if not self.alive(leg):
            self.recover()
            return
        if leg.state == 'held':
            if not self.offer(leg, 'resume', previous) and not self.change:
                self.event(leg, 'failed', 'pending')
            return
        if leg.state != 'waiting' or self.playing:
            self.event(leg, 'failed', 'state')
            return
        if self.cancelled(leg):
            return
        if self.service.binding_loss or elapsed() >= leg.expires:
            self.reject(leg, 480, 'Temporarily Unavailable', 'unavailable')
            return
        if not self.acquire(leg):
            self.reject(leg, 480, 'Temporarily Unavailable', 'failed-media')
            return
        if self.cancelled(leg):
            return
        if self.service.binding_loss or elapsed() >= leg.expires:
            self.reject(leg, 480, 'Temporarily Unavailable', 'unavailable')
            return
        extra = ('Contact: %s\r\nAllow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS\r\n'
                 % self.ims.contact()) + leg.timing(False)
        reply = self.answer(leg.invite, 200, 'OK', extra, leg.sdp.body, leg.to_tag)
        if not reply:
            self.leave(leg, 'failed-transport')
            return
        leg.state = 'answering'
        leg.answer = reply
        leg.awaiting_ack = leg.invite_seq
        leg.repeat = self.deadline(reply, 'ok')
        leg.expires = None
        leg.timer(reply, False)

    def refused(self, code):
        tx, self.change = self.change, None
        leg = tx.leg
        if not self.alive(leg):
            self.recover()
            return
        if leg.local_stop:
            self.interrupt(tx)
            self.leave(leg, 'local', notify_peer=True)
            return
        if code in (408, 481):
            self.interrupt(tx)
            self.leave(leg, 'failed-dialog', notify_peer=(code == 408))
            return
        desired = tx.kind == 'resume' or tx.target is None or self.alive(tx.target)
        if code == 491 and not tx.again and desired:
            # Call-ID owner uses the longer window (RFC 3261 14.1).
            self.retry = tx
            tx.next = elapsed() + (random.randint(0, 200) if leg.incoming else random.randint(210, 400)) / 100
            return
        if tx.kind == 'hold':
            if tx.target is None:
                self.event(leg, 'failed', 'hold')
            elif self.alive(tx.target):
                self.event(tx.target, 'failed', 'hold')
            return
        self.event(leg, 'failed', 'resume')
        if self.alive(tx.target) and tx.target.state == 'held':
            self.offer(tx.target, 'resume')

    def committed(self, response, contact_ok):
        tx, self.change = self.change, None
        leg = tx.leg
        if not self.alive(leg):
            self.recover()
            return
        if leg.local_stop:
            self.interrupt(tx)
            self.leave(leg, 'local', notify_peer=True)
            return
        try:
            peer = _Audio(_sdp_body(response))
            allowed = ('recvonly', 'inactive') if tx.kind == 'hold' else ('sendrecv',)
            if (not contact_ok or peer.mode not in allowed or not tx.sdp.offered(peer)
                    or not leg.peer_sdp.precedes(peer)):
                raise ValueError('unsupported negotiation')
            leg.timer(response, True)
        except (ValueError, StopIteration, IndexError):
            # A 2xx has changed the remote state. Do not start the second call.
            # Reconcile a possible hold using a fresh offer on the original dialog.
            if tx.kind == 'hold':
                self.release()
                leg.state = 'held'
                self.event(leg, 'held')
                if self.alive(tx.target):
                    self.event(tx.target, 'failed', 'answer')
                self.offer(leg, 'resume')
            else:
                self.leave(leg, 'failed-answer', notify_peer=True)
            return
        leg.sdp, leg.peer_sdp, leg.negotiated = tx.sdp, peer, peer
        if tx.kind == 'hold':
            self.release()
            leg.state = 'held'
            leg.manual_hold = tx.target is None
            self.event(leg, 'held', 'manual' if leg.manual_hold else '')
            if self.alive(tx.target):
                self.connect(tx.target, leg)
            else:
                self.recover()
        elif self.acquire(leg):
            leg.state = 'active'
            leg.manual_hold = False
            self.event(leg, 'active')
        else:
            self.leave(leg, 'failed-media', notify_peer=True)

    def response(self, message):
        status = I_.status(message)
        if status >= 200:
            for request, (until, ack) in tuple(self.acks.items()):
                if (elapsed() < until and I_.matches_response(request, message)
                        and _tag(_one(request, 'To')) == _tag(_one(message, 'To'))
                        and _tag(_one(request, 'From')) == _tag(_one(message, 'From'))
                        and (200 <= status < 300) == (I_.header(request, 'Via') != I_.header(ack, 'Via'))):
                    self.send(ack)
                    return
            for packet, (until, old) in tuple(self.ended_offers.items()):
                if (elapsed() < until and I_.matches_response(packet, message)
                        and old.leg.matches(message, True)):
                    self.ended_offers.pop(packet)
                    self.ack_change(old, message, status < 300)
                    return
        cid = _one(message, 'Call-ID')
        if cid in self.byes and I_.matches_response(self.byes[cid].packet, message):
            self.byes.pop(cid)
            return
        leg = next((leg for leg in self.legs.values() if leg.cid == cid), None)
        tx = self.change
        if leg and leg.ack and status in range(200, 300) and I_.matches_response(leg.invite, message):
            if leg.matches(message, True):
                self.send(leg.ack)
            return
        if leg and cid in self.refreshes and I_.matches_response(self.refreshes[cid].packet, message):
            if not leg.matches(message, True):
                return
            self.refreshes.pop(cid)
            if 200 <= status < 300:
                leg.timer(message, True)
                contact = _target(message, optional=True)
                if contact:
                    leg.target = contact
            elif status in (408, 481):
                self.leave(leg, 'failed-dialog', notify_peer=(status == 408))
            return
        if not tx or tx.leg.cid != cid:
            return
        leg = tx.leg
        if status == 100 and _seq(message, 'INVITE') == leg.cseq and _via_branch(message) == _via_branch(tx.packet):
            tx.provisional = True
            return
        if not leg.matches(message, True) or _via_branch(message) != _via_branch(tx.packet):
            return
        if _seq(message, 'INVITE') != _seq(tx.packet, 'INVITE'):
            return
        if status < 200:
            tx.provisional = True
            return
        ok = 200 <= status < 300
        confirmed = self.ack_change(tx, message, ok)
        if ok:
            self.committed(message, confirmed)
        else:
            self.refused(status)

    def ack_change(self, tx, message, ok):
        leg = tx.leg
        contact_ok = False
        if ok:
            try:
                leg.target = _target(message)
                contact_ok = True
            except ValueError:
                pass
        ack = leg.request(self.ims, 'ACK', ref=tx.packet, success=ok)
        self.cache(self.acks, tx.packet, ack)
        sent = self.send(ack)
        return contact_ok and sent

    def waiting(self, invite):
        tag = 'a22x%x' % random.getrandbits(64)
        if _tag(_one(invite, 'To')):
            self.answer(invite, 481, 'Call/Transaction Does Not Exist')
            return
        if self.service.binding_loss or self.finished:
            self.answer(invite, 480, 'Temporarily Unavailable', tag=tag)
            return
        primary = self.remaining('active') or self.remaining('held')
        if (len(self.legs) != 1 or not primary or primary.local_stop or self.change or self.retry
                or primary.awaiting_ack is not None or primary.pending_resume):
            self.answer(invite, 486, 'Busy Here', tag=tag)
            return
        if not self.answer(invite, 100, 'Trying'):
            return
        try:
            lifetime = getattr(getattr(self.ims, 'voice_policy', None), 'ringing', RING_MAX)
            max_wait = _one(invite, 'Expires', optional=True)
            if max_wait:
                if not re.fullmatch(r'[0-9]{1,10}', max_wait):
                    raise ValueError('invalid expiry')
                lifetime = min(lifetime, int(max_wait))
            if lifetime <= 0:
                self.answer(invite, 480, 'Temporarily Unavailable', tag=tag)
                return
            required = {x.strip().lower() for h in I_.headers(invite, 'Require') for x in h.split(',')}
            if 'precondition' in required:
                self.answer(invite, 580, 'Precondition Failure', tag=tag)
                return
            unknown = required - {'100rel', 'timer', 'sec-agree'}
            if unknown:
                if any(not re.fullmatch(r"[a-z0-9!%*+.~_\x60'\-]{1,100}", name) for name in unknown):
                    self.answer(invite, 400, 'Bad Request', tag=tag)
                    return
                self.answer(invite, 420, 'Bad Extension',
                            'Unsupported: %s\r\n' % ', '.join(sorted(unknown)), tag=tag)
                return
            peer = _Audio(_sdp_body(invite))
            if 'a=des:qos' in peer.body or peer.mode != 'sendrecv':
                self.answer(invite, 488, 'Not Acceptable Here', tag=tag)
                return
            _via_branch(invite)
            # Do not reuse the first dialog's origin version or advance its counter.
            session = _Record(me=self.ims.me, sdp_id=random.getrandbits(62), sdp_ver=1)
            local = vi.answer_sdp(session, peer.body, True)
            leg = _Leg(True, invite, None, _display_number(invite), _remote_id(invite),
                       local, peer.body, tag=tag)
            leg.timer(invite, False)
        except _BriefSession:
            self.answer(invite, 422, 'Session Interval Too Small', 'Min-SE: 90\r\n', tag=tag)
            return
        except (ValueError, StopIteration, IndexError, AttributeError):
            self.answer(invite, 488, 'Not Acceptable Here', tag=tag)
            return
        extra = ('Contact: %s\r\nAlert-Info: <urn:alert:service:call-waiting>\r\n'
                 % self.ims.contact())
        if '100rel' in required:
            leg.rseq = random.randint(1, 2**31 - 1)
            extra += f'Require: 100rel\r\nRSeq: {leg.rseq}\r\n'
        ringing = self.answer(invite, 180, 'Ringing', extra, tag=tag)
        if not ringing:
            return
        if leg.rseq:
            leg.repeat = self.deadline(ringing, 'ring')
        leg.expires = elapsed() + lifetime
        leg.refresh = None
        self.add(leg)
        self.event(leg, 'waiting', leg.number)

    def reconfirm(self, leg, request, method, seq):
        if leg.state == 'waiting' and method == 'INVITE':
            self.answer(request, 500, 'Server Internal Error', 'Retry-After: %d\r\n' % random.randint(0, 10))
            return
        if self.change and self.change.leg is leg or leg.awaiting_ack is not None:
            self.answer(request, 491, 'Request Pending')
            return
        if leg.state not in ('active', 'held'):
            self.answer(request, 488, 'Not Acceptable Here')
            return
        try:
            offer = body_of(request)
            new_target = _target(request, optional=True)
            se = _lifetime(request)
            response = ''
            local = leg.sdp
            peer = leg.peer_sdp
            if offer:
                peer = _Audio(_sdp_body(request))
                if (not leg.peer_sdp.precedes(peer) or peer.codec != leg.peer_sdp.codec
                        or peer.endpoint != leg.peer_sdp.endpoint or not peer.offered(leg.sdp)):
                    raise ValueError('media change unsupported')
                # Only renegotiate an unchanged duplex stream or a locally held
                # stream. Never resume somebody else's held media implicitly.
                if leg.state == 'held':
                    direction = 'sendonly' if peer.mode in ('sendrecv', 'recvonly') else 'inactive'
                elif peer.mode == 'sendrecv':
                    direction = 'sendrecv'
                else:
                    raise ValueError('unsupported remote direction')
                local = leg.new_sdp(direction)
                response = local.body
            elif method == 'INVITE':
                # No delayed offer for a channel already in use.
                raise ValueError('offerless re-INVITE')
        except _BriefSession:
            self.answer(request, 422, 'Session Interval Too Small', 'Min-SE: 90\r\n')
            return
        except (ValueError, StopIteration, IndexError):
            self.answer(request, 488, 'Not Acceptable Here')
            return
        extra = 'Contact: %s\r\n' % self.ims.contact()
        if se:
            extra += f'Supported: timer\r\nSession-Expires: {se[0]};refresher={se[1]}\r\n'
        reply = self.answer(request, 200, 'OK', extra, response)
        if not reply:
            return
        if new_target:
            leg.target = new_target
        if offer:
            leg.sdp, leg.peer_sdp, leg.negotiated = local, peer, local
        leg.timer(reply, False)
        if method == 'INVITE':
            leg.awaiting_ack = seq
            leg.repeat = self.deadline(reply, 'ok')

    def request(self, message):
        method = message.partition(' ')[0]
        if method not in ('INVITE', 'BYE', 'CANCEL', 'ACK', 'PRACK', 'UPDATE'):
            self.service.idle_request(message)
            return
        cid = _one(message, 'Call-ID')
        seq = _seq(message, method)
        cached = self.replies.get(self.reply_key(message))
        if cached and elapsed() < cached[0]:
            request, reply = cached[1]
            if message == request:
                self.replay(reply)
            return
        leg = next((leg for leg in self.legs.values() if leg.cid == cid), None)
        if not leg:
            if method == 'INVITE':
                self.waiting(message)
            elif method != 'ACK':
                self.answer(message, 481, 'Call/Transaction Does Not Exist')
            return
        if method == 'CANCEL':
            if (not leg.incoming or cancel_relation(leg.invite, message) != 'same'
                    or _one(leg.invite, 'From') != _one(message, 'From')
                    or _one(leg.invite, 'To') != _one(message, 'To')
                    or message.split(' ', 2)[1] != leg.invite.split(' ', 2)[1]):
                self.answer(message, 481, 'Call/Transaction Does Not Exist')
                return
            self.answer(message, 200, 'OK', tag=leg.to_tag)
            if leg.state == 'waiting':
                self.reject(leg, 487, 'Request Terminated', 'remote')
            return
        if not leg.matches(message, False):
            if method != 'ACK':
                self.answer(message, 481, 'Call/Transaction Does Not Exist')
            return
        if method == 'ACK':
            if leg.awaiting_ack != seq:
                return
            leg.awaiting_ack = leg.repeat = None
            if leg.local_stop:
                self.leave(leg, 'local', notify_peer=True)
            elif leg.state == 'answering':
                leg.state = 'active'
                self.event(leg, 'active')
            return
        if seq <= leg.remote_seq:
            self.answer(message, 500, 'Server Internal Error', 'Retry-After: %d\r\n' % random.randint(0, 10))
            return
        if method == 'PRACK':
            fields = _one(message, 'RAck').split()
            if (not leg.rseq or leg.prack or leg.state != 'waiting'
                    or fields != [str(leg.rseq), str(leg.invite_seq), 'INVITE']):
                self.answer(message, 481, 'Call/Transaction Does Not Exist')
                return
            if body_of(message):
                self.answer(message, 488, 'Not Acceptable Here')
                return
            if self.answer(message, 200, 'OK'):
                leg.prack, leg.repeat, leg.remote_seq = True, None, seq
                if self.choice and self.choice[0] is leg:
                    action, self.choice = self.choice[1], None
                    self.command(action + ' ' + leg.key)
            return
        leg.remote_seq = seq
        if method == 'BYE':
            self.answer(message, 200, 'OK')
            if leg.state == 'waiting':
                self.reject(leg, 487, 'Request Terminated', 'remote')
            else:
                self.leave(leg, 'remote')
            return
        self.reconfirm(leg, message, method, seq)

    def inbound(self, message):
        try:
            if I_.status(message):
                self.response(message)
            elif message:
                self.request(message)
        except (ValueError, IndexError, StopIteration):
            idle_observation('IMS additional dialog unsupported')
            if (not message.startswith(('SIP/2.0', 'ACK ')) and I_.header(message, 'Via')
                    and I_.header(message, 'Call-ID') and I_.header(message, 'CSeq')):
                self.answer(message, 400, 'Bad Request')

    def tick(self):
        now = elapsed()
        for table in (self.replies, self.acks, self.ended_offers):
            for key, (end, _) in tuple(table.items()):
                if now >= end:
                    del table[key]
        for leg in list(self.legs.values()):
            if not self.alive(leg):
                continue
            if self.service.dialog_rejected(leg.identity):
                if leg.state == 'waiting':
                    self.reject(leg, 480, 'Temporarily Unavailable', 'failed-registration')
                    continue
                elif leg.awaiting_ack is not None:
                    leg.local_stop = True
                    if self.playing is leg:
                        self.release()
                else:
                    self.leave(leg, 'failed-registration', notify_peer=True)
                    continue
            if leg.state == 'waiting' and self.service.binding_loss:
                self.reject(leg, 480, 'Temporarily Unavailable', 'failed-registration')
                continue
            if leg.expires is not None and now >= leg.expires:
                if leg.state == 'waiting':
                    self.reject(leg, 480, 'Temporarily Unavailable', 'unanswered')
                else:
                    self.leave(leg, 'failed-expired', notify_peer=True)
                continue
            if leg.repeat:
                resend = leg.repeat
                if now - resend.start >= self.lifetime:
                    if resend.kind == 'ring':
                        self.reject(leg, 504, 'Server Time-out', 'failed-no-prack')
                    else:
                        self.leave(leg, 'failed-no-ack', notify_peer=True)
                    continue
                if now >= resend.next:
                    if not self.replay(resend.packet):
                        if resend.kind == 'ring':
                            self.leave(leg, 'failed-transport')
                            continue
                        # A TCP stream may close after 200 while an ACK is
                        # already travelling over another valid association.
                    resend.gap = min(resend.gap * 2, 4)
                    resend.next = now + resend.gap
            if leg.pending_resume and leg.awaiting_ack is None and leg.cid not in self.refreshes:
                self.recover()
            if (not leg.local_stop and leg.refresh is not None and now >= leg.refresh
                    and not (self.change and self.change.leg is leg) and leg.awaiting_ack is None
                    and leg.cid not in self.refreshes):
                if leg.state in ('active', 'held'):
                    request = leg.request(self.ims, 'UPDATE')
                    self.send(request)
                    self.refreshes[leg.cid] = self.deadline(request, 'refresh')
                    leg.refresh = None
        for table in (self.byes, self.refreshes):
            for cid, tx in tuple(table.items()):
                if now - tx.start >= self.lifetime:
                    del table[cid]
                    if tx.kind == 'refresh':
                        leg = next((l for l in self.legs.values() if l.cid == cid), None)
                        if leg:
                            self.leave(leg, 'failed-dialog', notify_peer=True)
                elif now >= tx.next:
                    self.send(tx.packet)
                    tx.gap = min(tx.gap*2, 4)
                    tx.next = now + tx.gap
        tx = self.change
        if tx:
            if now - tx.start >= self.lifetime:
                self.refused(408)
            elif now >= tx.next and not (tx.provisional or tx.aborted):
                self.send(tx.packet)
                tx.gap *= 2
                tx.next = now + tx.gap
        retry = self.retry
        if retry and now >= retry.next:
            self.retry = None
            if (self.alive(retry.leg) and not retry.leg.local_stop
                    and (retry.kind == 'resume' or retry.target is None or self.alive(retry.target))):
                if not self.offer(retry.leg, retry.kind, retry.target, True):
                    if self.alive(retry.target):
                        self.event(retry.target, 'failed', 'pending')
                    elif self.alive(retry.leg):
                        self.event(retry.leg, 'failed', 'pending')

    def drop_all(self):
        """Stop speech immediately. Keep reading until a crossed 2xx is resolved."""
        self.finished = True
        self.retry = self.choice = None
        for leg in list(self.legs.values()):
            if leg.state == 'waiting':
                self.reject(leg, 480, 'Temporarily Unavailable', 'local')
            elif leg.awaiting_ack is not None or (self.change and self.change.leg is leg):
                leg.local_stop = True
                if self.playing is leg:
                    self.release()
            else:
                self.leave(leg, 'local', notify_peer=True, recover=False)

    def shutdown(self, cause, notify_peer):
        self.finished = True
        for leg in list(self.legs.values()):
            if notify_peer and leg.state == 'waiting':
                self.answer(leg.invite, 480, 'Temporarily Unavailable', tag=leg.to_tag)
            try:
                self.leave(leg, cause, notify_peer=notify_peer and not leg.awaiting_ack, recover=False)
            except _MediaUncertain:
                self.leave(leg, 'failed-media', recover=False)
        self.change = self.retry = self.choice = None

    def run(self):
        self.event(self.playing, 'active')
        try:
            while self.legs:
                self.service.check_session()
                self.tick()
                if not self.legs:
                    break
                cmd = self.service.cmds
                cmd.poll(0)
                ussi = getattr(self.service, 'ussi', None)
                if ussi:
                    ussi.control(in_call=True)
                c = cmd.take('quit', 'hangup', 'busy', 'multi', 'call', 'answer')
                if self.service.stopping or c and c[0] == 'quit':
                    self.shutdown('local', True)
                    raise Stop()
                if c:
                    if c[0] == 'multi':
                        if c[1] == 'drop-all':
                            self.drop_all()
                        else:
                            self.command(c[1])
                    elif c[0] == 'hangup' and len(self.legs) == 1:
                        # The legacy hangup may cross the first active event.
                        self.command('drop ' + next(iter(self.legs)))
                    elif c[0] == 'call':
                        _, report = outgoing_command(c[1])
                        report('fallback incoming-collision')
                if self.legs:
                    limit = 0 if c else .1
                    packet = ussi.read(self.ims, limit) if ussi else self.ims.receive(limit)
                    if packet:
                        self.inbound(packet)
        except SessionLost:
            self.shutdown('failed-session', False)
            raise
        except _MediaUncertain:
            self.shutdown('failed-media', True)
            idle_observation('IMS additional dialog media unavailable')
        finally:
            self.shutdown('failed-service', False)
            try:
                co.call_list('', None)
            finally:
                say('multi done')


# User-initiated supplementary services, TS 24.390 §§4.5.2, 4.5.4 and 5.1.3.
# No voice channel, independent registration, second reader or SMS command.
import base64
import secrets
from xml.etree import ElementTree as USSD_XML
from xml.sax.saxutils import escape as ussd_escape


USSI_CONTENT = 'application/vnd.3gpp.ussd+xml'
USSI_INFO = 'g.3gpp.ussd'
USSI_ACCEPT = 'Accept: application/sdp, multipart/mixed, ' + USSI_CONTENT + '\r\n'
USSI_ALLOW = 'Allow: INVITE,ACK,CANCEL,BYE,INFO,OPTIONS\r\n'
USSI_KEEP = 32  # UDP transaction lifetime, 64 * T1
USSI_USER = 120
USSI_TOKEN = r'[0-9a-f]{16}'


def ussi_encode(value):
    return base64.b64encode(value.encode('utf-8')).decode('ascii') or '-'


def ussi_xml(value=None, code=None):
    if (value is None) == (code is None):
        raise ValueError('USSI requires one field')
    if code is None:
        if not 0 < len(value) <= 182 or re.search('[\x00-\x08\x0b-\x1f\x7f\ufffe\uffff]', value):
            raise ValueError('USSI input')
        field = '<ussd-string>' + ussd_escape(value) + '</ussd-string>'
    else:
        if code not in (1, 2, 3, 4):
            raise ValueError('USSI error')
        field = '<error-code>%d</error-code>' % code
    return '<?xml version="1.0" encoding="UTF-8"?>\r\n<ussd-data>' + field + '</ussd-data>'


def ussi_read(value):
    if (not value or len(value.encode('utf-8')) > 8192 or '\ufffd' in value
            or '<!DOCTYPE' in value or '<!ENTITY' in value):
        raise ValueError('USSI document')
    try:
        root = USSD_XML.fromstring(value)
    except USSD_XML.ParseError:
        raise ValueError('USSI format') from None
    if root.tag != 'ussd-data':
        raise ValueError('USSI root')
    fields = {}
    for item in root:
        # Ignore extensions and unknown fields. Only direct children are data.
        if item.tag not in ('ussd-string', 'language', 'error-code'):
            continue
        if len(item) or item.tag in fields:
            raise ValueError('USSI field')
        fields[item.tag] = item.text or ''
    if 'language' in fields and not re.fullmatch('[a-zA-Z]{2,8}', fields['language']):
        raise ValueError('USSI language')
    if 'error-code' in fields:
        code = fields['error-code'].strip()
        if not re.fullmatch('[+-]?[0-9]{1,10}', code):
            raise ValueError('USSI code')
        return '', int(code) if 1 <= int(code) <= 4 else 1
    text = fields.get('ussd-string')
    if text is None or len(text.encode('utf-8')) > 2048:
        raise ValueError('USSI result')
    return text, None


def ussi_one(message, name, optional=False):
    items = I_.headers(message, name)
    if not items and optional:
        return ''
    if len(items) != 1 or not items[0] or re.search(r'[\x00-\x08\x0a-\x1f\x7f]', items[0]):
        raise ValueError('USSI header')
    return items[0]


def ussi_tag(value):
    matches = re.findall(r'(?:^|;)\s*tag=([a-zA-Z0-9.!%*_+~' + "'" + r'-]{1,200})(?=;|\s|$)',
                         value.rsplit('>', 1)[-1], re.I)
    return matches[0] if len(matches) == 1 else None


def ussi_content(message):
    body = body_of(message)
    size = ussi_one(message, 'Content-Length', optional=True)
    if size and (not re.fullmatch('[0-9]{1,6}', size) or int(size) != len(body.encode('utf-8'))):
        raise ValueError('USSI length')
    kind = ussi_one(message, 'Content-Type', optional=True).partition(';')[0].strip().lower()
    return kind, body


def ussi_branch(message):
    # Compare the transaction branch, not the rport and received parameters
    # that a proxy can add to a response.
    via = (I_.header(message, 'Via') or I_.header(message, 'v')).split(',', 1)[0]
    branches = re.findall(r'(?:^|;)[ \t]*branch=([^;, \t]+)', via, re.I)
    return branches[0] if len(branches) == 1 else None


class UssiDialog:
    """One user-initiated exchange on the existing MMTel registration.

    The caller owns all reads and drives timeouts. Never redial or reissue a
    user operation in another domain after an ambiguous delivery.
    """
    def __init__(self, owner, token, dial, deadline):
        self.owner, self.ims, self.token = owner, owner.service.ims, token
        if not re.fullmatch(r'[*#][0-9*#]{1,180}#', dial):
            raise ValueError('USSI dial string')
        self.cid = secrets.token_hex(16) + '@a22x'
        self.local_tag = secrets.token_hex(10)
        self.identity = self.ims.identity
        self.branch = secrets.token_hex(10)
        self.port = self.ims.pc
        self.security = self.ims.server
        self.initial_routes = ['<sip:[%s]:%d;lr>' % (self.ims.pcscf, self.ims.p_ps)] + self.ims.routes
        dom = self.ims.dom
        if not re.fullmatch('[a-zA-Z0-9.-]+', dom):
            raise ValueError('USSI home domain')
        self.target = 'sip:%s;phone-context=%s@%s;user=dialstring' % (dial.replace('#', '%23'), dom, dom)
        self.local = '<%s>;tag=%s' % (self.identity, self.local_tag)
        self.remote = '<' + self.target + '>'
        self.routes = self.initial_routes
        self.uri, self.tag = self.target, None
        self.seq, self.remote_seq = 1, -1
        self.deadline = deadline
        self.provisional = self.cancelled = self.closed = self.wait_user = False
        self.invalid_info = False
        self.ack = self.info = None
        self.responses = {}
        self.forks = {}
        sid, boundary = secrets.randbits(31), 'a22x-' + secrets.token_hex(16)
        # One zero-port m-line, no media or QoS reservation for USSD.
        sdp = ('v=0\r\no=- %d 1 IN IP6 %s\r\ns=-\r\nc=IN IP6 %s\r\nt=0 0\r\n'
               'm=audio 0 RTP/AVP 96\r\na=rtpmap:96 AMR/8000/1\r\na=inactive\r\n'
               % (sid, self.ims.me, self.ims.me))
        body = ('--%s\r\nContent-Type: application/sdp\r\n\r\n%s\r\n'
                '--%s\r\nContent-Type: %s\r\nContent-Disposition: render;handling=optional\r\n\r\n'
                '%s\r\n--%s--\r\n' % (boundary, sdp, boundary, USSI_CONTENT, ussi_xml(dial), boundary))
        # A fresh modem query for the PANI header would stop the only IMS
        # reader for up to 250 ms. Never reuse a previous cell's location.
        headers = ('P-Preferred-Identity: <%s>\r\n' % self.identity
                   + 'Accept-Contact: *;+g.3gpp.icsi-ref="urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel"\r\n'
                   + USSI_ALLOW + USSI_ACCEPT + 'Recv-Info: ' + USSI_INFO + '\r\n'
                   + 'Content-Type: multipart/mixed; boundary="' + boundary + '"\r\n')
        self.invite = self.request('INVITE', 1, extra=headers, body=body, original=True)

    def request(self, method, seq, extra='', body='', original=False, to=None, uri=None, routes=None):
        host = self.ims.me
        port = self.port if original else self.ims.pc
        verify = self.security if original else self.ims.server
        branch = self.branch if original else secrets.token_hex(10)
        path = self.initial_routes if original else (routes or self.routes)
        target = self.target if original else (uri or self.uri)
        remote = to or self.remote
        if method == 'CANCEL':
            remote = '<' + self.target + '>'
        secure = '' if method == 'CANCEL' or (method == 'ACK' and original) else (
            'Require: sec-agree\r\nProxy-Require: sec-agree\r\n')
        contact = 'Contact: %s\r\n' % self.ims.contact() if method == 'INVITE' else ''
        return ('%s %s SIP/2.0\r\nVia: SIP/2.0/UDP [%s]:%d;branch=z9hG4bK%s;rport\r\nMax-Forwards: 70\r\n'
                % (method, target, host, port, branch)
                + ''.join('Route: %s\r\n' % item for item in path)
                + 'From: %s\r\nTo: %s\r\nCall-ID: %s\r\nCSeq: %d %s\r\n'
                % (self.local, remote, self.cid, seq, method)
                + contact + 'Security-Verify: %s\r\n' % verify + secure + extra
                + 'Content-Length: %d\r\n\r\n%s' % (len(body.encode('utf-8')), body))

    def event(self, state, value=''):
        say('ussi', self.token, state, ussi_encode(value))

    def finish(self, state, value=''):
        if self.closed:
            return
        self.closed = True
        self.owner.retire(self)
        self.event(state, value)

    def abort(self, reason):
        if self.closed:
            return
        self.finish(reason)
        try:
            if self.tag:
                self.seq += 1
                self.ims.send(self.request('BYE', self.seq))
            elif self.provisional and not self.cancelled:
                self.cancelled = True
                self.ims.send(self.request('CANCEL', 1, original=True))
        except Exception:
            pass  # The outcome can be uncertain. Never send another user request.

    def reply_info(self, value, deadline, code=None):
        if self.closed or not self.tag or not self.wait_user:
            raise ValueError('USSI state')
        self.wait_user = False
        self.deadline = deadline
        self.seq += 1
        self.info = self.request('INFO', self.seq,
                                 extra='Info-Package: ' + USSI_INFO + '\r\nContent-Type: ' + USSI_CONTENT
                                 + '\r\nContent-Disposition: Info-Package\r\n', body=ussi_xml(value, code))
        self.ims.send(self.info)

    def successful(self, message, to, tag):
        if self.tag == tag and self.ack:
            self.ims.send(self.ack)
            return
        if tag in self.forks:
            self.ims.send(self.forks[tag])
            return
        rr = [item for line in I_.headers(message, 'Record-Route') for item in _unquoted_parts(line, ',')]
        routes = list(reversed(rr)) or self.initial_routes
        contact = re.fullmatch(r'[^<>]*<(sips?:[^<>\s]+)>[^<>]*', I_.header(message, 'Contact'), re.I)
        uri = contact[1] if contact else self.target
        ack = self.request('ACK', 1, to=to, uri=uri, routes=routes)
        if self.closed or self.tag is not None:
            # Late final after cancellation, or another fork. ACK each 2xx
            # while ending each unused confirmed dialog at most once.
            self.ims.send(ack)
            if len(self.forks) < 8:
                self.forks[tag] = ack
                self.ims.send(self.request('BYE', 2, to=to, uri=uri, routes=routes))
            return
        self.remote, self.tag, self.uri, self.routes = to, tag, uri, routes
        self.ack = ack
        self.ims.send(ack)
        kind, body = ussi_content(message)
        offers = [line.split() for line in body.splitlines() if line.startswith('m=')]
        support = {v.strip().lower() for h in I_.headers(message, 'Recv-Info') for v in h.split(',')}
        if (not contact or kind != 'application/sdp' or len(offers) != 1 or len(offers[0]) < 4
                or offers[0][:3] != ['m=audio', '0', 'RTP/AVP'] or USSI_INFO not in support):
            self.abort('protocol')

    def response(self, message, status):
        cseq = ussi_one(message, 'CSeq')
        if self.info and cseq == I_.header(self.info, 'CSeq'):
            if (I_.matches_response(self.info, message) and ussi_tag(ussi_one(message, 'To')) == self.tag
                    and ussi_tag(ussi_one(message, 'From')) == self.local_tag):
                self.info = None
                if status >= 300:
                    self.abort('failed')
            return
        if cseq != '1 INVITE' or ussi_tag(ussi_one(message, 'From')) != self.local_tag:
            return
        if status < 200:
            if ussi_branch(message) != 'z9hG4bK' + self.branch:
                return
            self.provisional = True
            if self.closed and not self.tag and not self.cancelled and not self.forks:
                self.cancelled = True
                self.ims.send(self.request('CANCEL', 1, original=True))
            return
        if not I_.matches_response(self.invite, message):
            return
        to = ussi_one(message, 'To')
        if status >= 300:
            self.ims.send(self.request('ACK', 1, to=to, original=True))
            if not self.tag:
                self.cancelled = True
                self.finish('unsupported' if status == 404 else 'failed')
            return
        tag = ussi_tag(to)
        if not tag:
            self.abort('protocol')
            return
        self.successful(message, to, tag)

    def incoming(self, message):
        method = message.partition(' ')[0]
        if method == 'ACK':
            return
        reply = self.owner.service.reply
        if (not self.tag or ussi_tag(ussi_one(message, 'From')) != self.tag
                or ussi_tag(ussi_one(message, 'To')) != self.local_tag):
            reply(message, 481, 'Call/Transaction Does Not Exist')
            return
        seq = re.fullmatch(r'([0-9]{1,10})[ \t]+([A-Z]+)', ussi_one(message, 'CSeq'))
        if not seq or seq[2] != method or int(seq[1]) >= 2**31:
            reply(message, 400, 'Bad Request')
            return
        key = I_.transaction_key(message)
        if key in self.responses:
            self.ims.answer(self.responses[key])
            return
        if self.closed:
            reply(message, 481, 'Call/Transaction Does Not Exist')
            return
        if int(seq[1]) <= self.remote_seq:
            reply(message, 500, 'CSeq Out of Order')
            return
        self.remote_seq = int(seq[1])

        def respond(code, text, extra=''):
            self.responses[key] = reply(message, code, text, extra)
            if len(self.responses) > 16:
                self.responses.pop(next(iter(self.responses)))

        if method == 'BYE':
            respond(200, 'OK')
            # The peer has already ended the dialog. Even a malformed XML
            # response must not trigger an extra BYE from us.
            try:
                kind, body = ussi_content(message)
                if self.invalid_info or (body and kind != USSI_CONTENT):
                    raise ValueError('USSI final response')
                text, code = ussi_read(body) if body else ('', None)
            except ValueError:
                self.finish('protocol')
            else:
                self.finish(('network%d' % code) if code else 'result', text)
            return
        if method != 'INFO':
            respond(405, 'Method Not Allowed', USSI_ALLOW)
            return
        pkg = ussi_one(message, 'Info-Package', optional=True).lower()
        if pkg != USSI_INFO:
            respond(469, 'Bad Info Package', 'Recv-Info: ' + USSI_INFO + '\r\n')
            return
        kind, body = ussi_content(message)
        disposition = ussi_one(message, 'Content-Disposition', optional=True).split(';')[0].strip().lower()
        if kind != USSI_CONTENT or disposition not in ('', 'info-package'):
            respond(415, 'Unsupported Media Type', USSI_ACCEPT)
            return
        if self.wait_user or self.invalid_info:
            respond(491, 'Request Pending')
            return
        respond(200, 'OK')
        try:
            text, code = ussi_read(body)
            if code or not text:
                self.abort('network%d' % code if code else 'protocol')
                return
        except ValueError:
            self.invalid_info = True
            self.wait_user = True
            self.reply_info(None, elapsed() + 5, code=1)
            return
        self.wait_user = True
        self.deadline = elapsed() + USSI_USER
        self.event('need', text)


class _LocallyEndedInvite:
    """Finish an outgoing transaction after its voice path has already closed."""
    def __init__(self, ims, cid, tag, branch, target, request, seq, cancelled):
        self.ims, self.cid, self.tag, self.branch = ims, cid, tag, branch
        self.target, self.request, self.seq = target, request, seq
        self.cancelled, self.final, self.acks = cancelled, False, {}
        self.until = elapsed() + 32

    def cancel(self):
        if not self.cancelled and not self.final:
            self.cancelled = True
            self.until = elapsed() + 32
            self.ims.send(self.request('CANCEL', self.target, 1, branch=self.branch))

    def receive(self, message):
        status = I_.status(message)
        if (not status or _one(message, 'Call-ID') != self.cid or _seq(message, 'INVITE') != 1
                or _via_branch(message) != 'z9hG4bK' + self.branch
                or _tag(_one(message, 'From')) != self.tag):
            return
        if status < 200:
            self.cancel()  # Never send CANCEL before the first provisional reply.
            return
        tag = _tag(_one(message, 'To'))
        if not tag:
            return
        if status >= 300:
            self.final = True
            self.ims.send(self.request('ACK', self.target, 1, to_tag=tag, branch=self.branch))
            return
        if tag in self.acks:
            self.ims.send(self.acks[tag])
            return
        uri = _target(message)
        route = _routes(message, False) or None
        self.final = True
        ack = self.request('ACK', uri, 1, to_tag=tag, route=route)
        self.ims.send(ack)
        # Match the existing per-dialog fork bound. Each repeated 2xx
        # gets its original ACK, while each distinct leg gets one BYE.
        if len(self.acks) < 8:
            self.acks[tag] = ack
            self.ims.send(self.request('BYE', uri, self.seq + 1, to_tag=tag, route=route))


class UssiDialogs:
    """The existing IMS event loop is the only reader, including during calls."""
    def __init__(self, service):
        self.service = service
        self.cookie = None
        self.active = None
        self.retired = {}
        self.ended_invites = {}

    def reset(self, withdraw=False):
        self.ended_invites.clear()
        if self.active:
            if withdraw:
                self.active.abort('lost')
            else:
                self.active.finish('lost')
        self.retired.clear()
        self.cookie = None

    def registered(self):
        self.reset()
        home = getattr(self.service.ims, 'home_plmn', None)
        table = co.M.get('ussi_by_plmn')
        mode = table.get(home) if type(table) is dict and type(home) is str else None
        if mode in ('online', 'exempt'):
            self.cookie = secrets.token_hex(8)
            say('ussi', 'ready', self.cookie, mode)

    def retire(self, dialog):
        if self.active is dialog:
            self.active = None
        self.retired[dialog.cid] = (elapsed() + USSI_KEEP, dialog)
        if len(self.retired) > 8:
            self.retired.pop(next(iter(self.retired)))

    def expire(self):
        if self.ended_invites:
            now = elapsed()
            for cid, dialog in tuple(self.ended_invites.items()):
                if now >= dialog.until or self.service.ims is not dialog.ims:
                    self.ended_invites.pop(cid, None)
        if not (self.retired or self.active):
            return
        now = elapsed()
        for cid, (until, _) in tuple(self.retired.items()):
            if now >= until:
                self.retired.pop(cid, None)
        if self.active and now >= self.active.deadline:
            self.active.abort('expired')

    def timeout(self, limit):
        if self.active:
            return min(limit, max(0, self.active.deadline - elapsed()))
        return limit

    def control(self, in_call=False):
        self.expire()
        queue = getattr(self.service.cmds, 'queue', None)
        if not isinstance(queue, list) or not any(c[0] == 'ussi' for c in queue):
            return
        commands = [c[1].split(' ') for c in queue if c[0] == 'ussi']
        self.service.cmds.queue = [c for c in queue if c[0] != 'ussi']
        voice = in_call or any(w in ('call', 'quit') for w, _ in self.service.cmds.queue)
        cancel = {t[2] for t in commands if len(t) == 3 and t[0] == 'cancel' and t[1] == self.cookie}
        for words in commands:
            if len(words) < 3 or not re.fullmatch(USSI_TOKEN, words[2]):
                continue
            action, cookie, token = words[:3]
            current = self.active if self.active and self.active.token == token else None
            if cookie != self.cookie or not self.cookie:
                say('ussi', token, 'lost', '-')
                continue
            if token in cancel:
                if current:
                    current.abort('cancelled')
                elif action != 'cancel':
                    say('ussi', token, 'cancelled', '-')
                continue
            try:
                if action not in ('start', 'reply') or len(words) != 5:
                    raise ValueError('USSI command')
                if not re.fullmatch('[0-9]{1,16}', words[3]) or len(words[4]) > 1024:
                    raise ValueError('USSI envelope')
                deadline = int(words[3]) / 1000
                if deadline <= elapsed() or deadline > elapsed() + 31:
                    raise ValueError('USSI expired')
                if not self.service.usable() or self.service.binding_loss:
                    raise ValueError('USSI registration')
                text = base64.b64decode(words[4], validate=True).decode('utf-8')
                if action == 'start':
                    if current or any(d.token == token for _, d in self.retired.values()):
                        continue
                    if voice or self.active:
                        say('ussi', token, 'busy', '-')
                        continue
                    current = UssiDialog(self, token, text, deadline)
                    if deadline <= elapsed() or not self.service.usable():
                        raise ValueError('USSI start')
                    self.active = current
                    current.ims.send(current.invite)
                elif current and current.wait_user:
                    current.reply_info(text, deadline)
                else:
                    say('ussi', token, 'failed', '-')
            except Exception:
                if current is not None:
                    current.abort('failed')
                else:
                    say('ussi', token, 'failed', '-')

    def local_release(self, dialog, heard, first):
        # The existing single reader drains late voice replies in idle,
        # during another call and during supplementary services.
        self.ended_invites[dialog.cid] = dialog
        if first:
            self.late_voice(dialog.ims, first)
        elif heard:
            try:
                dialog.cancel()
            except (OSError, RuntimeError, ValueError):
                log('local CANCEL send failed')

    def late_voice(self, ims, message):
        if not self.ended_invites or not message or not message.startswith('SIP/2.0 '):
            return False
        dialog = self.ended_invites.get(I_.header(message, 'Call-ID'))
        if dialog is None:
            return False
        try:
            if (dialog.ims is ims and self.service.ims is ims and elapsed() < dialog.until
                    and self.service.usable()):
                dialog.receive(message)
        except (OSError, RuntimeError, ValueError):
            # A stale or invalid answer must not take down a newer call.
            pass
        return True

    def read(self, ims, timeout):
        message = ims.receive(timeout)
        if self.late_voice(ims, message):
            return None
        if not message or not (self.active or self.retired):
            return message
        cid = I_.header(message, 'Call-ID')
        if self.active and self.active.cid == cid:
            dialog = self.active
        elif cid in self.retired:
            dialog = self.retired[cid][1]
        else:
            return message
        if dialog.ims is not ims:
            return None
        try:
            if ussi_one(message, 'Call-ID') != dialog.cid:
                return None
            status = I_.status(message)
            if status:
                dialog.response(message, status)
            else:
                dialog.incoming(message)
        except Exception:
            dialog.abort('protocol')
        return None


class Service:
    def __init__(self, cmds=None):
        self.cmds = cmds or Commands()
        self.multi_enabled = False
        self.multi_serial = 0
        self.renewal_wake = None
        self.ims = None
        self.registered = False
        self.refresh_at = self.retry_at = 0.0
        self.valid_until = 0.0
        self.cs_return_until = None
        self.ready_since = None
        self.checked = -1e9
        self.fails = 0
        self.session = None
        self.first = True
        self.rang = False
        self.stopping = False
        self.marker = RegistrationMarker()
        self.ussi = UssiDialogs(self)
        self.subscription = None
        self.binding_aor = None
        self.binding_loss = None
        self.notify_until = 0
        self.next_initial = 0
        self.hold_session = None
        self.deactivations = 0
        self.last_deactivation = -math.inf

    # -- registration
    def register(self):
        self.ready_since = None
        self.session = ims_session()
        if not self.session:
            raise RuntimeError('no IMS session')
        if self.first:
            self.first = False
            if self.marker.prior:
                log('previous registration cleanup pending')
            co.modem('1608', '000000000620')
        co.ims_state(False)
        self.ims = I_.Ims()
        # The IMEI receipt (ims_me) is read on SIM1's port; one IMS client runs at a time, so it is free here too.
        # +sip.instance lets the network tell this binding from the subscriber's other devices (MultiSIM).
        self.ims.use_equipment = True
        self.ims.registration_observer = log
        self.ims.delivery_observer = idle_observation
        self.ims.incoming_stream = True
        policy = getattr(self.ims, 'voice_policy', None)
        if policy:
            idle_observation('registration voice policy ' + ('profile' if policy.from_profile else 'default'))
        self.marker.begin()
        text = self.ims.register(EXPIRES)
        self.registered = True
        self.ims.sdp_id, self.ims.sdp_ver = random.getrandbits(31), 2
        life = self.set_lifetime(text)
        # Match the stock AP: dispatch the first SUBSCRIBE before CP 1608.
        # The normal event loop handles its reply and NOTIFY asynchronously.
        self.start_reg_events(text)
        if not co.ims_state(True):
            raise RuntimeError('modem did not confirm IMS state')
        log('1608 accepted; registered for %d s' % life)
        self.fails = 0
        say('registered')
        self.ussi.registered()

    def start_reg_events(self, text):
        aor = I_.registration_aor(text)
        if not aor:
            log('reg-event: default public identity unavailable')
            return
        try:
            self.subscription = Subscription(self.ims, aor, observe=log)
        except (ValueError, TypeError) as e:
            log('reg-event setup:', type(e).__name__)
            return
        self.ims.reg_handler = self.reg_event
        self.tick_reg_events()

    def reg_event(self, message):
        if self.subscription is None:
            return False
        previous = self.subscription.direction
        try:
            handled = self.subscription.handle(message, elapsed())
        except Exception as e:
            log('reg-event handling:', type(e).__name__)
            return True
        if handled and self.subscription.direction != previous:
            log('reg-event own binding:', self.subscription.direction)
        if handled and self.subscription.loss_event:
            event = self.subscription.loss_event
            self.subscription.loss_event = None
            if self.registered and self.binding_aor and uri_key(self.binding_aor) == self.subscription.report.aor:
                # The NOTIFY has already received its final response on this flow.
                self.binding_removed(event)
            elif self.registered:
                log('reg-event action deferred: single public identity unconfirmed')
        return handled

    def binding_removed(self, event):
        self.ussi.reset()
        if self.renewal_wake is not None:
            self.renewal_wake.release()
            self.renewal_wake.plan(None)
        self.ready_since = None
        self.registered = False
        self.binding_loss = event
        self.valid_until = 0
        self.cs_return_until = None
        now = elapsed()
        self.notify_until = now + NOTIFY_TRANSACTION_LIFE
        say('unregistered reg-' + event)
        cancel = getattr(self.ims, 'cancel_refresh', None)
        if cancel:
            cancel()
        # A concurrent positive REGISTER might still have committed at the registrar.
        # finish() preserves its unknown lifetime, and any earlier unaccounted binding.
        try:
            self.marker.finish(True)
        except OSError as e:
            self.marker.prior = math.inf
            log('registration marker update:', type(e).__name__)
        if event == 'deactivated':
            if now - self.last_deactivation >= 2 * RETRY[-1]:
                self.deactivations = 0
            self.next_initial = (now + RETRY[min(self.deactivations - 1, len(RETRY) - 1)]
                                 if self.deactivations else now)
            self.last_deactivation = now
            self.deactivations += 1
        else:
            self.hold_session = self.session

    def finish_binding_loss(self):
        # The call loop has returned and the final NOTIFY transaction has drained,
        # or the old bearer has disappeared. No new withdrawal of a removed binding.
        stop = getattr(self.ims, 'stop_refresh', None)
        if stop:
            stop()
        self.ims.reg_handler = None
        self.subscription = None
        self.close_ims(self.ims)
        self.ims = self.binding_loss = self.binding_aor = None
        self.checked = -1e9
        self.retry_at = 0
        try:
            co.modem('1608', '000000000602')
        except Exception as e:
            log('modem:', type(e).__name__)

    def tick_reg_events(self):
        if self.binding_loss is None and self.subscription is not None and elapsed() >= self.subscription.deadline:
            try:
                self.subscription.tick(elapsed())
            except Exception as e:
                log('reg-event timer:', type(e).__name__)
                self.subscription = None

    @staticmethod
    def close_ims(ims):
        esp = getattr(ims, 'esp', None)
        if esp:
            esp.close()

    def set_lifetime(self, response):
        life = I_.binding_lifetime(response, self.ims.contact(), EXPIRES, observe=log)
        try:
            echo = I_.mmtel_echo(response, self.ims.contact())
            idle_observation('registration mmtel_echo=' + echo)
        except Exception:
            idle_observation('registration mmtel_echo=unavailable')
        if getattr(self.ims, '_equipment', None):
            try:
                echo = I_.instance_echo(response, self.ims.contact(), self.ims._equipment)
                idle_observation('registration instance_echo=' + echo)
            except Exception:
                idle_observation('registration instance_echo=unavailable')
        # This service maintains only one registration state for all calls. Taking
        # that state down is safe only when the registrar named exactly one identity.
        head = re.sub(r'\r\n[ \t]+', ' ', response.partition('\r\n\r\n')[0])
        associated = I_.headers(head, 'P-Associated-URI')
        only = (len(associated) == 1 and
                re.fullmatch(r'\s*(?:"(?:\\.|[^"\\])*"|[^",<>]+)?\s*<sip:[^\s<>,]+>\s*',
                             associated[0], re.I))
        self.binding_aor = I_.registration_aor(response) if only else None
        self.marker.confirmed(life)
        self.refresh_at = elapsed() + refresh_delay(life)
        self.valid_until = self.marker.current
        if self.renewal_wake is not None:
            self.renewal_wake.plan(self.refresh_at)
        return life

    def same_session(self):
        """Changes to an unused backup do not invalidate the registered transport."""
        current = ims_session()
        if not current or not self.session:
            return False
        peer = getattr(self.ims, 'pcscf', None)
        if not peer or not isinstance(current[0], tuple):
            return current == self.session
        return (current[1] == self.session[1] and peer in current[0]
                and peer in self.session[0])

    def usable(self):
        deadline = self.valid_until if self.cs_return_until is None else self.cs_return_until
        return (self.registered and elapsed() < deadline
                and on_lte() and self.same_session())

    def refresh(self):
        try:
            self.marker.begin()
            current = self.ims
            text = current.refresh(EXPIRES)
            if self.binding_loss is not None or self.ims is not current:
                return
            life = self.set_lifetime(text)
            if self.renewal_wake is not None:
                self.renewal_wake.release()
            log('registration refreshed for %d s' % life)
        except Exception as e:
            if self.binding_loss is None:
                log('refresh failed:', type(e).__name__)
                self.lost('refresh-failed')

    def _refresh_due(self):
        # A legacy transport implements the synchronous client API. The service
        # transport also supports concurrent incoming SIP in the same event loop.
        if 'refresh_exchange' not in vars(self.ims) or not hasattr(type(self.ims), 'start_refresh'):
            self.refresh()
            return
        if self.ims.refresh_exchange is None:
            try:
                self.marker.begin()
                self.ims.start_refresh(EXPIRES, self.valid_until)
                if self.renewal_wake is not None and self.ims.refresh_exchange is not None:
                    self.renewal_wake.hold()
            except Exception as e:
                log('refresh failed:', type(e).__name__)
                self.lost('refresh-failed')

    def _advance_refresh(self):
        if self.ims is None or 'refresh_exchange' not in vars(self.ims) or not hasattr(type(self.ims), 'poll_refresh'):
            return
        try:
            response = self.ims.poll_refresh()
            if response is not None:
                life = self.set_lifetime(response)
                if self.renewal_wake is not None:
                    self.renewal_wake.release()
                log('registration refreshed for %d s' % life)
        except Exception as e:
            log('refresh failed:', type(e).__name__)
            self.lost('refresh-failed')

    def lost(self, why):
        """The registration is gone (or unusable): the modem is told, calls go the ordinary way until it is back."""
        self.ussi.reset()
        if self.renewal_wake is not None:
            self.renewal_wake.release()
            self.renewal_wake.plan(None)
        self.ready_since = None
        if self.binding_loss:
            self.finish_binding_loss()
            return
        self.registered = False
        self.cs_return_until = None
        self.valid_until = 0.0
        say('unregistered ' + why)
        if self.ims is not None and 'refresh_exchange' in vars(self.ims) and hasattr(type(self.ims), 'stop_refresh'):
            self.ims.stop_refresh()
        # TS 24.229 §5.1.1.6.1. Keep the sole reg-event dialog available
        # while withdrawing our only binding. Its final NOTIFY may arrive first.
        since, grant = elapsed(), self.marker.current
        outcome = 'no-current'
        if grant and self.ims:
            removed = False
            outcome = 'check-failed'
            try:
                if not on_lte():
                    outcome = 'offline'
                elif not (self.same_session()):
                    outcome = 'changed'
                else:
                    outcome = 'unconfirmed'
                    removed = self.ims.deregister()
                    if removed is True:
                        outcome = 'reported'
            except Exception as e:
                import traceback
                log('deregister:', type(e).__name__,
                    ' '.join('%s:%d' % (os.path.basename(f.filename), f.lineno) for f in traceback.extract_tb(e.__traceback__)[-5:]))
            try:
                self.marker.finish(removed)
            except OSError as e:
                self.marker.prior = math.inf
                log('registration marker update:', type(e).__name__)
        if self.subscription is not None:
            self.subscription = None
            if self.ims is not None:
                self.ims.reg_handler = None
        self.close_ims(self.ims)
        self.ims = None
        cp = 'unconfirmed'
        try:
            if co.modem('1608', '000000000602') is True:
                cp = 'accepted'
            if why == 'stopped':
                co.modem('1611', '02', 5)
        except Exception as e:
            log('modem:', type(e).__name__)
        self.fails += 1
        self.retry_at = elapsed() + RETRY[min(self.fails - 1, len(RETRY) - 1)]
        pending = self.marker.prior or self.marker.current or os.path.exists(MARK)
        log('unregistered:', why, 'marker pending' if pending else 'clear')
        # One bounded, non-identifying observation. Local release, CP response
        # and a successful REGISTER withdrawal are independent facts.
        end = elapsed()
        lease = ('none' if not grant else 'unknown' if math.isinf(grant) else
                 'expired' if grant <= since else 'elapsed' if grant <= end else 'live')
        reason = why if why in ('stopped', 'error', 'no-registration', 'registration-expired',
                                'refresh-failed', 'session-lost', 'session-changed') else 'other'
        idle_observation('IMS cleanup v1', int(since * 1000), int(end * 1000),
                         reason, outcome, lease, cp, 'pending' if pending else 'clear')

    def deregister(self):
        self.ussi.reset(withdraw=True)
        if self.binding_loss:
            self.finish_binding_loss()
        elif self.registered or self.ims:
            self.lost('stopped')

    def upkeep(self):
        """Registered while on LTE with an IMS session; re-registered in time; again after the session changed."""
        self.marker.expire_prior()
        now = elapsed()
        if self.binding_loss:
            if elapsed() < self.notify_until and self.same_session() and on_lte():
                return
            self.finish_binding_loss()
        if self.hold_session is not None:
            available = ims_session()
            if not available or self.hold_session == available:
                return
            self.hold_session = None
        if not self.registered and elapsed() < self.next_initial:
            return
        if self.registered:
            self._advance_refresh()
            if not self.registered:
                return
            boot_now = elapsed()
            if boot_now >= self.valid_until:
                self.lost('registration-expired')
                self.retry_at = 0
                return
            due = now >= self.refresh_at and vars(self.ims).get('refresh_exchange') is None
            if (self.cs_return_until is not None or due or time.monotonic() - self.checked >= CHECK):
                self.checked = time.monotonic()
                if (not self.same_session()
                        or (self.cs_return_until is not None and boot_now >= self.cs_return_until)):
                    self.lost('session-changed')
                    self.retry_at = 0
                    return
                if not on_lte():
                    if self.cs_return_until is None:
                        self.cs_return_until = min(self.valid_until, boot_now + CS_RETURN_GRACE)
                        log('waiting for LTE on the same IMS session')
                    if due and self.renewal_wake is not None:
                        self.renewal_wake.hold(for_radio=True)
                    return
                if self.cs_return_until is not None:
                    self.cs_return_until = None
                    log('LTE returned on the same IMS session')
            if now >= self.refresh_at:
                self._refresh_due()
            if self.registered and self.cs_return_until is None:
                self.tick_reg_events()
            return
        if now < self.retry_at or time.monotonic() - self.checked < CHECK / 2:
            return
        self.checked = time.monotonic()
        if not on_lte() or not ims_session():
            return
        try:
            self.register()
        except Exception as e:
            log('registration:', type(e).__name__)
            self.lost('no-registration')

    def check_session(self):
        """In a call: the IMS session still there (looked at every few seconds)."""
        self.ussi.control(in_call=True)
        if self.binding_loss:
            if time.monotonic() - self.checked >= 5:
                self.checked = time.monotonic()
                if not on_lte() or not self.same_session():
                    raise SessionLost('the IMS session is gone')
            return
        self._advance_refresh()
        if not self.registered:
            raise SessionLost('registration expired')
        self.tick_reg_events()
        if time.monotonic() - self.checked < 5:
            return
        self.checked = time.monotonic()
        if not on_lte() or not self.same_session():
            raise SessionLost('the IMS session is gone')
        if elapsed() >= self.refresh_at:
            self._refresh_due()
            if not self.registered:
                raise SessionLost('registration expired')

    # -- SIP helpers
    def reply(self, req, code, text, extra='', body='', tag=None):
        h = I_.header
        to = h(req, 'To')
        if tag and 'tag=' not in to and code != 100:
            to += ';tag=' + tag
        msg = ('SIP/2.0 %d %s\r\n' % (code, text) + ''.join('Via: %s\r\n' % v for v in I_.headers(req, 'Via')) +
               ''.join('Record-Route: %s\r\n' % v for v in I_.headers(req, 'Record-Route')) +
               'From: %s\r\nTo: %s\r\nCall-ID: %s\r\nCSeq: %s\r\n' % (h(req, 'From'), to, h(req, 'Call-ID'), h(req, 'CSeq')) +
               extra + ('Content-Type: application/sdp\r\n' if body else '') +
               'Content-Length: %d\r\n\r\n%s' % (len(body), body))
        self.ims.answer(msg)
        return msg

    def idle_request(self, r):
        m = r.split()[0]
        if m == 'INVITE':
            self.incoming(r)
        elif m == 'MESSAGE':
            # no SMS over IMS here (no +g.3gpp.smsip): the network sends it the ordinary way after a refusal
            self.reply(r, 480, 'Temporarily Unavailable')
        elif m == 'OPTIONS':
            self.reply(r, 200, 'OK', 'Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS,NOTIFY\r\n')
        elif m == 'NOTIFY':
            if I_.subscription_packet(r):
                self.reply(r, 481, 'Subscription Does Not Exist')
            else:
                self.reply(r, 200, 'OK')
        elif m in ('BYE', 'CANCEL', 'UPDATE', 'PRACK'):
            self.reply(r, 481, 'Call/Transaction Does Not Exist')
        elif m != 'ACK':
            self.reply(r, 501, 'Not Implemented')

    def dialog_rejected(self, local_identity):
        if self.binding_loss != 'rejected' or not self.binding_aor:
            return False
        identity = uri_key(local_identity)
        return identity is not None and identity == uri_key(self.binding_aor)

    # -- an incoming call
    def incoming(self, invite):
        offer_ms = time.monotonic_ns() // 1000000
        offer_boot = mt_clock()
        try:
            offer_wall = time.time()
        except (AttributeError, OSError, ValueError, OverflowError):
            offer_wall = None
        log('MT INVITE received')
        h = I_.header
        ims, tag = self.ims, 'a22x%x' % random.getrandbits(32)
        cid = h(invite, 'Call-ID')
        # The proxy may have retargeted the Request-URI to Contact. To can
        # name the original forwarded destination (RFC 7315 §4.2).
        called = I_.headers(invite, 'P-Called-Party-ID')
        local_identity = invite.partition(' ')[2].partition(' ')[0]
        if called:
            local_identity = ''
            if len(called) == 1:
                match = re.fullmatch(r'(?:(?:"(?:\\.|[^"\\])*"|[\w .-]+)?\s*<([^<>\s,]+)>|([^<>\s,]+))', called[0])
                if match:
                    local_identity = match[1] or match[2]
        ack_received = delegated = False
        primary_final = None
        peer_body = body_of(invite)
        early_replies = []
        contact = 'Contact: %s\r\n' % ims.contact()
        n = re.search(r'(?:tel:|sip:)(\+?\d+)', h(invite, 'P-Asserted-Identity') or h(invite, 'From'))
        number = n.group(1) if n else ''
        offer = body_of(invite)
        self.reply(invite, 100, 'Trying')
        st = {'rseq': 0, 'state': 'early', 'our': None, 'sdp_sent': False, 't_ring': 0.0,
              'trying_boot': mt_clock()}
        qos_ready = False
        prack_replies = {}  # One transaction for each reliable provisional response in this dialog.
        invite_cseq = h(invite, 'CSeq').split()

        def header_tag(message, header):
            match = re.search(r';\s*tag=([^;\s,>]+)', h(message, header), re.I)
            return match.group(1) if match else None

        pending = {}                           # reliable answers resent until PRACK / ACK: key -> [text, at, every]
        hundred_rel = '100rel' in h(invite, 'Supported') + h(invite, 'Require')
        remote = co.sdp_remote(invite)
        preconditions = 'a=des:qos' in offer and 'precondition' in h(invite, 'Supported') + h(invite, 'Require')
        try:
            if not remote:
                raise ValueError('no audio address')
            st['our'] = vi.answer_sdp(ims, offer, not preconditions)
        except (ValueError, StopIteration, IndexError, AttributeError):
            log('MT INVITE rejected', 'unsupported audio offer' if remote else 'no usable audio endpoint')
            self.reply(invite, 488, 'Not Acceptable Here', tag=tag)
            return
        log('incoming call; preconditions:', preconditions)

        def trace_end(cause):
            ack = 'not-expected'
            if st['state'] == 'talking':
                ack = 'waiting' if 'ok' in pending else 'observed'
            log('MT end ' + cause, st['state'], 'mono_ms', time.monotonic_ns() // 1000000, 'ack', ack)

        def reliable(key, text):
            pending[key] = [text, elapsed() + 0.5, 1.0]

        def cancellation(request):
            cancel_boot = mt_clock()
            elapsed_ms = time.monotonic_ns() // 1000000 - offer_ms
            self.reply(request, 200, 'OK')
            sip, q850 = cancel_codes(request)
            log('MT CANCEL relation', cancel_relation(invite, request),
                'sip', sip, 'q850', q850, 'elapsed_ms', elapsed_ms)
            if st['state'] == 'talking':
                return False
            self.reply(invite, 487, 'Request Terminated', tag=tag)
            trace_end('SIP CANCEL')
            say('ended remote')
            st['cancel_arrival'] = arrival(request)
            report_mt_timing(invite, request, offer_boot, cancel_boot,
                             st.get('ring_boot'), st.get('notified_boot'))
            return True

        def already_cancelled():
            poll = getattr(type(ims), 'queued_cancel', None)
            request = poll(ims, invite) if poll else None
            return bool(request and cancellation(request))

        def unavailable():
            self.reply(invite, 480, 'Temporarily Unavailable', tag=tag)
            say('ended failed:media-unavailable')

        def ring():
            if hundred_rel:
                st['rseq'] += 1
                reliable('rel%d' % st['rseq'], self.reply(invite, 180, 'Ringing', contact + 'Require: 100rel\r\nRSeq: %d\r\n' % st['rseq'], tag=tag))
            else:
                self.reply(invite, 180, 'Ringing', contact, tag=tag)
            st['ring_boot'] = mt_clock()
            st['state'], st['t_ring'] = 'ringing', elapsed()
            co.call_list(number, 5, incoming=True)
            say('incoming ' + number)
            st['notified_boot'] = mt_clock()

        media = False
        t0 = elapsed()
        try:
            try:
                st['prepare_boot'] = mt_clock()
                co.incoming_prepare(ims)
                st['prepared_boot'] = mt_clock()
            except co.MediaRefused:
                if not already_cancelled():
                    unavailable()
                return
            if already_cancelled():
                return
            if preconditions:
                st['rseq'] += 1
                st['sdp_sent'] = True
                reliable('rel%d' % st['rseq'], self.reply(invite, 183, 'Session Progress',
                                                          contact + 'Require: 100rel,precondition\r\nRSeq: %d\r\n' % st['rseq'], st['our'], tag=tag))
            else:
                ring()
            while True:
                self.check_session()
                rejected = self.dialog_rejected(local_identity)
                if rejected and st['state'] != 'talking':
                    self.reply(invite, 480, 'Temporarily Unavailable', tag=tag)
                    say('ended failed:registration-rejected')
                    return
                if rejected and (ack_received or time.monotonic() >= ack_until):
                    self.bye(invite, tag)
                    say('ended failed:registration-rejected')
                    return
                for k, v in list(pending.items()):
                    if elapsed() >= v[1]:
                        if v[2] > 16:
                            if k == 'ok':
                                trace_end('timer final-answer-ack')
                            del pending[k]
                            if k == 'ok':              # the caller never confirmed the answer: the call is not there
                                if not rejected:
                                    self.bye(invite, tag); say('ended failed:no-ack'); return
                            continue
                        ims.answer(v[0]); v[1] = elapsed() + v[2]; v[2] *= 2
                self.cmds.poll(0)
                while outgoing := self.cmds.take('call'):
                    _, report = outgoing_command(outgoing[1])
                    report('fallback incoming-collision')
                c = self.cmds.take('answer', 'hangup', 'busy', 'quit')
                if self.stopping:
                    c = ('quit', '')
                if c and c[0] in ('hangup', 'busy', 'quit'):
                    trace_end('local ' + c[0])
                    if st['state'] == 'talking':
                        self.bye(invite, tag); say('ended local')
                    elif c[0] == 'busy':
                        self.reply(invite, 486, 'Busy Here', tag=tag); say('ended busy')
                    else:
                        self.reply(invite, 603, 'Decline', tag=tag); say('ended declined')
                    if c[0] == 'quit':
                        raise Stop()
                    return
                if c and c[0] == 'answer' and st['state'] == 'ringing':
                    if already_cancelled():
                        return
                    st['our'] = st['our'] or vi.answer_sdp(ims, offer, True)
                    # The stock incoming trace starts the audio stream before
                    # the final 200. Never send success after a CP refusal.
                    media = True
                    try:
                        co.media_start(ims, *remote, body=st['our'], incoming=True)
                    except co.MediaRefused:
                        if not already_cancelled():
                            unavailable()
                        return
                    except Exception:
                        if not already_cancelled():
                            self.reply(invite, 480, 'Temporarily Unavailable', tag=tag)
                        raise
                    if already_cancelled():
                        return
                    reliable('ok', self.reply(invite, 200, 'OK', contact + 'Supported: 100rel,timer\r\n'
                                              'Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK\r\n',
                                              '' if st['sdp_sent'] else st['our'], tag=tag))
                    primary_final = pending['ok'][0]
                    st['state'] = 'talking'
                    ack_until = time.monotonic() + 32  # RFC 3261 §§13.3.1.4, 15, 64*T1
                    co.call_list(number, 1, incoming=True)
                    say('active')
                if st['state'] == 'early' and elapsed() - t0 > 30:
                    trace_end('timer preconditions')
                    self.reply(invite, 480, 'Temporarily Unavailable', tag=tag); say('ended unavailable'); return
                if st['state'] == 'ringing' and elapsed() - st['t_ring'] > getattr(getattr(ims, 'voice_policy', None), 'ringing', RING_MAX):
                    trace_end('timer ringing')
                    self.reply(invite, 480, 'Temporarily Unavailable', tag=tag); say('ended unanswered'); return
                r = self.ussi.read(ims, 0.3)
                if not r:
                    continue
                if h(r, 'Call-ID') != cid:
                    if not r.startswith('SIP/2.0'):
                        if r.split()[0] == 'INVITE':
                            self.reply(r, 486, 'Busy Here')        # a second call: call waiting is D14
                        else:
                            self.idle_request(r)
                    continue
                if r.startswith('SIP/2.0'):
                    continue
                m = r.split()[0]
                if m == 'INVITE':
                    continue                                       # a repeated INVITE
                if m == 'ACK':
                    if (st['state'] == 'talking' and invite_cseq and
                            h(r, 'CSeq').split() == [invite_cseq[0], 'ACK'] and
                            header_tag(r, 'To') == tag and header_tag(invite, 'From') is not None and
                            header_tag(r, 'From') == header_tag(invite, 'From')):
                        ack_received = True
                    else:
                        continue
                    if pending.pop('ok', None) is not None:
                        log('MT SIP ACK observed', 'mono_ms', time.monotonic_ns() // 1000000)
                    if self.multi_enabled and not pending and primary_final:
                        try:
                            first = _Leg(True, invite, primary_final, number, local_identity, st['our'],
                                         peer_body, tag=tag, cseq=random.randint(100, 1000))
                            group = _MultiVoice(self, first)
                            for early, reply_text in early_replies:
                                if first.matches(early, False):
                                    first.remote_seq = max(first.remote_seq, _seq(early, early.partition(' ')[0]))
                                    group.remember(early, reply_text)
                        except (ValueError, StopIteration, IndexError):
                            idle_observation('IMS additional dialog unsupported primary')
                        else:
                            delegated = True
                            return group.run()
                elif m in ('PRACK', 'UPDATE'):
                    body = body_of(r)
                    if m == 'PRACK':
                        rack = h(r, 'RAck').split()
                        key = 'rel' + rack[0] if rack else ''
                        txn = (h(r, 'Via'), h(r, 'CSeq'))
                        if header_tag(r, 'To') != tag or header_tag(r, 'From') != header_tag(invite, 'From'):
                            self.reply(r, 481, 'Call/Transaction Does Not Exist')
                            continue
                        if txn in prack_replies:
                            ims.answer(prack_replies[txn])
                            continue
                        if len(rack) != 3 or rack[1:] != invite_cseq or key not in pending:
                            self.reply(r, 481, 'Call/Transaction Does Not Exist')
                            continue
                        if body and not body_of(pending[key][0]):
                            self.reply(r, 488, 'Not Acceptable Here')
                            continue
                    answer = ''
                    if body:
                        new_remote = co.sdp_remote(r)
                        try:
                            if not new_remote or h(r, 'Content-Type').partition(';')[0].lower() != 'application/sdp':
                                raise ValueError('unsupported media offer')
                            answer = vi.answer_sdp(ims, body, True)
                        except (ValueError, StopIteration, IndexError, AttributeError):
                            self.reply(r, 488, 'Not Acceptable Here', tag=tag)
                            continue
                        remote, st['our'], peer_body = new_remote, answer, body
                        qos_ready = ('a=curr:qos local sendrecv' in answer.splitlines()
                                     and 'a=curr:qos remote sendrecv' in answer.splitlines())
                    response = self.reply(r, 200, 'OK', contact if (m == 'UPDATE' or body) else '', answer)
                    if m == 'PRACK':
                        del pending[key]
                        prack_replies[txn] = response
                    if self.multi_enabled:
                        early_replies = (early_replies + [(r, response)])[-8:]
                    if st['state'] == 'early' and qos_ready and not pending:
                        ring()
                    elif st['state'] == 'talking' and body and not re.search(r'^a=(sendonly|inactive)', body, re.M):
                        co.media_start(ims, *remote, body=answer, incoming=True)
                elif m == 'CANCEL':
                    if cancellation(r):
                        return
                elif m == 'BYE':
                    self.reply(r, 200, 'OK')
                    trace_end('SIP BYE')
                    say('ended remote')
                    return
                else:
                    self.reply(r, 200, 'OK')
        except Exception:
            if not delegated and st['state'] == 'talking' and self.registered:
                self.bye(invite, tag)
            raise
        finally:
            report_offer(invite, offer_wall, offer_boot, st, hundred_rel, preconditions)
            if not delegated:
                if media:
                    co.media_stop()
                else:
                    co.modem('1612', '00')
                co.call_list('', None)

    def bye(self, invite, tag):
        """BYE for an incoming call we answered: to the caller's Contact over the route it recorded (in order)."""
        h = I_.header
        ims = self.ims
        rr = [x.strip() for v in I_.headers(invite, 'Record-Route') for x in v.split(',')]
        c = re.search(r'<([^>]+)>', h(invite, 'Contact')) or re.search(r'<([^>]+)>', h(invite, 'From'))
        req = ('BYE %s SIP/2.0\r\nVia: SIP/2.0/UDP [%s]:%d;branch=z9hG4bK%x;rport\r\nMax-Forwards: 70\r\n' % (c.group(1), ims.me, ims.pc, random.getrandbits(48)) +
               ''.join('Route: %s\r\n' % r for r in rr) +
               'From: %s;tag=%s\r\nTo: %s\r\nCall-ID: %s\r\nCSeq: %d BYE\r\n' % (re.sub(r';tag=.*', '', h(invite, 'To')), tag,
                                                                           h(invite, 'From'), h(invite, 'Call-ID'), random.randint(100, 1000)) +
               'Security-Verify: %s\r\nProxy-Require: sec-agree\r\nRequire: sec-agree\r\nContent-Length: 0\r\n\r\n' % ims.server)
        try:
            ims.request(req, timeout=2)
        except RuntimeError as e:
            log('BYE:', type(e).__name__)

    # -- an outgoing call (the flow of volte_call.py 608c9d5, over the standing registration)
    def outgoing(self, number_given):
        number_given, say = outgoing_command(number_given)
        h, hs, status = I_.header, I_.headers, I_.status
        ims = self.ims
        number = full_number(number_given, ims.imsi)
        if not number:
            say('fallback not-a-full-number'); return
        cid, tag = '%x@a22x' % random.getrandbits(64), '%x' % random.getrandbits(32)
        first_route = ['<sip:[%s]:%d;lr>' % (ims.pcscf, ims.p_ps)] + ims.routes
        target = 'tel:' + number
        local_identity = ims.identity  # The From and P-Preferred-Identity of this dialog.
        invite_port, invite_security = ims.pc, ims.server
        self.rang = False

        def req(method, uri, n, extra='', body='', to_tag='', route=None, branch=None):
            # CANCEL and a non-2xx ACK share the original INVITE transaction's top Via.
            port = invite_port if branch is not None else ims.pc
            security = invite_security if branch is not None else ims.server
            initial_ack = method == 'ACK' and branch is not None
            require = '' if method == 'CANCEL' or initial_ack else 'Proxy-Require: sec-agree\r\nRequire: sec-agree\r\n'
            return ('%s %s SIP/2.0\r\nVia: SIP/2.0/UDP [%s]:%d;branch=z9hG4bK%s;rport\r\nMax-Forwards: 70\r\n'
                    % (method, uri, ims.me, port, branch or '%x' % random.getrandbits(48)) +
                    ''.join('Route: %s\r\n' % r for r in (route or first_route)) +
                    'From: <%s>;tag=%s\r\nTo: <tel:%s>%s\r\nCall-ID: %s\r\nCSeq: %d %s\r\n'
                    % (local_identity, tag, number, ';tag=' + to_tag if to_tag else '', cid, n, method) +
                    'Contact: %s\r\n' % ims.contact() + extra +
                    'Security-Verify: %s\r\n%sUser-Agent: A22x Debian\r\n' % (security, require) +
                    ('Content-Type: application/sdp\r\n' if body else '') + 'Content-Length: %d\r\n\r\n%s' % (len(body), body))

        def reply(r, code=200, text='OK', extra='', body=''):
            ims.answer('SIP/2.0 %d %s\r\n' % (code, text) + ''.join('Via: %s\r\n' % v for v in hs(r, 'Via')) +
                       'From: %s\r\nTo: %s\r\nCall-ID: %s\r\nCSeq: %s\r\n' % (h(r, 'From'), h(r, 'To'), h(r, 'Call-ID'), h(r, 'CSeq')) +
                       extra + ('Content-Type: application/sdp\r\n' if body else '') + 'Content-Length: %d\r\n\r\n%s' % (len(body), body))

        def hang():
            self.cmds.poll(0)
            # A busy reply can arrive after the previous incoming offer has gone away.
            self.cmds.drop('call', 'answer', 'busy')
            c = self.cmds.take('hangup', 'quit')
            if c and c[0] == 'quit':
                self.stopping = True
            return self.stopping or bool(c)

        def other(r):
            """A request of another dialog during this call."""
            if r.split()[0] == 'INVITE':
                self.reply(r, 486, 'Busy Here')
            else:
                self.idle_request(r)

        sdp = ('v=0\r\no=- %d 1 IN IP6 %s\r\ns=-\r\nc=IN IP6 %s\r\nt=0 0\r\nm=audio %d RTP/AVP 116 96 111 110\r\nb=AS:49\r\n'
               'a=rtpmap:116 AMR-WB/16000/1\r\na=fmtp:116 mode-change-capability=2;max-red=0\r\n'
               'a=rtpmap:96 AMR/8000/1\r\na=fmtp:96 mode-change-capability=2;max-red=0\r\n'
               'a=rtpmap:111 telephone-event/16000\r\na=fmtp:111 0-15\r\na=rtpmap:110 telephone-event/8000\r\na=fmtp:110 0-15\r\n'
               'a=ptime:20\r\na=maxptime:240\r\na=sendrecv\r\n' % (ims.sdp_id, ims.me, ims.me, co.RTP))
        branch = '%x' % random.getrandbits(48)
        invite = req('INVITE', target, 1,
                     'P-Preferred-Identity: <%s>\r\nP-Preferred-Service: urn:urn-7:3gpp-service.ims.icsi.mmtel\r\n' % local_identity +
                     'Accept-Contact: *;+g.3gpp.icsi-ref="urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel"\r\n' +
                     co.pani_header() + 'Supported: 100rel,timer\r\nSession-Expires: 1800\r\n' +
                     'Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS\r\n', sdp, branch=branch)
        t_start = elapsed()
        # the speech path is on by now (a22x-modemd starts it with the call), as stock has it on before the signalling
        while elapsed() - t_start < 0.7:
            if hang():
                say('ended local'); return
            time.sleep(0.05)
        media = delegated = False
        local_sdp = sdp
        try:
            co.call_list(number, 3); co.modem('1611', '03', 5)
            co.modem('1606', co.M['call_info'].replace('<local>', co.v6(ims.me))); co.modem('1612', '01')
            if not self.usable():
                say('fallback not-registered'); return
            ims.send(invite); t0 = elapsed(); sent, again = 1, 1.0
            final = None; heard = cancelled = stalled = hung = False; cseq = 1; remote = answer = None; d = {}
            t_cancel = 0.0; r = None
            def release(first=None):
                dialog = _LocallyEndedInvite(ims, cid, tag, branch, target, req, cseq, cancelled)
                self.ussi.local_release(dialog, heard, first)
                say('ended local')

            invite_deadline = time.monotonic() + 32  # 64*T1 for an unanswered INVITE
            rejected = False
            while not final:
                self.check_session()
                now = elapsed() - t0
                rejected = rejected or self.dialog_rejected(local_identity)
                local = hang()
                if local and not self.stopping and not rejected:
                    release()
                    return
                hung = local or hung or rejected
                if rejected and not heard and time.monotonic() >= invite_deadline:
                    say('ended failed:registration-rejected')
                    return
                # A hangup or rejection can arrive exactly on a retransmit tick.
                if not heard and not hung and now > again:
                    if sent >= 4:
                        say('ended failed:no-answer-from-network'); return
                    if not self.binding_loss and not self.usable():
                        raise SessionLost('the IMS session is gone')
                    ims.send(invite); sent += 1; again = now + 1.5
                if now > getattr(getattr(ims, 'voice_policy', None), 'ringback', 120) and not cancelled:
                    hung = True
                if heard and not cancelled and (hung or (not d and now > 10)):
                    # Until INVITE has a final answer, cancellation is ambiguous.
                    cancelled = True
                    stalled = not hung
                    ims.send(req('CANCEL', target, 1, branch=branch))
                    t_cancel = time.monotonic()
                    log('no progress: CANCEL' if stalled else 'CANCEL sent')
                if hung and not heard and not rejected:
                    say('ended local'); return
                # Allow the original INVITE its full transaction timeout after
                # CANCEL (RFC 3261 §9.1). A delayed 2xx still needs ACK and BYE.
                cancel_wait = 32 if rejected or stalled else 6
                if cancelled and time.monotonic() - t_cancel >= cancel_wait:
                    if rejected:
                        say('ended failed:registration-rejected')
                    else:
                        say('ended failed:cancel-timeout' if stalled and not hung else 'ended local')
                    return
                r = self.ussi.read(ims, 0.3)
                if not r:
                    continue
                r = _outgoing_headers(r)
                if h(r, 'Call-ID') != cid:
                    if not r.startswith('SIP/2.0'):
                        other(r)
                    continue
                if not r.startswith('SIP/2.0'):
                    m = r.split()[0]; body = body_of(r)
                    if m == 'UPDATE' and body:
                        local_sdp = vi.answer_sdp(ims, body, True)
                        reply(r, extra='Contact: %s\r\n' % ims.contact(), body=local_sdp)
                        remote, answer = co.sdp_remote(r) or remote, body
                    elif m != 'ACK':
                        reply(r)
                    continue
                if not re.fullmatch(r'1[ \t]+INVITE', h(r, 'CSeq')):
                    continue
                # A hangup may have arrived while receive() was waiting.
                # Process it before publishing progress or starting media.
                if not rejected and hang():
                    release(r)
                    return
                heard = True; st = status(r); log('%.1f s SIP %d' % (now, st))
                try:
                    remote_tag = _tag(_one(r, 'To'))
                except ValueError:
                    remote_tag = ''
                if remote_tag and st < 300:
                    rr = [x.strip() for v in hs(r, 'Record-Route') for x in v.split(',')]
                    c = re.search(r'<([^>]+)>', h(r, 'Contact'))
                    d.update({'tag': remote_tag, 'route': list(reversed(rr)) or None, 'uri': c.group(1) if c else target})
                if co.sdp_remote(r):
                    remote, answer = co.sdp_remote(r), body_of(r)
                if st == 183 and not self.rang and not rejected:
                    say('progress')
                if st == 180 and not self.rang and not rejected:
                    self.rang = True; co.call_list(number, 4); say('ringing')
                if 100 < st < 200 and h(r, 'RSeq') and 'rseq%s' % h(r, 'RSeq') not in d:
                    d['rseq%s' % h(r, 'RSeq')] = 1; cseq += 1
                    ims.send(req('PRACK', d.get('uri', target), cseq, 'RAck: %s 1 INVITE\r\n' % h(r, 'RSeq'), to_tag=d.get('tag', ''), route=d.get('route')))
                if st >= 200:
                    final = st
                    if st >= 300:                      # the ACK of a refusal belongs to the INVITE's transaction
                        ims.send(req('ACK', target, 1, to_tag=remote_tag, branch=branch))
            if rejected:
                if 200 <= final < 300:
                    ims.send(req('ACK', d['uri'], 1, to_tag=d['tag'], route=d['route']))
                    ims.send(req('BYE', d['uri'], cseq + 1, to_tag=d['tag'], route=d['route']))
                say('ended failed:registration-rejected')
                return
            if final != 200 or not remote:
                log('final answer', final)
                if final == 200:                       # answered without a media description: leave the call
                    ims.send(req('ACK', d['uri'], 1, to_tag=d['tag'], route=d['route']))
                    ims.send(req('BYE', d['uri'], cseq + 1, to_tag=d['tag'], route=d['route'])); say('ended failed:no-media'); return
                # A late busy, decline or unavailable response wins over the
                # no-progress timer. A completed stall cancellation is distinct.
                if stalled and not hung and not self.rang and final == 487:
                    say('ended failed:no-progress'); return
                if hung:
                    say('ended local'); return
                say('ended ' + ENDED.get(final, 'failed:%d' % final)); return
            ack = req('ACK', d['uri'], 1, to_tag=d['tag'], route=d['route']); ims.send(ack)
            if cancelled or hung:                      # answered in the moment of hanging up
                ims.send(req('BYE', d['uri'], cseq + 1, to_tag=d['tag'], route=d['route'])); say('ended local'); return
            media = True
            self.rang = True      # a 200 can arrive without a prior 180; CS must not redial
            co.media_start(ims, *remote, body=answer); co.call_list(number, 1)
            say('active'); t_talk = elapsed()
            if self.multi_enabled:
                try:
                    first = _Leg(False, invite, r, number, local_identity, local_sdp, answer, cseq=cseq,
                                 ack=ack, local_routes=first_route)
                    group = _MultiVoice(self, first)
                except (ValueError, StopIteration, IndexError):
                    idle_observation('IMS additional dialog unsupported primary')
                else:
                    delegated = True
                    return group.run()
            se = re.match(r'(\d+)(?:.*refresher=(\w+))?', h(r, 'Session-Expires') or '')
            refresh_at = t_talk + int(se.group(1)) / 2 if se and se.group(2) == 'uac' else None
            while True:
                self.check_session()
                rejected = self.dialog_rejected(local_identity)
                if hang() or rejected:
                    idle_observation('MO release', 'registration' if rejected else 'local',
                                     'mono_ms', int(time.monotonic() * 1000))
                    cseq += 1
                    try:
                        ims.request(req('BYE', d['uri'], cseq, to_tag=d['tag'], route=d['route']), timeout=2)
                    except RuntimeError as e:
                        log('BYE:', type(e).__name__)
                    say('ended failed:registration-rejected' if rejected else 'ended local'); return
                if refresh_at and elapsed() > refresh_at:
                    cseq += 1; refresh_at = elapsed() + int(se.group(1)) / 2
                    ims.send(req('UPDATE', d['uri'], cseq, 'Supported: timer\r\nSession-Expires: %s;refresher=uac\r\n' % se.group(1), to_tag=d['tag'], route=d['route']))
                packet = self.ussi.read(ims, 0.3)
                if not packet:
                    continue
                r = _outgoing_headers(packet)
                if r.startswith('BYE '):
                    verdict = _outgoing_bye(r, cid, tag, d['tag'])
                    syntax = 'expanded' if r != packet else 'standard'
                    result = 'matched' if verdict else 'other' if verdict is False else 'invalid'
                    idle_observation('MO BYE', result, syntax, 'mono_ms', int(time.monotonic() * 1000))
                    if verdict is None:
                        continue
                    if not verdict:
                        try:
                            reply(r, 481, 'Call/Transaction Does Not Exist')
                        except (OSError, RuntimeError, ValueError):
                            idle_observation('MO other BYE response unavailable')
                        continue
                    # A lost response must not keep an already released call on the screen.
                    try:
                        reply(r)
                    except (OSError, RuntimeError, ValueError):
                        idle_observation('MO BYE response unavailable')
                    say('ended remote')
                    idle_observation('MO release remote mono_ms', int(time.monotonic() * 1000))
                    return
                if h(r, 'Call-ID') != cid:
                    if not r.startswith('SIP/2.0'):
                        other(r)
                    continue
                if r.startswith('SIP/2.0'):
                    if h(r, 'CSeq') == '1 INVITE' and status(r) == 200:
                        ims.send(ack)                  # our ACK was lost
                    continue
                m = r.split()[0]; body = body_of(r)
                if m in ('INVITE', 'UPDATE'):
                    extra = 'Contact: %s\r\n' % ims.contact()
                    if h(r, 'Session-Expires'):
                        extra += 'Require: timer\r\nSession-Expires: %s\r\n' % h(r, 'Session-Expires')
                    if body:
                        reply(r, extra=extra, body=vi.answer_sdp(ims, body, True))
                        new = co.sdp_remote(r)
                        if new and new != remote and not re.search(r'^a=(sendonly|inactive)', body, re.M):
                            remote, answer = new, body
                            co.media_start(ims, *remote, body=answer)
                    else:
                        reply(r, extra=extra)
                elif m != 'ACK':
                    reply(r)
        finally:
            if not delegated:
                if media:
                    co.media_stop()
                else:
                    co.modem('1612', '00')
                co.call_list(number, None)
            log('call over after %.0f s' % (elapsed() - t_start))

    # -- the loop
    def step(self, timeout=None):
        """One turn: a command, the registration's upkeep, a request from the network. Waits in select (no polling)."""
        self.cmds.poll(0)
        if self.stopping or self.cmds.take('quit'):
            raise Stop()
        extension = self.cmds.take('multi')
        if extension == ('multi', 'enable'):
            self.multi_enabled = True
            say('multi ready')
        c = self.cmds.take('call', 'hangup', 'answer', 'busy')
        if c and c[0] == 'call':
            _, report = outgoing_command(c[1])
            self.ussi.control(in_call=True)
            if self.usable():
                self.ready_since = None  # The outgoing dialog takes over the reader.
                try:
                    self.outgoing(c[1])
                except SessionLost:
                    report('ended failed:session-lost')
                    if self.registered:
                        self.lost('session-lost')
                except Exception as e:
                    log('call:', type(e).__name__)
                    report('ended failed:%s' % type(e).__name__)
                    self.lost('error')
            else:
                report('fallback not-registered')
            return
        try:
            self.upkeep()
        except Exception as e:
            log('upkeep:', type(e).__name__)
        if timeout is None:
            if self.cs_return_until is not None:
                timeout = min(CHECK, max(0.1, self.cs_return_until - elapsed()))
            elif self.registered and vars(self.ims).get('refresh_exchange') is not None:
                timeout = CHECK  # The pending transaction supplies its own earlier deadline below.
            elif self.binding_loss:
                timeout = min(CHECK, max(0, self.notify_until - elapsed()))
            else:
                timeout = min(CHECK, max(0.1, self.refresh_at - elapsed())) if self.registered else CHECK / 2
        if self.subscription is not None and self.binding_loss is None and self.cs_return_until is None:
            timeout = min(timeout, max(0, self.subscription.deadline - elapsed()))
        self.ussi.control()
        timeout = self.ussi.timeout(timeout)
        listening = self.registered or self.binding_loss is not None
        esp = getattr(getattr(self.ims, 'esp', None), 'out', None) if listening else None
        sockets = [esp] if esp is not None else []
        if listening and 'refresh_exchange' in vars(self.ims) and hasattr(type(self.ims), 'read_sockets'):
            sockets = self.ims.read_sockets()
            timeout = self.ims.read_timeout(timeout)
        fds = ([] if self.cmds.closed else [self.cmds.fd]) + sockets
        wake = self.renewal_wake
        if wake is not None:
            # A just-expired alarm must remain readable across the gap between
            # upkeep and select. Never rearm a consumed deadline in the past.
            if (not self.registered or self.binding_loss is not None
                    or self.refresh_at >= self.valid_until
                    or vars(self.ims).get('refresh_exchange') is not None):
                wake.plan(None)
            elif elapsed() < self.refresh_at:
                wake.plan(self.refresh_at)
            if self.cs_return_until is not None and wake.waiting_for_radio:
                timeout = min(timeout, 1)
            if wake.fd is not None and wake.due is not None:
                fds.append(wake.fd)
        queued = listening and getattr(self.ims, 'has_pending', lambda: False)()
        if self.cmds.queue:
            # Unknown or stale commands must not keep select spinning.
            self.cmds.queue = [c for c in self.cmds.queue if c[0] in ('quit', 'call')]
            if self.cmds.queue:
                return
        if not queued:
            if self.ready_since is not None:
                # Check that the old reader is still ready now, before waiting for a later event.
                timeout = 0
            try:
                ready = select.select(fds, [], [], timeout)[0] if fds else (time.sleep(timeout) or [])
            except (OSError, ValueError):
                if self.registered:
                    self.lost('error')
                return
        if not queued and wake is not None and wake.fd is not None and wake.fd in ready:
            wake.consume()
            if len(ready) == 1:
                # Keep command and SIP input priority when they arrive together.
                try:
                    self.upkeep()
                except Exception as e:
                    log('upkeep:', type(e).__name__)
        source = 'pending' if queued else tuple(fd for fd in sockets if fd in ready)
        if self.ready_since is not None and self.ready_since[1] != source:
            self.ready_since = None
        if source:
            if self.binding_loss is None and not self.usable():
                # Leave the packet queued. Radio state may catch up just after an arrival.
                # Wait on the control descriptor so a readable ESP socket cannot busy-loop.
                if self.ready_since is None:
                    self.ready_since = (elapsed(), source)
                    idle_observation('idle radio wait', 'pending' if queued else 'socket')
                self.cmds.poll(READY_RADIO_RECHECK)
                return
            if self.ready_since is not None:
                # This interval belongs to the service, not to an identified SIP request.
                waited = elapsed() - self.ready_since[0]
                self.ready_since = None
                idle_observation('idle radio resumed ms', round(1000 * waited))
            try:
                r = self.ussi.read(self.ims, 0.05)
                if r and self.binding_loss and r.startswith('INVITE '):
                    self.reply(r, 480, 'Temporarily Unavailable')
                elif r and not r.startswith('SIP/2.0'):
                    self.idle_request(r)
            except SessionLost:
                say('ended failed:session-lost')
                if self.registered:
                    self.lost('session-lost')
            except Exception as e:
                import traceback
                where = ' '.join('%s:%d' % (os.path.basename(f.filename), f.lineno)
                                 for f in traceback.extract_tb(e.__traceback__)[-6:])
                log('request error at:', type(e).__name__, where)
                say('ended failed:%s' % type(e).__name__)
                self.lost('error')
                log('request:', type(e).__name__)

    def run(self):
        try:
            while True:
                self.step()
        except Stop:
            pass
        finally:
            if self.renewal_wake is not None:
                self.renewal_wake.close()
            self.deregister()


def main():
    global ctl
    ctl = os.fdopen(os.dup(1), 'w')
    try:
        if os.path.getsize(LOG) > 1 << 20:
            os.unlink(LOG)
    except OSError:
        pass
    fd = os.open(LOG, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    os.dup2(fd, 1); os.dup2(fd, 2); sys.stdout = sys.stderr = os.fdopen(fd, 'w', buffering=1)
    log('a22x-ims started')

    service = Service()
    service.renewal_wake = RegistrationWake()

    def stop(*a):
        service.stopping = True
    signal.signal(signal.SIGTERM, stop)
    try:
        service.run()
    except Exception as e:
        import traceback
        log('service error:', type(e).__name__,
            ' '.join('%s:%d' % (os.path.basename(f.filename), f.lineno) for f in traceback.extract_tb(e.__traceback__)[-5:]))
        say('unregistered crashed')
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
