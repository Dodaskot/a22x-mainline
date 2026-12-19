"""MM display-only AST from the checked-out Python baseline. No imports from it."""

import ast
from itertools import product
from pathlib import Path
from types import SimpleNamespace as NS


source = (Path(__file__).resolve().parents[2] /
          'modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py')
tree = ast.parse(source.read_bytes())
daemon = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == 'Modemd')
methods = {n.name: n for n in daemon.body if isinstance(n, ast.FunctionDef)}


def named_update(method, key):
    updates = [s for s in methods[method].body if isinstance(s, ast.Expr)
               and isinstance(s.value, ast.Call) and isinstance(s.value.func, ast.Attribute)
               and s.value.func.attr == 'update' and any(k.arg == key for k in s.value.keywords)]
    assert len(updates) == 1
    return updates[0]


class V:
    def __init__(self, kind, value):
        self.kind, self.value = kind, value

    def unpack(self):
        return self.value

    def equal(self, other):
        return self.kind == other.kind and self.value == other.value

    def n_children(self):
        return len(self.value)


def code(nodes):
    return compile(ast.Module(body=nodes, type_ignores=[]), '<MM display>', 'exec')


# Keep only the registration/RAT calculation and final public property updates.
# No calls to set_modes, writes, reads, commands, transports or GLib callbacks.
body = [n for n in tree.body if isinstance(n, ast.FunctionDef) and
        n.name in {'modem_props', 'slot2_objects', 'simple_status'}]
constants = {'MODES', 'LTE', 'NR', 'EDGE', 'SIPC_2G'}
assignments = [n for n in tree.body if isinstance(n, ast.Assign)
               and any(isinstance(k, ast.Name) and k.id in constants for k in ast.walk(n.targets[0]))]
poll = [s for s in methods['poll'].body if isinstance(s, ast.Assign)
        and isinstance(s.targets[0], ast.Name) and s.targets[0].id in {'reg', 'act', 'tech'}]
assert len(body) == 3 and len(poll) == 3
publish = code([*poll, named_update('poll', 'AccessTechnologies')])
modes = code([named_update('set_modes', 'CurrentModes')])
g = dict(__builtins__=dict(bool=bool, iter=iter, len=len, next=next, set=set, sorted=sorted),
         V=V, IFACE='test', SIM='s1', SIM2='s2', MODEM='m1', MODEM2='m2', I='i',
         MM_MODEM='i.Modem', MM_3GPP='3gpp', MM_SIM='sim', LOCKS={},
         LOCKED=2, SEARCHING=7, REGISTERED=8, IP4=1, IP6=2, IP_DUAL=4,
         quality=lambda reg, s: (0, False))
exec(code([*assignments, *body, methods['update']]), g)
modem = g['modem_props']()
idle = NS(status='READY', cs=-1, ps=-1, cs_act=-1, ps_act=-1)
props = {'m1': {'i.Modem': modem}, 'm2': g['slot2_objects'](idle)['m2']}
signals = []


def emit(path, interface, signal, data):
    assert interface == 'org.freedesktop.DBus.Properties' and signal == 'PropertiesChanged'
    assert data.unpack()[0] == 'i.Modem'
    signals.append((path, data.unpack()[1]))


d = NS(present=True, persim=NS(exported=lambda: True), emit=emit)
d.update = lambda *a, **kw: g['update'](d, *a, **kw)
g.update(self=d, PROPS=props)


def report(kind, path, *values):
    view = props[path]
    simple = g['simple_status'](view).unpack()[0]
    access = view['i.Modem']['AccessTechnologies'].unpack()
    current, preferred = view['i.Modem']['CurrentModes'].unpack()
    assert preferred == 0
    assert len(signals) <= 1 and all(p == path for p, _ in signals)
    fields = signals[0][1] if signals else {}
    print(kind, *values, access, simple.get('access-technologies', V('u', -1)).unpack(),
          current, int('AccessTechnologies' in fields), int('CurrentModes' in fields))
    signals.clear()


supported = modem['SupportedModes'].unpack()
assert all(preferred == 0 for _, preferred in supported)
print('D', modem['CurrentModes'].unpack()[0], *(allowed for allowed, _ in supported))
for registered, act, scg, strength in product((0, 4, 8, 12), range(256), (0, 1), (0, -68)):
    g.update(s=dict(registered=registered, act=act, scg=scg, nr_rsrp=strength), state=8 if registered else 7)
    exec(publish, g)
    report('P', 'm1', registered, act, scg, strength)

# Hold LTE registration unchanged while independently changing reported modes
# and SCG. The update statement alone exercises property deduplication.
for allowed in (30, 14, 14, 2, 6, 30):
    g['allowed'] = allowed
    exec(modes, g)
    for scg in (0, 1, 1, 0):
        g.update(s=dict(registered=12, act=33, scg=scg), state=8)
        exec(publish, g)
        report('M', 'm1', allowed, scg)

for cs, ps, cs_act, ps_act in product((1, 2, 3, 6), (1, 2, 3, 6), (1, 2, 3, 33, 99, 255), (1, 2, 3, 33, 99, 255)):
    sample = NS(status='READY', cs=cs, ps=ps, cs_act=cs_act, ps_act=ps_act)
    projected = g['slot2_objects'](sample)['m2']['i.Modem']
    assert projected['SupportedModes'].unpack() == []
    d.update('m2', 'i.Modem', **{k: projected[k] for k in ('AccessTechnologies', 'CurrentModes', 'State')})
    report('S', 'm2', cs, ps, cs_act, ps_act)
