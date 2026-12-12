"""Nonblocking, protected SIP subscription to our registration. No raw messages in logs."""
from collections import deque
import math
import re
import secrets

from ims import headers as long_headers, matches_response, status
from reginfo import BindingDetail, RegInfo


DEFAULT_LIFE = 600000
TIMER_F = 32
REASONS = {200: 'OK', 400: 'Bad Request', 415: 'Unsupported Media Type',
           481: 'Subscription Does Not Exist', 489: 'Bad Event', 500: 'Server Internal Error'}


COMPACT = {'Via': 'v', 'From': 'f', 'To': 't', 'Contact': 'm', 'Call-ID': 'i',
           'Event': 'o', 'Content-Type': 'c', 'Content-Length': 'l'}


def headers(message, key):
    # Preserve the order of a chain with mixed full and compact Via names.
    name = re.escape(key)
    if key in COMPACT:
        pattern = rf'^(?:{name}|{COMPACT[key]}):[ \t]*([^\r\n]*)'
        return [v.strip() for v in re.findall(pattern, message.partition('\r\n\r\n')[0], re.I | re.M)]
    return long_headers(message, key)


def header(message, key):
    return next(iter(headers(message, key)), '')


def uri(value):
    """Select a safe SIP name-addr, preserving its URI parameters."""
    if any(ord(c) < 32 or ord(c) == 127 for c in value):
        return ''
    match = re.fullmatch(r'[^<>]*<(sip:[^\s<>,]+)>[^<>]*', value, re.I)
    if match:
        return match[1]
    return value if re.fullmatch(r'sip:[^\s<>,]+', value, re.I) else ''


def param(value, key):
    # URI parameters within angle brackets are not header parameters.
    value = value.rsplit('>', 1)[-1]
    match = re.search(r'(?:^|;)\s*' + key + r'\s*=\s*([^;,\s]+)', value, re.I)
    return match[1] if match else ''


def num(value):
    return int(value) if re.fullmatch(r'[0-9]{1,10}', value) and int(value) < 2**31 else None


class Subscription:
    def __init__(self, ims, aor, observe=None):
        self.ims = ims
        self.observe = observe
        self.aor = uri(aor)
        self.address = uri(ims.contact())
        target = getattr(getattr(ims, 'voice_policy', None), 'subscription', None)
        self.desired = target if type(target) is int and 60 <= target <= 604800 else DEFAULT_LIFE
        self.failures = 0
        self.cached = deque(maxlen=64)
        # Service consumes this only after handle() has answered the NOTIFY.
        # A new subscription dialog can still describe the same lost binding.
        self.loss_event = None
        self.loss_reported = False
        self.not_before = 0
        self._reset(0 if self.aor and self.address else math.inf)

    def _reset(self, at):
        self.call_id = ''
        self.local_tag = ''
        self.remote_tag = ''
        self.remote = ''
        self.routes = []
        self.pending = ''
        self.next_action = at
        self.stop_at = math.inf
        self.expires_at = math.inf
        self.notify_due = math.inf
        self.last_seq = -1
        self.seq = 0
        self.notify_life = False
        self.lease_cap = math.inf
        self.previous_end = math.inf
        self.resync_at = math.inf
        try:
            self.report = RegInfo(self.aor, self.address)
        except ValueError:
            self.report = None
            self.next_action = math.inf
        self.direction = 'unknown'
        self.media_reported = False
        self.last_profile = None

    def _detail(self, reason):
        if self.observe and isinstance(reason, BindingDetail):
            try:
                self.observe('reg-event binding detail ' + reason.value)
            except Exception:
                # Optional diagnosis cannot affect SIP state or retransmissions.
                pass

    @property
    def deadline(self):
        return min(self.next_action, self.stop_at, self.expires_at, self.notify_due)

    def _retry(self, now, minimum=0):
        self.failures = min(self.failures + 1, 5)
        self.not_before = max(self.not_before, now + minimum)
        self._reset(max(self.not_before, now + 30 * 2**(self.failures - 1)))

    def _request(self, expires):
        if not self.call_id:
            self.call_id = secrets.token_hex(16) + '@a22x'
            self.local_tag = secrets.token_hex(8)
        self.seq += 1
        target = self.remote if self.remote_tag else self.aor
        routes = self.routes if self.remote_tag else list(self.ims.routes)
        if routes:
            first = uri(routes[0].strip())
            if not first:
                raise ValueError('invalid route')
            if not re.search(r';lr(?:[;?=]|$)', first, re.I):
                routes = list(routes[1:]) + ['<' + target + '>']
                target = first
        lines = [
            'SUBSCRIBE ' + target + ' SIP/2.0',
            f'Via: SIP/2.0/UDP [{self.ims.me}]:{self.ims.ps};branch=z9hG4bK{secrets.token_hex(12)};rport',
            'Max-Forwards: 70', f'From: <{self.aor}>;tag={self.local_tag}',
            f'To: <{self.aor}>' + (';tag=' + self.remote_tag if self.remote_tag else ''),
            'Call-ID: ' + self.call_id, f'CSeq: {self.seq} SUBSCRIBE',
            'Contact: <' + self.address + '>', 'Event: reg', 'Accept: application/reginfo+xml',
            f'Expires: {expires}', 'P-Preferred-Identity: <' + self.aor + '>',
        ]
        for route in routes:
            if not uri(route.strip()):
                raise ValueError('invalid route')
            lines.append('Route: ' + route.strip())
        if getattr(self.ims, 'server', ''):
            lines += ['Security-Verify: ' + self.ims.server, 'Require: sec-agree', 'Proxy-Require: sec-agree']
        return '\r\n'.join(lines + ['Content-Length: 0', '', ''])

    def tick(self, now):
        if now < self.deadline:
            return
        if now >= min(self.stop_at, self.notify_due, self.expires_at):
            self._retry(now)
            return
        try:
            started = not self.pending
            if started:
                self.previous_end = self.expires_at
                self.pending = self._request(self.desired)
                self.lease_cap = now + self.desired
                self.notify_life = False
                self.resync_at = math.inf
                self.interval = 0.5
                self.stop_at = now + TIMER_F
                self.notify_due = now + TIMER_F
            self.ims.send(self.pending)
            if started and self.observe:
                self.observe('reg-event SUBSCRIBE started')
        except (OSError, ValueError):
            self._retry(now)
            return
        self.next_action = now + self.interval
        self.interval = min(4.0, self.interval * 2)

    def _lifetime(self, now, life):
        self.expires_at = min(self.lease_cap, now + life)
        self.lease_cap = self.expires_at
        life = max(0, self.expires_at - now)
        # TS 24.229 schedules before expiry. Very short grants must not spin.
        self.refresh_at = now + max(.5, max(life / 2, life - 600))
        if not self.pending:
            self.next_action = max(self.not_before, self.refresh_at)

    def _final(self, response, now, code):
        if not self.pending or not matches_response(self.pending, response):
            return
        if self.observe:
            self.observe(f'reg-event SUBSCRIBE final {code}')
        different_fork = self.remote_tag and param(header(response, 'To'), 'tag') != self.remote_tag
        self.pending = ''
        self.stop_at = self.next_action = math.inf
        if 200 <= code < 300:
            life = num(header(response, 'Expires'))
            # An early NOTIFY already established the dialogue and may shorten its life.
            if life is not None and not different_fork and (not self.notify_life or now + life < self.lease_cap):
                self._lifetime(now, min(self.desired, life))
            elif self.notify_life:
                self.next_action = max(self.not_before, self.refresh_at)
            elif self.notify_due == math.inf:
                self._retry(now)
            self.next_action = min(self.next_action, self.resync_at)
            return
        temporary_refresh_error = (self.remote_tag and now < self.previous_end and code not in
                                   (404, 405, 410, 416, 480, 481, 482, 483, 484, 485, 489, 501, 604))
        if temporary_refresh_error:
            self.stop_at = self.notify_due = math.inf
            self.expires_at = self.lease_cap = self.previous_end
            if code == 423:
                self.desired = max(self.desired, num(header(response, 'Min-Expires')) or 0)
            delay = num(header(response, 'Retry-After').split(';')[0]) or 30
            self.not_before = self.next_action = now + delay
        elif code in (403, 405, 489, 501):
            self._reset(math.inf)
        elif code == 423:
            life = num(header(response, 'Min-Expires'))
            if life is not None and life > self.desired:
                self.desired = life
                self._reset(now + 1)
            else:
                self._retry(now)
        else:
            self._retry(now, num(header(response, 'Retry-After').split(';')[0]) or 0)

    def _answer(self, req, code):
        lines = [f'SIP/2.0 {code} {REASONS[code]}']
        lines.extend('Via: ' + v for v in headers(req, 'Via'))
        lines.extend('Record-Route: ' + v for v in headers(req, 'Record-Route') if code == 200)
        for key in ('From', 'To', 'Call-ID', 'CSeq'):
            lines.append(key + ': ' + header(req, key))
        if code == 200:
            lines.append('Contact: <' + self.address + '>')
        if code == 415:
            lines.append('Accept: application/reginfo+xml')
        try:
            self.ims.answer('\r\n'.join(lines + ['Content-Length: 0', '', '']))
        except OSError:
            # The notifier retransmits the same UDP transaction. Call state is independent.
            pass

    def handle(self, msg, now):
        code = status(msg)
        call_id = header(msg, 'Call-ID')
        if code:
            if not self.call_id or call_id != self.call_id or not header(msg, 'CSeq').endswith(' SUBSCRIBE'):
                return False
            if code >= 200:
                self._final(msg, now, code)
            return True
        if not msg.startswith('NOTIFY '):
            return False
        package = header(msg, 'Event')
        if package.split(';')[0].strip().lower() != 'reg':
            return False
        local = param(header(msg, 'To'), 'tag')
        remote = param(header(msg, 'From'), 'tag')
        sequence = re.fullmatch(r'(\d{1,10})\s+NOTIFY', header(msg, 'CSeq'))
        seq = num(sequence[1]) if sequence else None
        transaction = (call_id, local, remote, seq, param(header(msg, 'Via'), 'branch'))
        if any(tx == transaction and now < end for tx, end in self.cached):
            self._answer(msg, 200)
            return True
        if (not self.call_id or call_id != self.call_id or local != self.local_tag or not remote
                or (self.remote_tag and remote != self.remote_tag) or param(package, 'id')):
            self._answer(msg, 481)
            return True
        if seq is None or seq <= self.last_seq:
            self._answer(msg, 400 if seq is None else 500)
            return True
        ss = header(msg, 'Subscription-State')
        state = ss.split(';')[0].lower().strip()
        to = uri(header(msg, 'Contact'))
        if state not in ('active', 'pending', 'terminated') or (state != 'terminated' and not to):
            self._answer(msg, 400)
            return True
        body = msg.partition('\r\n\r\n')[2]
        # A duplicated dialog/event header or a truncated datagram cannot
        # establish authority for an operation on a live registration.
        single = ('Call-ID', 'From', 'To', 'CSeq', 'Event', 'Subscription-State',
                  'Content-Type', 'Content-Length')
        lengths = headers(msg, 'Content-Length')
        if (any(len(headers(msg, name)) > 1 for name in single) or
                (lengths and num(lengths[0]) != len(body.encode('utf-8')))):
            self._answer(msg, 400)
            return True
        if body and header(msg, 'Content-Type').split(';')[0].strip().lower() != 'application/reginfo+xml':
            self._answer(msg, 415)
            if not self.remote_tag and not self.media_reported:
                self.media_reported = True
                self._detail(BindingDetail.CONTENT_TYPE)
            return True
        first_notify = not self.remote_tag
        if first_notify:
            routes = [r.strip() for line in headers(msg, 'Record-Route') for r in line.split(',')]
            if any(not uri(r) for r in routes):
                self._answer(msg, 400)
                return True
            self.routes = routes
        self.remote_tag, self.last_seq = remote, seq
        if to:
            self.remote = to
        self._answer(msg, 200)
        self.cached.append((transaction, now + TIMER_F))
        self.notify_due = math.inf
        self.failures = 0
        verdict = self.report.apply(body) if body else 'unchanged'
        if body and state != 'pending' and self.report.binding_event is not None:
            if self.report.binding_event == 'active':
                self.loss_reported = False
            elif not self.loss_reported:
                self.loss_event = self.report.binding_event
                self.loss_reported = True
        if verdict in ('active', 'lost', 'unknown', 'resync'):
            self.direction = verdict if verdict in ('active', 'lost') else 'unknown'
        if first_notify and self.observe:
            self.observe('reg-event first matched NOTIFY; own binding ' + self.direction)
            if self.direction == 'unknown':
                self._detail(self.report.detail if body else BindingDetail.EMPTY)
        if self.direction != 'unknown':
            self.last_profile = None
        elif body and self.report.profile and self.report.profile != self.last_profile:
            self.last_profile = self.report.profile
            try:
                observer = getattr(self.ims, 'registration_observer', None)
                if observer:
                    observer('reg-event binding profile ' + self.last_profile)
            except Exception:
                pass
        if state == 'terminated':
            why = param(ss, 'reason').lower()
            delay = num(param(ss, 'retry-after')) or 0
            if why in ('rejected', 'noresource', 'invariant'):
                self._reset(math.inf)
            elif why in ('deactivated', 'timeout'):
                self._reset(now + 1)
            else:
                self._retry(now, delay)
            if verdict == 'lost':
                self.direction = 'lost'
        else:
            life = num(param(ss, 'expires'))
            if life is not None:
                self.notify_life = True
                self._lifetime(now, min(self.desired, life))
            if not self.pending and not math.isfinite(self.expires_at):
                self._retry(now)
                return True
            if verdict == 'resync':
                self.resync_at = now + 5
                if not self.pending:
                    self.next_action = min(self.next_action, self.resync_at)
        return True

    def close(self, now):
        if self.remote_tag:
            try:
                self.ims.send(self._request(0))
            except (OSError, ValueError):
                pass
        self._reset(math.inf)
