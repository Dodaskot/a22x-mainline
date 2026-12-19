"""Generate only synthetic in-memory rows for the Rust differential test.

No system databases, messages, devices, accounts, or network APIs are used.
The reference reads tiny synthetic XML files from a temporary directory.
"""
from dataclasses import replace
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from types import ModuleType, SimpleNamespace
from xml.sax.saxutils import quoteattr
import os
import sys

ROOT = Path(__file__).resolve().parents[3]
SOURCE = ROOT / 'modem-userspace/root-usr/lib/a22x/lib/a22x-modem/a22x_mms.py'
DATA = SOURCE.read_bytes()
if sha256(DATA).hexdigest() != '5de30b17bf2f858da83ae8ae73b860ace01f5f14efdd64ce6fde9f986903e0ba':
    raise RuntimeError('unqualified MMS reference')
mms = ModuleType('mms_reference')
sys.modules[mms.__name__] = mms
exec(compile(DATA, str(SOURCE), 'exec'), mms.__dict__)

HOME = '00101'
PORT = bytes([5, 4, 11, 132, 18, 52])
PUSH = bytes([1, 6, 1, 190, 140, 130, 0])


def emit(*values):
    print(*values, sep='\t')


def hx(text):
    return text.encode().hex()


def mutations(source, exhaustive=()):
    for length in range(len(source) + 1):
        yield source[:length]
    for i, original in enumerate(source):
        choices = range(256) if i in exhaustive else [0, 1, 2, 3, 5, 31, 127, 128, 255, original ^ 64]
        for value in choices:
            yield source[:i] + bytes([value]) + source[i + 1:]


def frame(header=PORT, payload=PUSH):
    field = bytes([0, 0x40, 2, 0x81, 0x21, 0, 4]) + bytes(7)
    field += bytes([len(header) + 1 + len(payload), len(header)]) + header + payload
    return bytes(5) + bytes([len(field)]) + field


def segment(index, payload):
    return frame(PORT + bytes([0, 3, 5, 2, index]), payload)


def chunks():
    for source in [frame(), segment(1, PUSH[:3]),
                   frame(bytes([8, 4, 2, 1, 2, 2]) + PORT, PUSH[3:]),
                   frame(PORT + PORT), frame(bytes([4, 2, 1, 2])), frame(PORT, bytes(134))]:
        for raw in mutations(source, [6, 7, 8, 12, 20, 21, 22]):
            part = mms.push_part(raw)
            expected = '-'
            if part:
                ref = '-' if part.ref is None else '%d,%d' % part.ref
                expected = ':'.join(map(str, (part.source_port, part.dcs, ref, part.count,
                                              part.part, part.content.hex())))
            emit('S', raw.hex(), expected)
    for encoded in [b'\xbe', b'\x01\xbe', b'\x1f\x01\xbe', b'\x1f\x80\x01\xbe',
                    b'\x00\xbe', b'application/vnd.wap.mms-message\0',
                    b'Application/Vnd.Wap.MMS-Message\0', b'text/plain\0']:
        source = bytes([3, 6, len(encoded)]) + encoded + bytes([140, 134, 1])
        for raw in mutations(source, [1, 2, 3, len(source) - 2]):
            emit('W', raw.hex(), int(mms.is_mms_push(raw)))


def groups():
    first = segment(1, PUSH[:3])
    second = segment(2, PUSH[3:])
    duplicate = segment(1, b'\x02\x06\x01')
    long = frame(PORT + bytes([8, 4, 0, 5, 2, 2]), PUSH[3:])
    span = mms.MAX_GROUP_SPAN_NS
    sets = [[first], [second], [second, first], [second, first, first], [first, duplicate, second],
            [long, first], [frame(), frame()], [second, frame(), first], [first, frame(PORT, b'bad')]]
    for offset in [10, 12, 26, 27]:
        other = bytearray(second)
        other[offset] ^= 1
        sets.append([first, bytes(other)])
    for parts in sets:
        for delta in [0, span, span + 1, -span, -span - 1]:
            rows = [(i, i, mms.push_part(raw), 0 if i == 0 else delta) for i, raw in enumerate(parts)]
            expected = ';'.join(','.join(map(str, files)) + ':' + payload.hex()
                                for files, first_metadata, payload in mms.messages(rows)
                                if first_metadata == files[0])
            emit('G', delta, ','.join(v.hex() for v in parts), expected)


def apn(**fields):
    attrs = dict(mcc='001', mnc='01', type='mms', apn='mms.test',
                 mmsc='https://carrier.example/submit', protocol='IP', roaming_protocol='IPV6')
    attrs.update(fields)
    return '<apn ' + ' '.join(k + '=' + quoteattr(v) for k, v in attrs.items() if v is not None) + '/>'


def profiles(folder):
    def candidate(db, xml, roaming=False, home=HOME):
        path = folder / 'profile.xml'
        path.write_text(xml, encoding='utf-8')
        try:
            profile = mms.select_profile(home, **{db: path}, roaming=roaming)
            expected = 'ok:' + hx('\x1f'.join([profile.home, profile.apn, profile.mmsc,
                                   profile.settings()['CarrierMMSProxy'], profile.protocol, str(int(profile.combined))]))
        except mms.Unavailable as error:
            expected = str(error)
        emit('P', db, hx(home), int(roaming), hx(xml), expected)

    for home in ['', '0010', HOME, '001001', '0010001', '00x01', '００１０１']:
        candidate('apns', apn(), home=home)
    variants = {
        'mcc': ['002', None], 'mnc': ['001', '02', None],
        'type': ['default,mms', ' MMS ', 'mms,ims', 'mms,emergency', 'mms,*', 'default', None],
        'carrier_enabled': ['false', '1', 'TRUE', '0', 'invalid'],
        'user': ['fixture'], 'password': ['fixture'], 'authtype': ['1', '0', '-1', ''],
        'mvno_type': ['x'], 'mvno_match_data': ['x'], 'carrier_id': ['x'],
        'network_type_bitmask': ['0'], 'bearer_bitmask': ['0'], 'bearer': ['0'],
        'apn': ['a', 'ABC-123', '1.2.3', '192.0.2.1', 'a.', '.a', '-a', 'x-', 'a..b',
                'a_b', 'a.localhost', 'a.' + 'b' * 63, 'a' * 64, 'a' * 50 + '.' + 'b' * 49, None],
        'protocol': ['ip', 'ipv6', 'ipv4v6', '', 'other'],
        'roaming_protocol': ['ip', 'IPV6', 'OTHER', None],
        'mmsc': [None, '', 'ftp://host', 'http://mms.invalid', 'http://localhost', 'http://a.localhost',
                 'https://carrier.example:65535', 'https://carrier.example:65536',
                 'http://carrier.example:', 'http://carrier.example:0', 'http://carrier.example:bad',
                 'http://carrier.example/a?b=1&c=2', 'http://carrier.example/path#fragment',
                 'http://u:p@carrier.example/path', 'http://carrier.example/a b',
                 'http://carrier.example/\\a', 'http://127.0.0.1', 'http://0.0.0.0',
                 'http://169.254.1.1', 'http://224.0.0.1', 'http://[::1]', 'http://[ff02::1]',
                 'http://[::ffff:127.0.0.1]', 'http://[2001:db8::1]:8080',
                 'http://a/' + 'a' * 2040, 'http://a/' + 'a' * 2039],
        'mmsproxy': ['proxy.example', '[2001:db8::1]:80', '127.0.0.1', 'proxy.example/path',
                     'proxy.example?x=y', 'u:p@proxy.example', 'proxy.example:', 'proxy.example:9000'],
        'mmsport': ['80', 'x'],
    }
    for key, values in variants.items():
        for value in values:
            candidate('apns', apn(**{key: value}), roaming=(key == 'roaming_protocol'))
    for proxy in ['2001:db8::1', '[2001:db8::1]', 'proxy.example', 'a:b', '192.0.2.2']:
        for port in ['80', '0', '65535', '65536', '000000', '-1', 'x']:
            candidate('apns', apn(mmsproxy=proxy, mmsport=port))
    for xml in ['<apns>' + apn() * 2 + '</apns>',
                '<apns>' + apn() + apn(apn='second.test') + '</apns>', '<x/>', '', '<x>',
                '<apns xmlns="urn:ignored">' + apn() + '</apns>', apn() + '<x/>']:
        candidate('apns', xml)

    usage = '<usage type="mms"/>'
    mmsc = '<mmsc>https://carrier.example/a</mmsc>'
    network = '<network-id mcc="001" mnc="01"/>'
    def gsm(body, net=network):
        return '<gsm><apn value="mms.test">' + body + '</apn>' + net + '</gsm>'
    for body in [usage + mmsc, usage, usage * 2 + mmsc, usage + mmsc * 2,
                 usage + mmsc + '<mmsproxy>x</mmsproxy>' * 2, usage + mmsc + '<authentication/>',
                 usage + mmsc + '<username>fixture</username>', usage + mmsc + '<password/>',
                 usage + mmsc + '<mmsproxy>proxy.example:8000</mmsproxy>',
                 usage + '<mmsc><![CDATA[https://carrier.example/]]>path</mmsc>',
                 usage + '<mmsc>https://carrier.example/&#x41;?a=1&amp;b=2</mmsc>',
                 usage.replace('mms', 'mms-internet-hipri') + mmsc,
                 usage.replace('mms', 'mms-internet-hipri-fota') + mmsc,
                 usage.replace('mms', 'internet') + mmsc]:
        candidate('providers', gsm(body))
    for dtd in ['serviceproviders.2.dtd', 'serviceproviders.dtd']:
        for quote in ['"', "'"]:
            declaration = f'<!DOCTYPE serviceproviders  SYSTEM {quote}{dtd}{quote}>'
            candidate('providers', declaration + '<serviceproviders>' + gsm(usage + mmsc) + '</serviceproviders>')
    for xml in [gsm(usage + mmsc) * 2, gsm(usage + mmsc) + gsm(usage),
                gsm(usage, network.replace('mnc="01"', 'mnc="02"')) + gsm(usage + mmsc)]:
        candidate('providers', '<serviceproviders>' + xml + '</serviceproviders>')


def contexts():
    profile = mms.Profile(HOME, 'mms.test', 'https://mms.example/submit', '', 'IP', False)
    request = mms.Request(profile, False)
    v4 = mms.Family('192.0.2.2', 24, ('192.0.2.53',), '192.0.2.1')
    link = mms.Context(request, 4, 'mms0', 'MMS.TEST', 1, 0, 'mms', True, True, v4)
    for key, values in {
        'cid': [0, 1, 2, 3, 4, 255, 256], 'interface': ['lo', 'data0', 'ims0', 'a', 'a.9', '-mms',
            '.mms', 'a/b', 'a b', 'é', 'x' * 15, 'x' * 16],
        'role': ['mms', 'ims', 'internet'], 'slot': [0, 1], 'apn': ['MMS.TEST', 'data.test'],
        'confirmed': [False, True], 'isolated_routes': [False, True], 'expires_at': [0, 1, 15, 16],
        'address': ['192.0.2.2', '0.0.0.0', '224.0.0.2', '169.254.1.1', '127.0.0.1', '::1', 'invalid'],
        'gateway': ['', '192.0.2.1', '127.0.0.1', '::', '192.0.2.1%zone'],
        'prefix': [0, 24, 32, 33], 'dns': [0, 1, 2, 3, 4]
    }.items():
        for value in values:
            if key in ['address', 'gateway', 'prefix', 'dns']:
                family_value = ('192.0.2.53',) * value if key == 'dns' else value
                test = replace(link, v4=replace(v4, **{key: family_value}))
            else:
                test = replace(link, **{key: value})
            expected = 'ok'
            try:
                test.validate(request, 0, 'data0', 'ims0')
            except mms.Unavailable as error:
                expected = str(error)
            emit('C', key, hx(str(value)), expected)


def bridge(folder):
    # Mirror the synthetic driver-side lifecycle. The owner exposes only
    # local variant values and an opaque generation witness.
    class Variant:
        def __init__(self, _signature, value):
            self.value = value

        def unpack(self):
            return self.value

    def v(value):
        return Variant('', value)

    state = {
        'modem': {'mm.Modem': {'Sim': v('sim'), 'State': v(11), 'UnlockRequired': v(1),
                                'PrimarySimSlot': v(1), 'SimSlots': v(['sim'])},
                  'mm.Modem.Modem3gpp': {'PacketServiceState': v(2), 'RegistrationState': v(1)}},
        'sim': {'mm.Sim': {'Active': v(True), 'OperatorIdentifier': v(HOME), 'Imsi': object()}},
        'b/0': {'mm.Bearer': {'Properties': v({'apn': 'data.test'})}},
    }
    def update(path, iface, **props):
        state[path][iface].update(props)
    owner = SimpleNamespace(present=True, session=True, imsi_received=True, home=HOME,
                            sim_prev='READY', connected=lambda: True, update=update,
                            export=lambda *args: 1, sms={}, bus=SimpleNamespace(unregister_object=lambda _: None))
    now = 0
    instance = mms.Bridge(owner, mm='mm', modem='modem', bearer='b/0', variant=Variant,
                          properties=state, interfaces={'mm.Bearer': None}, internet='data0',
                          ims='ims0', connected_state=11, clock=lambda: now)
    path = folder / 'bridge.xml'
    path.write_text(apn(), encoding='utf-8')
    trace = []
    def record():
        trace.append(''.join(map(lambda x: str(int(x)), [instance.request is not None,
            instance.context is not None, len(instance.paths()),
            instance.reserved('', 'mm.Modem.Simple', 'Connect', ({'apn': 'MMS.TEST'},)),
            instance.reserved('', 'mm.Modem', 'CreateBearer', ({'apn-type': 9},)),
            instance.reserved('', 'mm.Modem', 'Disconnect', ('b/1',))])))
    record()
    token = instance.begin(folder, apns=path)
    record()
    link = mms.Context(token, 4, 'mms0', 'mms.test', 4, 0, 'mms', True, True,
                       mms.Family('192.0.2.2', 24))
    instance.publish(link)
    record()
    instance.publish(replace(link, expires_at=5))
    record()
    try:
        instance.publish(link)
    except mms.Unavailable as error:
        trace.append(str(error))
    record()
    now = 5
    instance.check()
    record()
    instance.publish(replace(link, expires_at=6))
    record()
    state['sim']['mm.Sim']['Imsi'] = object()
    instance.check()
    record()
    instance.begin(folder, apns=path)
    try:
        instance.publish(replace(link, expires_at=7))
    except mms.Unavailable as error:
        trace.append(str(error))
    record()
    instance.reset()
    record()
    emit('B', ','.join(trace))


with TemporaryDirectory(dir=os.environ.get('EVIDENCE')) as temporary:
    directory = Path(temporary)
    chunks()
    groups()
    profiles(directory)
    contexts()
    bridge(directory)
