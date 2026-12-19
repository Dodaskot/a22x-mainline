"""Own-contact observations from RFC 3680 §§5.1–5.2. One instance per SIP dialog.

The caller authenticates the NOTIFY and checks its dialog and media type.
Only explicit transitions naming this contact can yield "lost". Never log XML,
contact URIs, addresses-of-record or registrar-supplied identifiers.
"""
from enum import Enum
import ipaddress
import re
import xml.etree.ElementTree as ET


NS = '{urn:ietf:params:xml:ns:reginfo}'
MAX_BYTES = 65536
MAX_ROWS = 256
ACTIVE_EVENTS = {'registered', 'created', 'refreshed', 'shortened'}
ENDED_EVENTS = {'expired', 'deactivated', 'probation', 'unregistered', 'rejected'}
NETWORK_DEREGISTRATION = {'deactivated', 'rejected', 'unregistered'}
SIP_URI = re.compile(r'(sips?):([^@<>\s]+)@(\[[0-9a-f:.]+\]|[a-z0-9.-]+)'
                     r'(?::([0-9]{1,5}))?([;?][^<>\s]*)?', re.I | re.ASCII)


class BindingDetail(Enum):
    """Diagnostic only. This closed vocabulary must never contain a peer value."""
    CONTENT_TYPE = 'content-type'
    EMPTY = 'empty'
    DOCUMENT = 'document'
    INVALID_ROW = 'invalid-row'
    PARTIAL = 'partial'
    NO_ROWS = 'full-no-rows'
    AOR_FORMAT = 'full-aor-format'
    AOR_PARAMS = 'full-aor-params'
    AOR_OTHER = 'full-aor-other'
    AOR_MIXED = 'full-aor-mixed'
    NO_CONTACT = 'full-no-contact'
    URI_FORMAT = 'full-uri-format'
    URI_PARAMS = 'full-uri-params'
    URI_PORT = 'full-uri-port'
    URI_OTHER = 'full-uri-other'
    URI_MIXED = 'full-uri-mixed'


def uri_key(value):
    """Conservative equality for the SIP AOR and Contact formats D13 emits."""
    m = SIP_URI.fullmatch(value)
    if not m:
        return None
    scheme, user, host, port, params = m.groups()
    if host.startswith('['):
        try:
            host = str(ipaddress.IPv6Address(host[1:-1]))
        except ValueError:
            return None
    if port is not None and not 0 < int(port) <= 65535:
        return None
    return scheme.lower(), user, host.lower(), port, params


def _suffix_shape(tail):
    """Classify only unambiguous forms. Never log names or values from the URI."""
    if not tail or len(tail) > 1024 or not tail.isascii() or re.search(r'%(?![\da-fA-F]{2})', tail):
        return 'params-format'
    params, sep, query = tail.partition('?')
    transport = extra = False
    if params:
        if not params.startswith(';'):
            return 'params-format'
        for field in params[1:].split(';'):
            if not re.fullmatch(r"[\w.!~*'()%+:&$/\[\]-]+(?:=[\w.!~*'()%+:&$/\[\]-]+)?", field):
                return 'params-format'
            name, eq, _ = field.partition('=')
            if name.lower() == 'transport':
                if transport or not eq:
                    return 'params-format'
                transport = True
            else:
                extra = True
    if sep and any(not re.fullmatch(r"[\w.!~*'()%+:$/\[\]-]+=[\w.!~*'()%+:$/\[\]-]*", item)
                   for item in query.split('&')):
        return 'params-format'
    return '-'.join(label for label, present in
                    (('transport', transport), ('params', extra), ('query', sep)) if present)


def _miss_shape(actual, expected):
    """Report only structural differences. Never use these hints for matching."""
    if actual is None:
        return 'format'
    if actual[:4] == expected[:4]:
        if expected[4] is None and (actual[4] or '').lower() == ';transport=udp':
            return 'udp'
        return _suffix_shape(actual[4]) if expected[4] is None else 'params'
    if actual[:3] == expected[:3] and actual[4] == expected[4]:
        if actual[3] is None:
            return 'absent'
        if expected[3] is not None and int(actual[3]) == int(expected[3]):
            return 'decimal'
        return 'port'
    return 'other'


def parse_document(body):
    if not isinstance(body, (str, bytes)) or len(body) > MAX_BYTES:
        raise ValueError()
    if isinstance(body, bytes):
        body = body.decode('utf-8')
    if len(body.encode('utf-8')) > MAX_BYTES or '\x00' in body or '<!DOCTYPE' in body:
        raise ValueError()
    root = ET.fromstring(body)
    version = root.get('version', '')
    scope = root.get('state')
    if (root.tag != NS + 'reginfo' or not re.fullmatch(r'[0-9]{1,10}', version)
            or int(version) > 0xffffffff
            or scope not in ('full', 'partial')):
        raise ValueError()
    return int(version), scope, root


class RegInfo:
    def __init__(self, aor, contact_uri):
        self.aor = uri_key(aor)
        self.contact = uri_key(contact_uri)
        if self.aor is None or self.contact is None:
            raise ValueError('unsupported registration URI')
        self.version = None
        self.synced = False
        self.active = set()
        self.binding_event = None
        self.detail = None
        self.profile = None

    def apply(self, body):
        """Return active, lost, unknown, resync or unchanged; defer actions to caller."""
        self.binding_event = None
        self.detail = None
        self.profile = None
        try:
            version, scope, root = parse_document(body)
        except (ValueError, ET.ParseError):
            self.detail = BindingDetail.DOCUMENT
            return 'unknown'
        try:
            if self.version is not None and version <= self.version:
                return 'unchanged'
            rows = set() if scope == 'full' else self.active.copy()
            events, missing, shapes = self._update(rows, root)
        except (ValueError, ET.ParseError):
            self.detail = BindingDetail.INVALID_ROW
            return 'unknown'
        if scope == 'partial' and (not self.synced or version != self.version + 1):
            self.detail = BindingDetail.PARTIAL
            self.synced = False
            self.version = version
            self.active.clear()
            return 'resync'
        self.synced, self.version, self.active = True, version, rows
        if not events:
            if any(shapes):
                # Only this document. A partial update is never a full inventory.
                active, ended = ('+'.join(sorted(group)) or 'none' for group in shapes)
                self.profile = f'scope={scope} active={active} ended={ended}'
            if scope == 'full':
                self.detail = missing
            return 'unknown' if scope == 'full' else 'unchanged'
        if rows and events <= ACTIVE_EVENTS:
            self.binding_event = 'active'
        elif not rows and len(events) == 1 and events <= NETWORK_DEREGISTRATION:
            self.binding_event = next(iter(events))
        return 'active' if rows else 'lost'

    def _update(self, rows, root):
        events = set()
        aor_misses, uri_misses = set(), set()
        shapes = (set(), set())
        own_registration = False
        registrations = set()
        for reg in root.findall(NS + 'registration'):
            rid = reg.get('id')
            reg_state = reg.get('state')
            if (not rid or len(rid) > 256 or rid in registrations or not reg.get('aor')
                    or reg_state not in ('init', 'active', 'terminated')):
                raise ValueError()
            registrations.add(rid)
            aor = uri_key(reg.get('aor'))
            if aor != self.aor:
                if aor is None:
                    aor_misses.add(BindingDetail.AOR_FORMAT)
                elif aor[:4] == self.aor[:4]:
                    aor_misses.add(BindingDetail.AOR_PARAMS)
                else:
                    aor_misses.add(BindingDetail.AOR_OTHER)
                continue
            if own_registration:
                raise ValueError()
            own_registration = True
            ids = set()
            for entry in reg.findall(NS + 'contact'):
                cid, state, event = entry.get('id'), entry.get('state'), entry.get('event')
                uris = entry.findall(NS + 'uri')
                if (not cid or len(cid) > 256 or cid in ids or len(uris) != 1
                        or len(uris[0]) or not (uris[0].text or '').strip()):
                    raise ValueError()
                ids.add(cid)
                if state == 'active' and event in ACTIVE_EVENTS and reg_state == 'active':
                    active = True
                elif state == 'terminated' and event in ENDED_EVENTS:
                    active = False
                else:
                    raise ValueError()
                required = {'shortened': 'expires', 'probation': 'retry-after'}.get(event)
                if required and not re.fullmatch(r'[0-9]{1,20}', entry.get(required, '')):
                    raise ValueError()
                endpoint = uri_key(uris[0].text.strip())
                if endpoint != self.contact:
                    if (rid, cid) in rows:
                        raise ValueError()
                    shapes[0 if active else 1].add(_miss_shape(endpoint, self.contact))
                    if endpoint is None:
                        uri_misses.add(BindingDetail.URI_FORMAT)
                    elif endpoint[:4] == self.contact[:4]:
                        uri_misses.add(BindingDetail.URI_PARAMS)
                    elif endpoint[:3] == self.contact[:3] and endpoint[4] == self.contact[4]:
                        uri_misses.add(BindingDetail.URI_PORT)
                    else:
                        uri_misses.add(BindingDetail.URI_OTHER)
                    continue
                # Section 5.1.1.7 admits only active or terminated registrations
                # for network deregistration. Keep other observations inconclusive.
                events.add(event if reg_state in ('active', 'terminated') else 'unknown')
                if active:
                    rows.add((rid, cid))
                else:
                    rows.discard((rid, cid))
        if len(rows) > MAX_ROWS:
            raise ValueError()
        if own_registration:
            missing = (BindingDetail.URI_MIXED if len(uri_misses) > 1
                       else next(iter(uri_misses), BindingDetail.NO_CONTACT))
        else:
            missing = (BindingDetail.AOR_MIXED if len(aor_misses) > 1
                       else next(iter(aor_misses), BindingDetail.NO_ROWS))
        return events, missing, shapes
