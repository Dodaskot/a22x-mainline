#!/usr/bin/env python3
"""a22x-ims: the phone's VoLTE service (D13), started and spoken to by a22x-modemd.

It stays registered in IMS while the phone is on LTE (re-registering before the registration runs out), tells the
modem the registration state as stock Android does (1608 and the frames around it), takes calls to the phone that come
over IMS, and makes calls over the same registration. Without a registration (2G, no IMS session, refusals) calls go the
ordinary way: a22x-modemd decides that from the lines below.

stdin, one command per line:  call NUMBER | answer | hangup | busy | quit
stdout, one event per line:   registered | unregistered WHY | incoming NUMBER |
                              progress | ringing | active | ended WHY | fallback WHY     (the current call)
"fallback": the outgoing call did not reach anybody over IMS; the caller dials it the ordinary way.
SIP outline and the modem's verdicts go to /run/a22x-ims.txt (root only); SIP messages carry identities, so they are
never written out in full. The service waits in select() between events: no polling while idle (standby current)."""
import math, os, random, re, select, signal, sys, tempfile, time
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import ims as I_                      # noqa: E402  (tests replace I_.Ims)
import call_out as co                 # noqa: E402  (tests replace the modem functions)
import volte_in as vi                 # noqa: E402

LOG = '/run/a22x-ims.txt'
MARK = '/var/lib/a22x-modem/volte-registered'
STATE = '/sys/kernel/debug/a22x_sms/state'
ALIAS = '/sys/class/net/a22x1/ifalias'
IF_INET6 = '/proc/net/if_inet6'
EXPIRES = 7200                  # asked for; the network's 200 OK says what it grants
RETRY = [30, 60, 120, 300, 600, 900]
CHECK = 10.0                    # seconds between looks at LTE and the IMS session while idle
READY_RADIO_RECHECK = 0.1        # only while an ESP packet is queued and the radio gate is closed
CS_RETURN_GRACE = 45.0          # keep the bound ESP socket across a short CS excursion on the same PDN
RING_MAX = 120                  # an unanswered incoming call is given up (the network normally cancels it first)
# final answers after which the ordinary way is tried, unless the other phone has rung already
FALLBACK = {380, 403, 408, 415, 420, 421, 488, 500, 501, 502, 503, 504, 580, 606}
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
    """(P-CSCF, our global address) of the IMS session, or None; read from files, no helper processes."""
    import ipaddress
    try:
        with open(ALIAS) as alias, open(IF_INET6) as ifaddrs:
            words = alias.read().split()
            lines = ifaddrs.readlines()
        for line in lines:
            f = line.split()
            if len(f) >= 6 and f[5] == 'a22x1' and f[3] == '00' and len(words) >= 2:
                a = f[0]
                return words[1], str(ipaddress.IPv6Address(':'.join(a[i:i + 4] for i in range(0, 32, 4))))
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


class Service:
    def __init__(self, cmds=None):
        self.cmds = cmds or Commands()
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

    def usable(self):
        deadline = self.valid_until if self.cs_return_until is None else self.cs_return_until
        return (self.registered and elapsed() < deadline
                and on_lte() and ims_session() == self.session)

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
        if self.marker.current and self.ims:
            removed = False
            try:
                removed = on_lte() and self.session == ims_session() and self.ims.deregister()
            except Exception as e:
                log('deregister:', type(e).__name__)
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
        try:
            co.modem('1608', '000000000602')
            if why == 'stopped':
                co.modem('1611', '02', 5)
        except Exception as e:
            log('modem:', type(e).__name__)
        self.fails += 1
        self.retry_at = elapsed() + RETRY[min(self.fails - 1, len(RETRY) - 1)]
        pending = self.marker.prior or self.marker.current or os.path.exists(MARK)
        log('unregistered:', why, 'marker pending' if pending else 'clear')

    def deregister(self):
        if self.binding_loss:
            self.finish_binding_loss()
        elif self.registered or self.ims:
            self.lost('stopped')

    def upkeep(self):
        """Registered while on LTE with an IMS session; re-registered in time; again after the session changed."""
        self.marker.expire_prior()
        now = elapsed()
        if self.binding_loss:
            if elapsed() < self.notify_until and ims_session() == self.session and on_lte():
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
                if (ims_session() != self.session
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
        if self.binding_loss:
            if time.monotonic() - self.checked >= 5:
                self.checked = time.monotonic()
                if not on_lte() or ims_session() != self.session:
                    raise SessionLost('the IMS session is gone')
            return
        self._advance_refresh()
        if not self.registered:
            raise SessionLost('registration expired')
        self.tick_reg_events()
        if time.monotonic() - self.checked < 5:
            return
        self.checked = time.monotonic()
        if not on_lte() or ims_session() != self.session:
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
        ack_received = False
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
                while self.cmds.take('call'):
                    say('fallback incoming-collision')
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
                r = ims.receive(0.3)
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
                        remote, st['our'] = new_remote, answer
                        qos_ready = ('a=curr:qos local sendrecv' in answer.splitlines()
                                     and 'a=curr:qos remote sendrecv' in answer.splitlines())
                    response = self.reply(r, 200, 'OK', contact if (m == 'UPDATE' or body) else '', answer)
                    if m == 'PRACK':
                        del pending[key]
                        prack_replies[txn] = response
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
            if st['state'] == 'talking' and self.registered:
                self.bye(invite, tag)
            raise
        finally:
            report_offer(invite, offer_wall, offer_boot, st, hundred_rel, preconditions)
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
            self.cmds.drop('call', 'answer')
            c = self.cmds.take('hangup', 'busy', 'quit')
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
        media = False
        try:
            co.call_list(number, 3); co.modem('1611', '03', 5)
            co.modem('1606', co.M['call_info'].replace('<local>', co.v6(ims.me))); co.modem('1612', '01')
            if not self.usable():
                say('fallback not-registered'); return
            ims.send(invite); t0 = elapsed(); sent, again = 1, 1.0
            final = None; heard = cancelled = stalled = hung = False; cseq = 1; remote = answer = None; d = {}
            t_cancel = 0.0; r = None; tt = None
            invite_deadline = time.monotonic() + 32  # 64*T1 for an unanswered INVITE
            rejected = False
            while not final:
                self.check_session()
                now = elapsed() - t0
                rejected = rejected or self.dialog_rejected(local_identity)
                hung = hang() or hung or rejected
                if rejected and not heard and time.monotonic() >= invite_deadline:
                    say('ended failed:registration-rejected')
                    return
                if not heard and now > again and (not rejected or sent < 4):          # UDP: the INVITE again until anything answers
                    if sent >= 4:
                        say('ended local' if hung else 'fallback no-answer-from-network'); return
                    if not self.binding_loss and not self.usable():
                        raise SessionLost('the IMS session is gone')
                    ims.send(invite); sent += 1; again = now + 1.5
                if now > getattr(getattr(ims, 'voice_policy', None), 'ringback', 120) and not cancelled:
                    hung = True
                if heard and not d and now > 10 and not cancelled:     # accepted by the network, nothing comes of it
                    ims.send(req('CANCEL', target, 1, branch=branch)); cancelled = stalled = True; t_cancel = time.monotonic(); log('no progress: CANCEL')
                if hung and heard and not cancelled:
                    ims.send(req('CANCEL', target, 1, branch=branch)); cancelled = True; t_cancel = time.monotonic(); log('CANCEL sent')
                if hung and not heard and not rejected:
                    say('ended local'); return
                # Allow the original INVITE its full transaction timeout after
                # CANCEL (RFC 3261 §9.1). A delayed 2xx still needs ACK and BYE.
                cancel_wait = 32 if rejected else (3 if stalled else 6)
                if cancelled and time.monotonic() - t_cancel >= cancel_wait:
                    if rejected:
                        say('ended failed:registration-rejected')
                    else:
                        say('fallback no-progress' if stalled and not hung else 'ended local')
                    return
                r = ims.receive(0.3)
                if not r:
                    continue
                if h(r, 'Call-ID') != cid:
                    if not r.startswith('SIP/2.0'):
                        other(r)
                    continue
                if not r.startswith('SIP/2.0'):
                    m = r.split()[0]; body = body_of(r)
                    if m == 'UPDATE' and body:
                        reply(r, extra='Contact: %s\r\n' % ims.contact(), body=vi.answer_sdp(ims, body, True))
                        remote, answer = co.sdp_remote(r) or remote, body
                    elif m != 'ACK':
                        reply(r)
                    continue
                if not h(r, 'CSeq').endswith('INVITE'):
                    continue
                heard = True; st = status(r); log('%.1f s SIP %d' % (now, st))
                tt = re.search(r'tag=([^;>\s]+)', h(r, 'To'))
                if tt and st < 300:
                    rr = [x.strip() for v in hs(r, 'Record-Route') for x in v.split(',')]
                    c = re.search(r'<([^>]+)>', h(r, 'Contact'))
                    d.update({'tag': tt.group(1), 'route': list(reversed(rr)) or None, 'uri': c.group(1) if c else target})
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
                        ims.send(req('ACK', target, 1, to_tag=tt.group(1) if tt else '', branch=branch))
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
                if stalled and not hung:
                    say('fallback no-progress'); return
                if cancelled or hung:
                    say('ended local'); return
                if final in FALLBACK and not self.rang:
                    say('fallback answer-%d' % final); return
                say('ended ' + ENDED.get(final, 'failed:%d' % final)); return
            ack = req('ACK', d['uri'], 1, to_tag=d['tag'], route=d['route']); ims.send(ack)
            if cancelled or hung:                      # answered in the moment of hanging up
                ims.send(req('BYE', d['uri'], cseq + 1, to_tag=d['tag'], route=d['route'])); say('ended local'); return
            media = True
            self.rang = True      # a 200 can arrive without a prior 180; CS must not redial
            co.media_start(ims, *remote, body=answer); co.call_list(number, 1)
            say('active'); t_talk = elapsed()
            se = re.match(r'(\d+)(?:.*refresher=(\w+))?', h(r, 'Session-Expires') or '')
            refresh_at = t_talk + int(se.group(1)) / 2 if se and se.group(2) == 'uac' else None
            while True:
                self.check_session()
                rejected = self.dialog_rejected(local_identity)
                if hang() or rejected:
                    cseq += 1
                    try:
                        ims.request(req('BYE', d['uri'], cseq, to_tag=d['tag'], route=d['route']), timeout=2)
                    except RuntimeError as e:
                        log('BYE:', type(e).__name__)
                    say('ended failed:registration-rejected' if rejected else 'ended local'); return
                if refresh_at and elapsed() > refresh_at:
                    cseq += 1; refresh_at = elapsed() + int(se.group(1)) / 2
                    ims.send(req('UPDATE', d['uri'], cseq, 'Supported: timer\r\nSession-Expires: %s;refresher=uac\r\n' % se.group(1), to_tag=d['tag'], route=d['route']))
                r = ims.receive(0.3)
                if not r:
                    continue
                if h(r, 'Call-ID') != cid:
                    if not r.startswith('SIP/2.0'):
                        other(r)
                    continue
                if r.startswith('SIP/2.0'):
                    if h(r, 'CSeq') == '1 INVITE' and status(r) == 200:
                        ims.send(ack)                  # our ACK was lost
                    continue
                m = r.split()[0]; body = body_of(r)
                if m == 'BYE':
                    reply(r); say('ended remote'); return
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
        c = self.cmds.take('call', 'hangup', 'answer', 'busy')
        if c and c[0] == 'call':
            if self.usable():
                self.ready_since = None  # The outgoing dialog takes over the reader.
                try:
                    self.outgoing(c[1])
                except SessionLost:
                    say('fallback session-lost' if not self.rang else 'ended failed:session-lost')
                    if self.registered:
                        self.lost('session-lost')
                except Exception as e:
                    log('call:', type(e).__name__)
                    say('ended failed:%s' % type(e).__name__)
                    self.lost('error')
            else:
                say('fallback not-registered')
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
                r = self.ims.receive(0.05)
                if r and self.binding_loss and r.startswith('INVITE '):
                    self.reply(r, 480, 'Temporarily Unavailable')
                elif r and not r.startswith('SIP/2.0'):
                    self.idle_request(r)
            except SessionLost:
                say('ended failed:session-lost')
                if self.registered:
                    self.lost('session-lost')
            except Exception as e:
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
        log('service error:', type(e).__name__)
        say('unregistered crashed')
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
