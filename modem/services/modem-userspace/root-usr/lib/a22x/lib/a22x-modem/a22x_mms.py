"""A22x MMS. Resolve home profiles, admit a dedicated link and recognise WAP Push.

All data comes from the current SIM's trusted system databases and the bearer owner.
No modem commands, requests to an MMSC, APN writes or routing changes are made here.
"""
from dataclasses import dataclass
from ipaddress import ip_address
from pathlib import Path
import re
from urllib.parse import urlsplit
from xml.etree import ElementTree as ET

MMS_APN_TYPE = 1 << 3  # MMBearerApnType.MMS
WAP_PUSH = 2948
MMS_CONTENT_TYPE = b'application/vnd.wap.mms-message'
MAX_GROUP_SPAN_NS = 1800 * 10**9
MAX_LIFETIME = 15  # The bearer owner must reconfirm the dedicated context.


class Unavailable(ValueError):
    """Fixed diagnostic codes only, safe even for profiles requiring authentication."""


def require(condition, reason):
    if not condition:
        raise Unavailable(reason)


def _hostname(value):
    if not value or len(value) > 253:
        return False
    try:
        addr = ip_address(value)
        addr = getattr(addr, 'ipv4_mapped', None) or addr
        if addr.is_loopback or addr.is_unspecified or addr.is_multicast or addr.is_link_local:
            return False
    except ValueError:
        if re.fullmatch(r'[0-9.]+', value) or value.lower().split('.')[-1] == 'localhost':
            return False
        return all(re.fullmatch(r'[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?', label)
                   for label in value.split('.'))
    return True


def _endpoint(value, proxy):
    require(isinstance(value, str) and re.fullmatch(r'[!-~]+', value)
            and len(value) <= 2048 and '\\' not in value, 'bad_endpoint')
    try:
        url = urlsplit('//' + value if proxy else value)
        host = url.hostname
        port = url.port
    except ValueError:
        raise Unavailable('bad_endpoint') from None
    require(_hostname(host) and url.username is None and url.password is None and
            not url.fragment and (port is None or 1 <= port <= 65535) and
            not url.netloc.endswith(':'), 'bad_endpoint')
    if proxy:
        require(not url.scheme and not url.path and not url.query, 'bad_proxy')
    else:
        require(url.scheme in ('http', 'https') and host != 'mms.invalid', 'bad_mmsc')
    return value


@dataclass(frozen=True, repr=False)
class Profile:
    home: str
    apn: str
    mmsc: str
    proxy: str
    protocol: str
    combined: bool

    def settings(self):
        return {'MMS_APN': self.apn, 'CarrierMMSC': self.mmsc, 'CarrierMMSProxy': self.proxy or 'NULL'}


def _entry(home, apn, mmsc, proxy='', protocol='', *, combined=False):
    require(isinstance(apn, str) and 0 < len(apn) <= 99 and _hostname(apn)
            and ':' not in apn and not re.fullmatch(r'[0-9.]+', apn), 'bad_apn')
    require(protocol in ('', 'IP', 'IPV6', 'IPV4V6'), 'unknown_protocol')
    return Profile(home, apn, _endpoint(mmsc, False), _endpoint(proxy, True) if proxy else '',
                   protocol or 'unspecified', combined)


def _gsm_candidates(home, tree):
    for gsm in tree.iter('gsm'):
        if not any(n.get('mcc') == home[:3] and n.get('mnc') == home[3:]
                   for n in gsm.findall('network-id')):
            continue
        for row in gsm.findall('apn'):
            use = row.find('usage')
            if use is None or use.get('type') not in ('mms', 'mms-internet-hipri', 'mms-internet-hipri-fota'):
                continue
            require(not (row.findtext('username') or row.findtext('password')
                         or row.find('authentication') is not None), 'authentication_required')
            require(row.findtext('mmsc'), 'missing_mmsc')
            require(len(row.findall('mmsc')) == 1 and len(row.findall('mmsproxy')) <= 1
                    and len(row.findall('usage')) == 1, 'ambiguous_settings')
            yield _entry(home, row.get('value'), row.findtext('mmsc'), row.findtext('mmsproxy', ''),
                         combined=use.get('type') != 'mms')


def _android_candidates(home, tree, roaming):
    for row in tree.iter('apn'):
        if row.get('mcc') != home[:3] or row.get('mnc') != home[3:]:
            continue
        uses = {field.strip().lower() for field in row.get('type', '').split(',')}
        enabled = row.get('carrier_enabled', 'true').lower()
        if 'mms' not in uses or enabled in ('0', 'false'):
            continue
        require(enabled in ('true', '1'), 'unknown_availability')
        require(not (uses & {'ims', 'emergency', '*'}), 'mixed_role')
        require(not any(row.get(k) for k in ('mvno_type', 'mvno_match_data', 'carrier_id',
                                             'network_type_bitmask', 'bearer_bitmask', 'bearer')),
                'unresolved_qualifier')
        require(not (row.get('user') or row.get('password')
                     or row.get('authtype', '-1') not in ('-1', '0')), 'authentication_required')
        proxy, port = row.get('mmsproxy', ''), row.get('mmsport', '')
        if port:
            require(proxy and re.fullmatch(r'[0-9]{1,5}', port), 'bad_proxy')
            if ':' in proxy and not proxy.startswith('['):
                require(_hostname(proxy), 'bad_proxy')
                proxy = '[' + proxy + ']'
            proxy += ':' + port
        protocol = row.get('roaming_protocol' if roaming else 'protocol', '').upper()
        yield _entry(home, row.get('apn'), row.get('mmsc'), proxy, protocol, combined='default' in uses)


def _xml(path):
    if path is None:
        return None
    try:
        with Path(path).open('rb') as f:
            data = f.read((16 << 20) + 1)
    except FileNotFoundError:
        return None
    except OSError:
        raise Unavailable('unreadable_database') from None
    require(len(data) <= (16 << 20), 'database_size')
    try:
        return ET.fromstring(data)
    except ET.ParseError:
        raise Unavailable('malformed_database') from None


def select_profile(home, *, providers=None, apns=None, roaming=False):
    """Prefer MBPI's explicit MMS entries, then fall back to Android-style XML.

    Never use a visited network as a proxy for SIM ownership. Refuse ambiguous
    choices, unsupported qualifiers and profiles that need credentials.
    """
    require(isinstance(home, str) and re.fullmatch(r'[0-9]{5,6}', home), 'missing_home')
    require(type(roaming) is bool, 'unknown_roaming')
    primary = _xml(providers)
    choices = set(_gsm_candidates(home, primary)) if primary is not None else set()
    if not choices:
        fallback = _xml(apns)
        if fallback is not None:
            choices = set(_android_candidates(home, fallback, roaming))
    require(choices, 'no_profile')
    require(len(choices) == 1, 'ambiguous_profile')
    return choices.pop()


@dataclass(eq=False, frozen=True, repr=False)
class Request:
    """One opaque request per ready SIM generation. Compare by object identity."""
    profile: Profile
    roaming: bool


@dataclass(frozen=True, repr=False)
class Family:
    address: str
    prefix: int
    dns: tuple = ()
    gateway: str = ''

    def validate(self, version):
        require(type(self.prefix) is int and 0 <= self.prefix <= (32 if version == 4 else 128),
                'bad_prefix')
        require(isinstance(self.dns, tuple) and len(self.dns) <= 3, 'bad_dns')
        for raw in (self.address, *self.dns, *((self.gateway,) if self.gateway else ())):
            require(isinstance(raw, str) and '%' not in raw, 'bad_address')
            try:
                addr = ip_address(raw)
            except ValueError:
                raise Unavailable('bad_address') from None
            require(addr.version == version and not (addr.is_multicast or addr.is_unspecified
                    or addr.is_loopback), 'bad_address')


@dataclass(frozen=True, repr=False)
class Context:
    """Only for confirmed driver events. No numeric CID is assumed for MMS."""
    request: Request
    cid: int
    interface: str
    apn: str
    expires_at: float
    slot: int
    role: str
    confirmed: bool
    isolated_routes: bool
    v4: Family | None = None
    v6: Family | None = None

    def validate(self, request, now, internet, ims):
        require(request is self.request and isinstance(request, Request), 'stale_request')
        require(type(self.slot) is int and self.slot == 0 and self.role == 'mms', 'wrong_role')
        require(self.confirmed is True and self.isolated_routes is True, 'not_ready')
        require(type(self.expires_at) in (float, int) and 0 < self.expires_at - now <= MAX_LIFETIME,
                'expired_context')
        # Current A22x maps CID 1 to Internet and CID 3 to IMS. A 0x000102
        # session event while Internet is up triggers pdn_restart() in the driver.
        require(type(self.cid) is int and 4 <= self.cid <= 255, 'reserved_session')
        require(isinstance(self.interface, str) and re.fullmatch(r'[a-zA-Z0-9_-][a-zA-Z0-9_.-]{0,14}', self.interface)
                and self.interface not in (internet, ims, 'lo'), 'reserved_interface')
        require(isinstance(self.apn, str) and self.apn.lower() == request.profile.apn.lower(), 'wrong_apn')
        require(self.v4 is not None or self.v6 is not None, 'no_address')
        required = request.profile.protocol
        if required in ('IP', 'IPV6'):
            require((self.v4 is not None) == (required == 'IP') and
                    (self.v6 is not None) == (required == 'IPV6'), 'wrong_family')
        for config, version in ((self.v4, 4), (self.v6, 6)):
            if config is not None:
                require(isinstance(config, Family), 'bad_family')
                config.validate(version)


@dataclass(frozen=True, repr=False)
class PushPart:
    sender: bytes
    source_port: int
    dcs: int
    ref: tuple | None
    count: int
    part: int
    content: bytes


def push_part(raw):
    """Recognise only complete 8-bit SMS-DELIVER parts on the WAP Push port.

    The saved SIPC envelope has a six-byte prefix. The following field
    includes the service centre and one TPDU. Other SMS keep their old path.
    """
    if not isinstance(raw, bytes) or len(raw) < 8 or len(raw) < 6 + raw[5]:
        return None
    field = raw[6:6 + raw[5]]
    if not field or field[0] > 12:
        return None
    pdu = field[1 + field[0]:]
    if len(pdu) < 13 or (pdu[0] & 0x43) != 0x40 or not 1 <= pdu[1] <= 20:
        return None
    index = 3 + (pdu[1] + 1) // 2
    if len(pdu) < index + 11 or pdu[index] != 0:
        return None
    dcs = pdu[index + 1]
    if dcs & 0xac != 4 and dcs & 0xfc != 0xf4:
        return None
    length = pdu[index + 9]
    ud = pdu[index + 10:]
    if not 1 <= length <= 140 or len(ud) != length:
        return None
    end = 1 + ud[0]
    if end >= length:
        return None
    i, ref, count, part, port = 1, None, 1, 1, None
    while i < end:
        if i + 2 > end or i + 2 + ud[i+1] > end:
            return None
        kind, size = ud[i:i+2]
        data = ud[i+2:i+2+size]
        i += 2 + size
        if kind == 5:
            if port is not None or size != 4 or int.from_bytes(data[:2], 'big') != WAP_PUSH:
                return None
            port = int.from_bytes(data[2:], 'big')
        elif kind == 4:
            return None
        elif kind in (0, 8):
            if ref is not None or size != (3 if kind == 0 else 4):
                return None
            ref = (kind, int.from_bytes(data[:-2], 'big'))
            count, part = data[-2:]
            if not 1 <= part <= count:
                return None
        else:
            # Unknown tags, including proprietary formatting, stay with the
            # existing SMS path until the complete header layout is verified.
            return None
    if port is None:
        return None
    return PushPart(pdu[1:index], port, dcs, ref, count, part, ud[end:])


def _uintvar(buf, index):
    value = 0
    for _ in range(5):
        if index >= len(buf):
            return None
        octet = buf[index]
        value = (value << 7) | (octet & 0x7f)
        index += 1
        if octet < 128:
            return value, index
    return None


def _mms_media(header):
    if not header:
        return False
    if header[0] < 32:
        # General form. Only the declared media value may supply the type.
        pair = _uintvar(header, 1) if header[0] == 31 else (header[0], 1)
        if not pair or not 1 <= pair[0] <= len(header) - pair[1]:
            return False
        header = header[pair[1]:pair[1]+pair[0]]
    return (header[0] == 0xbe or header.lower().startswith(MMS_CONTENT_TYPE + b'\0'))


def is_mms_push(payload):
    """WSP push envelope and MMS message kind. mmsd-tng decodes the MMS body."""
    if not isinstance(payload, bytes) or len(payload) < 7 or payload[1] != 6:
        return False
    pair = _uintvar(payload, 2)
    if not pair:
        return False
    length, start = pair
    body = start + length
    if length <= 0 or body + 3 > len(payload) or not _mms_media(payload[start:body]):
        return False
    return payload[body:body+2] in (b'\x8c\x82', b'\x8c\x86')  # Notification.ind or Delivery.ind


def messages(rows):
    """Reassemble after removing every UDH. Drop no file on failure.

    One call covers fresh files for exactly one SIM generation. Different
    senders, port pairs, DCS and reference widths never share a group.
    """
    groups = {}
    for file, metadata, chunk, timestamp_ns in rows:
        key = (chunk.sender, chunk.source_port, chunk.dcs, chunk.ref, chunk.count,
               file if chunk.ref is None else None)
        groups.setdefault(key, []).append((file, metadata, chunk, timestamp_ns))
    for group in groups.values():
        times = [entry[3] for entry in group]
        if max(times) - min(times) > MAX_GROUP_SPAN_NS:
            continue
        chunks = {}
        for file, metadata, chunk, _ in group:
            if chunk.part in chunks and chunks[chunk.part] != chunk.content:
                break  # An ambiguous reference must never join two different messages.
            chunks[chunk.part] = chunk.content
        else:
            if len(chunks) != group[0][2].count:
                continue
            ordered = sorted(group, key=lambda x: x[2].part)
            payload = b''.join(chunks[i] for i in sorted(chunks))
            if is_mms_push(payload):
                yield [item[0] for item in ordered], ordered[0][1], payload


class Bridge:
    """Optional D-Bus publisher for a driver-owned, already routed MMS context.

    The radio backend initiates begin() and confirms publish() in the daemon's
    main loop. Neither operation is exposed to D-Bus clients. Without a verified
    backend the normal SMS, IMS and data paths remain in effect.
    """
    def __init__(self, owner, *, mm, modem, bearer, variant, properties, interfaces,
                 internet, ims, connected_state, clock):
        self.owner = owner
        self.mm, self.modem, self.primary = mm, modem, bearer
        self.V, self.props, self.interfaces = variant, properties, interfaces
        self.internet, self.ims, self.connected_state = internet, ims, connected_state
        self.clock = clock
        self.path = bearer.rsplit('/', 1)[0] + '/1'
        self.request = self.context = None
        self.sim_generation = None
        self.export_id = None
        self.held = {}
        self.old = set()

    def _registration(self):
        if not (self.owner.present and self.owner.session and self.owner.imsi_received and self.owner.home and
                getattr(self.owner, 'sim_prev', None) == 'READY' and self.owner.connected()):
            return None
        state = self.props[self.modem]
        modem = state[self.mm+'.Modem']
        slot = modem['Sim'].unpack()
        if (modem['State'].unpack() != self.connected_state or modem['UnlockRequired'].unpack() != 1
                or modem['PrimarySimSlot'].unpack() != 1 or slot == '/'
                or modem['SimSlots'].unpack() != [slot]):
            return None
        sim = self.props[slot][self.mm+'.Sim']
        if (not sim['Active'].unpack() or sim['OperatorIdentifier'].unpack() != self.owner.home
                or (self.request is not None and self.sim_generation is not sim['Imsi'])):
            return None
        network = state[self.mm+'.Modem.Modem3gpp']
        if network['PacketServiceState'].unpack() != 2:
            return None
        return {1: False, 5: True}.get(network['RegistrationState'].unpack())

    def _distinct_apn(self, selected):
        # mmsd-tng 2.6.3 compares APNs only, ignoring apn-type. Two names
        # matching the profile would leave selection dependent on list order.
        primary = self.props[self.primary][self.mm+'.Bearer']['Properties'].unpack().get('apn')
        return (not primary or (isinstance(primary, str) and primary.lower() != selected.apn.lower()))

    def begin(self, inbox, *, providers=None, apns=None):
        require(self.request is None, 'in_progress')
        roaming = self._registration()
        require(roaming is not None, 'sim_unavailable')
        selected = select_profile(self.owner.home, providers=providers, apns=apns, roaming=roaming)
        require(self._distinct_apn(selected), 'ambiguous_bearer')
        # Pre-existing files have no SIM generation tag. Never deliver them to
        # a freshly selected service, including a replacement SIM on the same PLMN.
        self.old = {p for p in inbox.glob('*.hex')}
        self.held = {p: stamp for p, stamp in self.held.items() if p in self.old}
        # Compare only the identity of the installed property, with no logging
        # or conversion of the subscriber identifier.
        slot = self.props[self.modem][self.mm+'.Modem']['Sim'].unpack()
        self.sim_generation = self.props[slot][self.mm+'.Sim']['Imsi']
        self.request = Request(selected, roaming)
        return self.request

    def _valid(self):
        return (self.request is not None and self.owner.home == self.request.profile.home
                and self._distinct_apn(self.request.profile)
                and self._registration() is self.request.roaming)

    def check(self):
        if self.request is not None and not self._valid():
            self.reset()
        elif self.context is not None and self.clock() >= self.context.expires_at:
            self._withdraw()
        return self.context is not None

    def _ip(self, family):
        v = self.V
        result = {'method': v('u', 0)}
        if family is not None:
            result = {'method': v('u', 2), 'address': v('s', family.address), 'prefix': v('u', family.prefix)}
            if family.gateway:
                result['gateway'] = v('s', family.gateway)
            for i, resolver in enumerate(family.dns, 1):
                result['dns'+str(i)] = v('s', resolver)
        return v('a{sv}', result)

    def _advertise(self):
        v = self.V
        paths = self.paths()
        capacity = 2 if self.context is not None else 1
        self.owner.update(self.modem, self.mm+'.Modem', Bearers=v('ao', paths),
                          MaxBearers=v('u', capacity), MaxActiveBearers=v('u', capacity))

    def publish(self, link):
        """Publish only a fresh confirmation. An old callback cannot replace a new session."""
        require(isinstance(link, Context) and link.request is self.request and self.request is not None,
                'stale_request')
        self.check()
        require(self._valid(), 'sim_unavailable')
        if self.context is not None and type(link.expires_at) in (float, int):
            require(link == self.context or link.expires_at > self.context.expires_at, 'stale_confirmation')
        try:
            link.validate(self.request, self.clock(), self.internet, self.ims)
            if self.context is not None:
                require((self.context.cid, self.context.interface) == (link.cid, link.interface), 'link_changed')
        except Unavailable:
            self.reset()
            raise
        iface = self.mm+'.Bearer'
        v = self.V
        props = dict(Interface=v('s', link.interface), Connected=v('b', True),
                     Ip4Config=self._ip(link.v4), Ip6Config=self._ip(link.v6),
                     Properties=v('a{sv}', {'apn': v('s', self.request.profile.apn),
                                           'apn-type': v('u', MMS_APN_TYPE)}))
        if self.context is not None:
            self.owner.update(self.path, iface, **props)
            self.context = link
            return
        require(self.path not in self.props, 'path_in_use')
        # Defaults for optional properties. Never copy addresses or identity
        # from the ordinary data bearer to a secondary bearer.
        props.update(ConnectionError=v('(ss)', ('', '')), Suspended=v('b', False),
                     Multiplexed=v('b', False), Stats=v('a{sv}', {}), ReloadStatsSupported=v('b', False),
                     IpTimeout=v('u', 20), BearerType=v('u', 1), ProfileId=v('i', -1))
        self.props[self.path] = {iface: props}
        try:
            self.export_id = self.owner.export(self.path, iface, self.interfaces[iface])
            require(bool(self.export_id), 'export_failed')
        except Exception:
            self.props.pop(self.path, None)
            self.export_id = None
            self.reset()
            raise
        self.context = link
        self._advertise()

    def reset(self):
        if self.request is None and self.context is None:
            return
        self.request = self.sim_generation = None
        self.old.clear()
        self._withdraw()

    def _withdraw(self):
        self.context = None
        # Withdrawing an unconsumed WAP object leaves its stored source intact.
        for path, obj in list(self.owner.sms.items()):
            if obj.get('mms'):
                self.owner.sms.pop(path)
                self.owner.sms_list()
                self.owner.emit(self.modem, self.mm+'.Modem.Messaging', 'Deleted', self.V('(o)', (path,)))
                self.owner.remove(path)
        if self.export_id is not None:
            self.owner.update(self.path, self.mm+'.Bearer', Connected=self.V('b', False))
            self._advertise()
            self.owner.bus.unregister_object(self.export_id)
            self.props.pop(self.path, None)
            self.export_id = None

    def paths(self):
        result = [self.primary] if self.owner.connected() else []
        if self.context is not None and result:
            result.append(self.path)
        return result

    def reserved(self, path, iface, method, args):
        """Never forward an MMS-specific action to the default data connection."""
        if iface == self.mm+'.Bearer':
            return path != self.primary
        if iface not in (self.mm+'.Modem', self.mm+'.Modem.Simple'):
            return False
        if method in ('Disconnect', 'DeleteBearer'):
            return bool(args and args[0] not in ('/', self.primary))
        if method in ('Connect', 'CreateBearer') and args:
            values = args[0]
            role = values.get('apn-type', 0)
            if type(role) is int and role & MMS_APN_TYPE:
                return True
            return bool(self.request and not self.request.profile.combined and
                        isinstance(values.get('apn'), str) and
                        values['apn'].lower() == self.request.profile.apn.lower())
        return False

    def forget(self, files):
        for path in files:
            self.held.pop(path, None)
            self.old.discard(path)

    def collect(self, incoming, path, metadata, raw):
        if self.request is None and path not in self.held:
            return False
        chunk = push_part(raw)
        if chunk is None:
            return False
        st = path.stat()
        stamp = (st.st_dev, st.st_ino, st.st_mtime_ns, st.st_size)
        if self.request is None:
            return self.held.get(path) == stamp
        self.held[path] = stamp
        if path not in self.old and self.context is not None:
            incoming.append((path, metadata, chunk, st.st_mtime_ns))
        return True

    def deliver(self, incoming):
        if incoming and self.check():
            for files, first, payload in messages(incoming):
                self.owner.sms_received(files, first, '', data=payload)
