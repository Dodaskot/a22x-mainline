"""Run only selected policy bodies from the checked-out daemon, with synthetic adapters."""
import ast
from itertools import product
from pathlib import Path
from types import SimpleNamespace as NS


source = (Path(__file__).resolve().parents[2] /
          'modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py')
tree = ast.parse(source.read_bytes())
selected = {
    'RadioEvents': None,
    'Modemd': {'radio', 'enable'},
    'AutomaticSecond': {'awake', 'port', 'follow', 'flight_changed'},
}
nodes = []
for node in tree.body:
    if isinstance(node, ast.FunctionDef) and node.name == 'airplane':
        nodes.append(node)
    if isinstance(node, ast.ClassDef) and node.name in selected:
        methods = selected[node.name]
        if methods:
            node.body = [f for f in node.body if isinstance(f, ast.FunctionDef) and f.name in methods]
        nodes.append(node)

# No imports, host paths or host descriptors in the extracted namespace.
safe = {k: getattr(__builtins__, k) for k in (
    '__build_class__', 'abs', 'all', 'any', 'bool', 'getattr', 'int', 'isinstance', 'staticmethod',
    'type', 'Exception', 'FileNotFoundError', 'OSError', 'RuntimeError', 'ValueError', 'TypeError')}
stub = lambda *a, **kw: None
glib = NS(IO_IN=1, IO_ERR=2, IO_HUP=4, IO_NVAL=8, PRIORITY_DEFAULT=0, Error=Exception,
          timeout_add=lambda *a: 1, source_remove=stub)
flags = set()
path = NS(join=lambda *a: 'event', dirname=stub, exists=flags.__contains__,
          lexists=flags.__contains__, samestat=lambda a, b: a == b)
ops = NS(path=path, O_RDONLY=0, O_NONBLOCK=0, O_CLOEXEC=0, O_NOFOLLOW=0,
         close=stub, fstat=lambda _: 1, unlink=flags.remove)
def marker(name, mode):
    assert name in ('radio', 'data') and mode == 'w'
    flags.add(name)
    return NS(close=stub)
env = dict(__builtins__=safe, __name__='synthetic', GLib=glib, os=ops, CALLS='calls',
           SWITCH='data', RADIO_OFF='radio', open=marker, print=stub, time=NS(monotonic=lambda: 30),
           AutomaticCard=type('AutomaticCard', (), {}))
exec(compile(ast.Module(body=nodes, type_ignores=[]), '<policy>', 'exec'), env)
Events, Modem, Second = (env[k] for k in ('RadioEvents', 'Modemd', 'AutomaticSecond'))


def event_traces():
    fields = ['ussd_inv', 'ussi_probe', 'ussi_id', 'cb_pending', 'cs_action']
    owner = NS()

    def active(mask):
        for i, name in enumerate(fields):
            setattr(owner, name, 0 if mask & (1 << i) else None)

    def step(action, before=0, after=0, fault=0):
        scans = []
        def poll():
            scans.append(1)
            active(after)
            if fault == 1:
                radio.fault = True
            if fault == 2:
                raise RuntimeError()

        def probe(*a, **kw):
            if action == 'missing':
                raise FileNotFoundError()
            if action == 'failure':
                raise OSError()
            return 1

        active(before)
        owner.call_poll = poll
        ops.open = probe
        ops.stat = lambda *a, **kw: 2 if action == 'replace' else probe()
        ops.read = lambda fd, size: b'v2\n' if action in ('invalid', 'bad') else b'v1\n'
        glib.io_add_watch = lambda *a: int(action != 'no_watch')
        if action in ('ok', 'missing', 'failure', 'invalid', 'no_watch', 'replace'):
            radio.check()
        elif action == 'arm':
            radio.arm()
        elif action == 'stop':
            radio.stop()
        elif action == 'tick':
            if radio.timer:
                radio._tick()
        else:
            radio._ready(None, {'ready': 1, 'bad': 1, 'other': 0, 'err': 3, 'hup': 5, 'nval': 9}[action])
        mode = 'stopped' if radio.stopped else 'poll' if radio.disabled else 'watch' if radio.watch else 'probe'
        print('E', action, before, after, fault, len(scans), mode, int(bool(radio.timer)))

    for prefix in ((), ('ok',), ('ok', 'tick'), ('failure',), ('ok', 'stop')):
        for action in ('ok', 'missing', 'failure', 'invalid', 'no_watch', 'replace', 'arm',
                       'stop', 'tick', 'ready', 'bad', 'other', 'err', 'hup', 'nval'):
            for before, after, fault in product((0, 1, 2, 4, 8, 16, 31), (0, 1, 2, 4, 8, 16, 31), range(3)):
                radio = Events(owner)
                print('RESET')
                for first in prefix:
                    step(first)
                step(action, before, after, fault)


def flight_cases():
    modem = Modem()
    second = Second()
    second.owner = modem
    modem.sim2 = None
    modem.data2 = None
    modem.poll = stub
    modem.radio = stub
    for disabled, enabled in product(range(2), repeat=2):
        flags.clear()
        if disabled:
            flags.add('data')
        calls = []
        modem._nm_forget = lambda: calls.append('forget')
        modem.disconnect = lambda: calls.append('disconnect')
        modem.enable(enabled)
        print('D', disabled, enabled, len(calls))
    del modem.radio
    for delta, disabled, blocked, off, age in product(
            (-7000, -6000, -5999, -1, 0, 1, 5999, 6000, 7000), range(2), range(2), range(2),
            (-2, -1, 0, 2999, 3000, 3001)):
        flags.clear()
        if disabled:
            flags.add('data')
        if off:
            flags.add('radio')
        env['airplane'] = lambda: blocked
        modem.blocked, modem.off_at = blocked, 20
        modem.blocked_at = 20 + delta / 1000 if blocked else -100
        modem.ims_proc = None if age == -1 else NS(poll=stub)
        modem.ims_stop_at = None if age == -2 else 30 - age / 1000
        def stop():
            if modem.ims_stop_at is None:
                modem.ims_stop_at = 30
        modem.ims_stop = stop
        switches = []
        modem.command = lambda _: switches.append(True)
        awake = second.awake()
        modem.radio()
        print('F', delta, disabled, blocked, off, age, int(awake),
              int('radio' in flags) if switches else -1)

    second.profile = second.line = second.last = None
    second.max_age = 8_000_000_000
    second.probe = NS(generation_of=lambda _: True)
    second.status = lambda: {}
    for off, marker_off, age, owns, ready, awake in product(
            range(2), range(2), (300, 301, 7999, 8000, 8001), range(2), range(2), range(2)):
        flags.clear()
        if marker_off:
            flags.add('radio')
        now = 30_000_000_000
        second.serial = 0
        second.elapsed = lambda: now
        modem.owns_bus_name = owns
        second.port = lambda _: ready
        second.awake = lambda: awake
        sent = []
        second.emit = lambda value, valid: sent.append(value) if valid() else False
        second.flight_changed(off)
        now += age * 1_000_000
        second.follow(1)
        second.follow(1)
        print('S', off, marker_off, age, owns, ready, awake, len(sent))


def inputs():
    for modes in product(range(3), repeat=3):
        env['glob'] = NS(glob=lambda _: ['0', '1', '2'])
        def read(path):
            if path.endswith('/type'):
                return 'wlan'
            value = modes[int(path[0])]
            if value == 2:
                raise OSError()
            return str(value)
        env['_read_text'] = read
        print('A', *modes, int(env['airplane']()))
    counters = dict.fromkeys(('d17c_uncertain', 'blocked', 'stop', 'finished', 'error',
                             'd17q_seq1', 'd17q_bad1', 'd17q_seq0', 'd17q_bad0',
                             'dpm_lost', 'irq_rc', 'sms_bad'), 0)
    counters.update(d17c_ready=1, sms_seen=5, sms_acked=5)
    for name in counters:
        for value in (None, -1, 0, 1, 5):
            data = counters.copy()
            if value is None:
                del data[name]
            else:
                data[name] = value
            print('P', name, value, int(Second.port(data)))


if __name__ == '__main__':
    inputs()
    flight_cases()
    event_traces()
