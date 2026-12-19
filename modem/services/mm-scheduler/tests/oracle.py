"""Evaluate just the original scheduler methods with isolated synthetic inputs."""

import ast
import builtins
from pathlib import Path
import sys
from types import SimpleNamespace as NS


source = (Path(sys.argv[1]) if len(sys.argv) > 1 else
          Path(__file__).resolve().parents[2] /
          'modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py')
tree = ast.parse(source.read_bytes())
modem = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == 'Modemd')
methods = {'poll', 'start_owned', 'nm_changed', '_nm_owner_changed',
           'name_acquired', 'name_lost', 'run'}
selected = [n for n in modem.body if isinstance(n, ast.FunctionDef) and n.name in methods]
assert {n.name for n in selected} == methods


class AutomaticSecond:
    def invalidate_settings(self):
        if self.profile:
            history.append('Invalidate')


history = []


def event(name, result=None, fault=False):
    def callback(*_args, **_kwargs):
        history.append(name)
        if fault:
            raise RuntimeError()
        return result
    return callback


def noop(*_args, **_kwargs):
    pass


def output(kind, *keys):
    print(kind, *keys, ','.join(history) or '-')
    history.clear()


def boolean(value):
    return str(value).lower()


def enabled(value):
    history.append(f'Enable({boolean(value)})')


def settings(sender, interface, signal, path, key, flags, callback):
    kind = ('Profile' if callback == d.sim2.invalidate_settings else 'Data') if d.sim2 else 'Data'
    history.append('WatchWwan' if signal == 'PropertiesChanged' else
                   'Watch' + kind + ('Settings' if interface.endswith('.Settings') else 'Connection'))


def wwan(*args):
    assert args[-2] == 3000
    history.append('ReadWwan')
    if setting is None:
        raise RuntimeError()
    return NS(unpack=lambda: (setting,))


def timer(delay, callback):
    name = {2000: 'General', 250: 'Initial', 150: 'Call', 1000: 'Message'}[delay]
    history.append(name + 'Timer')
    timers.append([delay, delay, callback])


def reader(owner):
    history.append('EventReader')
    return NS(stop=event('StopRadioEvents'))


def claim(bus_type, name, flags, acquired, owns, lost):
    assert flags == 'exclusive'
    history.append('DoNotQueue')
    return 17


def terminate(priority, sig, callback):
    assert priority == 'high' and sig == 'term'
    history.append('TerminateHighPriority')


# No module imports, runtime initializers, GLib sources or file operations
# from the reference daemon. Only these stubs are visible to its methods.
allowed = ('str int type bool isinstance getattr any Exception OSError '
           'ValueError TypeError RuntimeError KeyError IndexError').split()
g = dict(__builtins__={n: getattr(builtins, n) for n in allowed},
         print=noop, sys=NS(stderr=None), time=NS(monotonic=lambda: 30),
         RadioEvents=reader, AutomaticSecond=AutomaticSecond,
         GLib=NS(Error=RuntimeError, timeout_add=timer,
                 unix_signal_add=terminate, PRIORITY_HIGH='high'),
         Gio=NS(DBusSignalFlags=NS(NONE=0), DBusCallFlags=NS(NONE=0),
                BusType=NS(SYSTEM=0), BusNameOwnerFlags=NS(DO_NOT_QUEUE='exclusive'),
                bus_own_name=claim, bus_unown_name=event('ReleaseName')),
         signal=NS(SIGTERM='term'), _NM='nm', _NM_DBUS='dbus', _NM_SETTINGS='connection',
         I='i', MODEM='modem', IFACE='synthetic', STATE='state', SWITCH='switch',
         REPORTS='reports', LTE=1, NR=2, SIPC_2G={}, LOCKED=4, quality=noop,
         re=NS(findall=lambda *_: []), V=lambda _, value: value)
exec(compile(ast.Module(body=selected, type_ignores=[]), '<methods>', 'exec'), g)
Modemd = type('Modemd', (), {k: g[k] for k in methods})


def flag(bit):
    return bool(mask & (1 << bit))


def fixture():
    d = Modemd()
    d.sim2 = AutomaticSecond() if flag(1) else None
    if d.sim2:
        d.sim2.profile = flag(2)
        d.sim2.poll = lambda _, s: history.append('Secondary' if s else 'SecondaryUnavailable')
    d.data2 = NS(export=event('ExportSecondaryData'), settings_changed=noop,
                 cancel_prepare=event('CancelPrepare')) if flag(3) else None
    d.bus = NS(get_unique_name=lambda: ':1.123', is_closed=lambda: False,
               call_sync=wwan, signal_subscribe=settings)
    d.enable = enabled
    d.acquired = noop
    d.owns_bus_name = False
    d._nm_forget = event('ForgetRecovery')
    d.radio_events = None
    d.call_poll = event('Radio', True)
    d.sms_poll = event('Sms', True)
    d.ims_poll = event('ImsPoll')
    d.ims_stop = event('StopIms')
    d.ims_shutdown = event('ShutdownIms')
    d.loop = NS(quit=noop)
    d.present = False
    d.blocked_at = None
    g.update(os=NS(environ={'A22X_EVENT_RX': 'v1' if flag(0) else ''}),
             airplane=event('SampleBlock', flag(4)))
    return d


def read(key):
    if key == 'reports':
        history.append('Operator')
        return ''
    assert key == 'state'
    history.append('State')
    if not flag(4):
        if flag(12):
            raise OSError()
        return 'broken'
    return 'registered=1 act=33 pdn=' + ('5' if flag(12) else '0')


def exists(key):
    return flag(9) if key == 'switch' else (key.endswith('ifalias') or not flag(7))


def update(path, iface, **data):
    if 'UnlockRequired' in data:
        history.append('UnlockRequired')
    elif 'RegistrationState' in data:
        history.append('Registration')
    elif 'AccessTechnologies' in data:
        history.append('ModemProperties')
    else:
        history.append('Locked')
    if 'State' in data:
        d.state = data['State']


def presence(value):
    history.append('Show' if value else 'Hide')
    d.present = value


def disconnect(poll):
    assert not poll
    history.append('Disconnect')
    d.up = False


def withdraw(keep_session=False):
    history.append('WithdrawChanged' if keep_session else 'Withdraw')
    d.up = False


def sample():
    fault = flag(17)
    d.owns_bus_name = True
    d.radio_events = NS(check=event('RadioEvents')) if flag(0) else None
    d.bluetooth_poll = event('BluetoothPoll')
    d.bt_auto = event('BluetoothAuto', fault=fault)
    d.radio = event('Radio')
    d.up = flag(6)
    d.connected = lambda: d.up
    d.disconnect = disconnect
    d.sim_lock = event('SimLock', 2 if flag(8) else 1)
    d.update = update
    d._primary_state = event('PrimaryState', 8)
    d.state = 7 if flag(11) else 8
    d.present = flag(5)
    d.set_present = presence
    d._nm_bound = True if flag(10) else None
    d.emit = event('StateChanged')
    d.sim_identity = event('SimIdentity')
    d.mms = NS(check=event('Mms'))
    d.cb_setup = event('CellBroadcast')
    d.apn_sync = event('Profile')
    d._fresh_primary_data = lambda _: True
    d._first_alias_until = None
    d.check_data_policy = event('DataPolicy')
    d.ims_lane = lambda: flag(13)
    d.volte_iface = event('VoiceInterface')
    d.volte_cleanup = event('VoiceCleanup')
    d.bearer_addresses = (not flag(14),)
    d._withdraw_internet = withdraw
    d._nm_remember = event('Remember')
    d.asked_at = 5 if flag(15) else 10  # over 20 and exactly 20 seconds
    d.nm_up = event('NetworkUp')
    d.nm_down = event('NetworkDown')
    if d.data2:
        d.data2.poll = event('SecondaryData', fault=fault)
    d.sim2_service_ready = event('SecondaryReady', fault=fault)
    d.sim2_home_fallback = event('SecondaryHome', fault=fault)
    d.data_sim_poll = event('SelectData', fault=fault)
    d.authority = NS(last=True if flag(16) else None, refresh=event('Authority', fault=fault))
    g.update(_read_text=read, session_addresses=lambda: (True,),
             PROPS={'modem': {'i.Modem': {'State': NS(unpack=lambda: d.state)}}})
    g['os'].path = NS(exists=exists)
    assert d.poll() is True


# Evenly exercise all flags, including recoverable subcallback failures.
for index in range(8192):
    mask = (index * 109771) % (1 << 18)
    d = fixture()
    sample()
    output('P', mask)

for mask in range(32):
    for setting in (False, True, None):
        d = fixture()
        timers = []
        d.poll = event('Poll', True)
        d.name_acquired(d.bus, 'i')
        assert d.owns_bus_name and not d._claiming
        output('S', mask, int(setting) if setting is not None else 2, d.n,
               int(d.blocked_at is not None))
        for change in (None, False, True):
            changed = {} if change is None else {'WwanEnabled': change}
            d.nm_changed(None, None, None, None, None, NS(unpack=lambda: ('nm', changed)))
            output('W', mask, int(change) if change is not None else 2)
        for old, new in (('', 'z'), ('z', ''), ('z', 'z'), ('z', 'w')):
            args = NS(get_type_string=lambda: '(sss)', unpack=lambda: ('nm', old, new))
            d._nm_owner_changed(d.bus, 'dbus', '/org/freedesktop/DBus', 'dbus', 'NameOwnerChanged', args)
            output('N', mask, int(bool(old)), int(old != new))

    for case in range(5):
        d = fixture()
        timers = []
        setting = True
        d.poll = noop

        def run():
            history.append('Run')
            if case < 2:
                d.name_lost(d.bus if case == 0 else None, 'i')
                return
            if case == 2:
                d.start_owned = event('Failure', fault=True)
            d.name_acquired(d.bus, 'i')
            del history[3:]  # startup separately compared above
            if case == 3:
                d.name_lost(d.bus, 'i')

        d.loop.run = run
        code = d.run()
        output('R', mask, case, code)

# Virtual GLib timer order and timeout renewal, with no sleeping.
for mask in (0, 1):
    for appear in (0, 250, 1950, 2250, 10500):
        d = fixture()
        timers = []
        setting = True
        d.poll = event('Poll', True)
        d.start_owned(d.bus)
        history.clear()
        for now in [*range(0, 3050, 50), 8100, 8101, 8250, 8350, 9100, 10100]:
            d.present = now >= appear
            for entry in list(timers):
                delay, at, callback = entry
                if at > now:
                    continue
                again = callback()
                if delay in (250, 2000):
                    assert history[-1] == 'Poll'
                    history[-1] = 'General' if delay == 2000 else 'Initial'
                if again:
                    entry[1] = now + delay
                else:
                    timers.remove(entry)
            output('T', mask, appear, now)
