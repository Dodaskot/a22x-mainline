"""Synthetic differential oracle. Load definitions only, never the daemon."""
import ast
import ipaddress
import itertools
from pathlib import Path
import re
import stat
from types import SimpleNamespace as NS

from gi.repository import GLib


SOURCE = (Path(__file__).resolve().parents[2] /
          'modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py')
tree = ast.parse(SOURCE.read_text(encoding="utf-8"))
names = {'connection_options', 'data_grant', 'select_family', 'simple_status', 'bearer_config',
         'session_addresses', 'dns64_resolvers', '_v4_epoch', 'PerSimRefused', 'DataSimRefused'}
nodes = [node for node in tree.body if isinstance(node, (ast.FunctionDef, ast.ClassDef))
         and node.name in names]
assert len(nodes) == len(names)
# This AST subset has no top-level initializers, imports or real I/O providers.
G = dict(V=GLib.Variant, IP4=1, IP6=2, IP_DUAL=4, IP_ANY=0xffffffff,
         DATA_HOME=1, DATA_AWAY=6, DATA_ANY=7, I='mm', IFACE='a22x0', STATE='status',
         MODEM='a', MODEM2='b', MM_3GPP='registration', MM_MODEM='modem',
         REGISTERED=8, DNS64_FILE='dns', stat=stat, re=re, ipaddress=ipaddress)
exec(compile(ast.Module(body=nodes, type_ignores=[]), str(SOURCE), 'exec'), G)
V = GLib.Variant


def option_cases():
    fields = [('ip-type', 'u', value) for value in [*range(10), 0xffffffff]]
    fields += [('roaming-allowance', 'u', mask) for mask in range(10)]
    fields += [('allow-roaming', 'b', 0), ('allow-roaming', 'b', 1),
               ('ip-type', 'i', 1), ('allow-roaming', 'u', 1),
               ('roaming-allowance', 'i', 1), ('other', 'u', 0)]
    for count in range(3):
        for entries in itertools.product(fields, repeat=count):
            values = GLib.VariantBuilder.new(GLib.VariantType.new('a{sv}'))
            for key, kind, value in entries:
                values.add_value(V('{sv}', (key, V(kind, value))))
            try:
                roaming, family = G['connection_options'](V.new_tuple(values.end()))
                answer = f'{roaming}/{0 if family == 0xffffffff else family}'
            except G['PerSimRefused'] as err:
                answer = err.error
            print('O', answer, *[f'{k}={kind}{v}' for k, kind, v in entries])


def grant_cases():
    for lane, request, old, code, public, valid in itertools.product(
            range(2), (1, 6, 7), (0, 1, 6), (0, 2, 6), range(12), range(2)):
        network = {'registration': {'RegistrationState': V('u', public)}}
        G['PROPS'] = {'a': network}
        row = f'registered=3 state={code} stop=0 blocked=0 error=0 finished=0'
        G['_read_text'] = lambda _: row
        token = object()
        witness = (token, NS(sample=NS(ps=code))) if valid else None
        owner = NS(persim=NS(card_now=lambda _: witness), sim2=NS(objects={'b': network}))
        try:
            grant = G['data_grant'](owner, lane, request, (old, token) if old else None)
            answer = grant[0] if grant else 7
        except G['DataSimRefused']:
            answer = 0
        print('G', answer, lane, request, old, code, public, valid)


def family_cases():
    for available, wanted, active in itertools.product((0, 1, 2, 4), (0, 1, 2, 4, 0xffffffff), (0, 1, 2, 4)):
        v4 = dict(address='192.0.2.17', dns=['192.0.2.53']) if available in (1, 4) else None
        v6 = '2001:db8::17' if available in (2, 4) else None
        G['session_addresses'] = lambda: (v6, v4)
        G['PROPS'] = {'x': {'mm.Bearer': {
            'Connected': V('b', bool(active)), 'Properties': V('a{sv}', {'ip-type': V('u', active)})}}}
        try:
            session, family = G['select_family']('x', wanted)
            dns = {} if v4 else {'dns1': V('s', '2001:db8::53')}
            props = G['bearer_config'](*session, dns, family)
            ip4, ip6 = [props['Ip%dConfig' % i].unpack() for i in (4, 6)]
            answer = [family, props['Interface'].unpack()]
            for ip in (ip4, ip6):
                answer += [ip.get(k, '-') for k in ('method', 'address', 'prefix', 'gateway', 'mtu', 'dns1')]
        except G['DataSimRefused']:
            answer = [0]
        print('F', available, wanted, active, *answer)


def status_cases():
    for state, fields in itertools.product(range(-1, 13), range(16)):
        modem = {'State': V('i', state), 'SignalQuality': V('(ub)', (73, True)),
                 'AccessTechnologies': V('u', 16384), 'CurrentBands': V('au', [31] if fields & 1 else [])}
        network = {'OperatorCode': V('s', '00101' if fields & 4 else ''),
                   'OperatorName': V('s', 'Test' if fields & 8 else '')}
        if fields & 2:
            network['RegistrationState'] = V('u', 0)
        data = G['simple_status']({'modem': modem, 'registration': network}).unpack()[0]
        keys = ['current-bands', 'm3gpp-registration-state', 'm3gpp-operator-code',
                'm3gpp-operator-name', 'signal-quality', 'access-technologies']
        print('S', state, fields, data['state'], sum(1 << i for i, key in enumerate(keys) if key in data))


def resolver_cases():
    for raw in (b'', b'::\n', b'::1', b'ff02::1', b'fe80::a', b'::ffff:c000:201', b'2001:db8::1\r',
                b'2001:db8::1\r\n2001:db8::2\n', b'2001:DB8::a', b'2001:db8::1\n2001:0db8::1',
                b'2001:db8::1\n2001:db8::2\n2001:db8::3', b'2001:db8::1\n\n', b'\xf0'):
        G['os'] = NS(open=lambda *_: 1, read=lambda *_: raw, close=lambda _: None,
                     O_RDONLY=0, O_CLOEXEC=0, O_NOFOLLOW=0, O_NONBLOCK=0,
                     fstat=lambda _: NS(st_mode=stat.S_IFREG))
        print('D', raw.hex() or '-', *G['dns64_resolvers']())


def epoch_cases():
    alias = 'test 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53'
    row = 'pdn=5 stop=0 error=0 blocked=0 t_first=5 t_def=15 t_act=20 t_cfg=30 t_rs=7 t_ra=8 t_up=40\n'
    G['time'] = NS(monotonic_ns=lambda: 60_000_000)
    for before, after in itertools.product((row, row.rstrip(), row.replace('ra=8', 'ra=9'),
                                             row.replace('rs=7', 'rs=15'), row + 'stop=0\n'), repeat=2):
        reads = iter([before, after])
        G['_read_text'] = lambda k: next(reads) if k == 'status' else alias
        print('E', before.encode().hex(), after.encode().hex(), int(bool(G['session_addresses']()[0])))


option_cases()
grant_cases()
status_cases()
resolver_cases()
epoch_cases()
family_cases()


def lane_cases():
    plane = next(c for c in tree.body if isinstance(c, ast.ClassDef) and c.name == 'Sim2Data')
    methods = [f for f in plane.body if isinstance(f, ast.FunctionDef) and f.name in ('require', 'overlay')]
    exec(compile(ast.Module(body=methods, type_ignores=[]), str(SOURCE), 'exec'), G)

    def refuse(*_):
        raise G['DataSimRefused']()

    G.update(SWITCH='mobile', RADIO_OFF='radio', time=NS(monotonic=lambda: 2),
             data_owner=lambda x: x, LOCKED=2, CONNECTED=11, MM_ENABLED=6,
             NMDEV_PORTS=('primary', 'secondary'), BEARER2='/b2', SIM2='s2',
             PROPS={'a': {'modem': {'SupportedIpFamilies': V('u', 7)}}})
    for lane, owner, mobile, radio, peer_up, settled, idle in itertools.product(
            range(2), range(3), *([range(2)] * 5)):
        G['os'] = NS(path=NS(exists=lambda key: not {'mobile': mobile, 'radio': radio}[key]))
        peer = NS(_data_lane=lambda: owner, connected=lambda: bool(peer_up))
        fixture = NS(owner=peer, settle=2, withdrawn_at=[1-settled]*2, refuse=refuse,
                     peer_busy=lambda _: not idle, connected=lambda: bool(peer_up))
        try:
            G['require'](fixture, lane)
            answer = 1
        except G['DataSimRefused']:
            answer = 0
        print('L', answer, lane, owner, mobile, radio, peer_up, settled, idle)
    for base, unlock, up in itertools.product(range(-1, 13), range(3), range(2)):
        fixture = NS(connected=lambda: bool(up))
        modem = {'State': V('i', base), 'UnlockRequired': V('u', unlock)}
        G['overlay'](fixture, {'b': {'modem': modem}})
        print('P', base, unlock, up, modem['State'].unpack(), modem['SupportedIpFamilies'].unpack())


lane_cases()
