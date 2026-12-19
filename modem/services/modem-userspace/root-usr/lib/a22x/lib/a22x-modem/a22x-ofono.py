#!/usr/bin/env python3
"""a22x-ofono: an oFono-compatible D-Bus front end (org.ofono) over the A22x ModemManager-compatible backend.

The backend (a22x-modemd, org.freedesktop.ModemManager1) stays the only thing that talks to the modem. This adapter
only translates: every oFono modem object belongs to exactly one MM modem object, and every operation on it goes to
that MM modem (never to the other SIM). Properties the backend does not expose are omitted, not invented.

Slot naming: an MM modem whose DeviceIdentifier is "a22x-slot2", whose Model contains "SIM 2" or whose Plugin is
"a22x-ipc1" is /a22x_sim2; any other a22x modem is /a22x_sim1; a non-a22x modem (or a name clash) is /mm_<N>.
The MM object number itself is not used as a slot number.

Interfaces follow the oFono doc/*.txt of git.kernel.org/pub/scm/network/ofono/ofono.git (copies in ofono-doc-ref/).

Environment: A22X_OFONO_BUS=<D-Bus address> uses that bus instead of the system bus (host tests).
"""
import datetime
import os
import re
import signal
import sys

import gi
gi.require_version('Gio', '2.0')
from gi.repository import Gio, GLib  # noqa: E402

VERSION = 'a22x-ofono 1'
V = GLib.Variant
MM = 'org.freedesktop.ModemManager1'
MM_ROOT = '/org/freedesktop/ModemManager1'
MI = MM + '.Modem'
M3 = MI + '.Modem3gpp'
USSD = M3 + '.Ussd'
VOICE = MI + '.Voice'
MSG = MI + '.Messaging'
CALL = MM + '.Call'
SMS = MM + '.Sms'
SIMI = MM + '.Sim'
OM = 'org.freedesktop.DBus.ObjectManager'
DPROPS = 'org.freedesktop.DBus.Properties'
OF = 'org.ofono'
ERR = 'org.ofono.Error.'
LONG = 120000  # ms: network operations (dial, SMS send, USSD) can take long

_GP = '<method name="GetProperties"><arg type="a{sv}" direction="out"/></method>'
_SP = '<method name="SetProperty"><arg type="s" direction="in"/><arg type="v" direction="in"/></method>'
_PC = '<signal name="PropertyChanged"><arg type="s"/><arg type="v"/></signal>'


def _m(name, ins='', outs=()):
    return '<method name="%s">%s%s</method>' % (
        name, ''.join('<arg type="%s" direction="in"/>' % t for t in ins),
        ''.join('<arg type="%s" direction="out"/>' % t for t in outs))


XML = {
    'org.ofono.Manager': _m('GetModems', outs=['a(oa{sv})']) +
    '<signal name="ModemAdded"><arg type="o"/><arg type="a{sv}"/></signal>'
    '<signal name="ModemRemoved"><arg type="o"/></signal>',
    'org.ofono.Modem': _GP + _SP + _PC,
    'org.ofono.SimManager': _GP + _SP + _PC + _m('ChangePin', 'sss') + _m('EnterPin', 'ss') +
    _m('ResetPin', 'sss') + _m('LockPin', 'ss') + _m('UnlockPin', 'ss'),
    'org.ofono.NetworkRegistration': _GP + _PC + _m('Register') + _m('GetOperators', outs=['a(oa{sv})']) +
    _m('Scan', outs=['a(oa{sv})']),
    'org.ofono.VoiceCallManager': _GP + _PC + _m('GetCalls', outs=['a(oa{sv})']) +
    _m('Dial', 'ss', 'o') + _m('DialLast', outs='o') + _m('DialMemory', 'ss', 'o') + _m('Transfer') +
    _m('SwapCalls') + _m('ReleaseAndAnswer') + _m('ReleaseAndSwap') + _m('HoldAndAnswer') + _m('HangupAll') +
    _m('PrivateChat', 'o', ['ao']) + _m('CreateMultiparty', outs=['ao']) + _m('HangupMultiparty') +
    _m('SendTones', 's') +
    '<signal name="CallAdded"><arg type="o"/><arg type="a{sv}"/></signal>'
    '<signal name="CallRemoved"><arg type="o"/></signal>'
    '<signal name="BarringActive"><arg type="s"/></signal><signal name="Forwarded"><arg type="s"/></signal>',
    'org.ofono.VoiceCall': _GP + _PC + _m('Deflect', 's') + _m('Hangup') + _m('Answer') +
    '<signal name="DisconnectReason"><arg type="s"/></signal>',
    'org.ofono.MessageManager': _GP + _SP + _PC + _m('GetMessages', outs=['a(oa{sv})']) +
    _m('SendMessage', 'ss', 'o') +
    '<signal name="ImmediateMessage"><arg type="s"/><arg type="a{sv}"/></signal>'
    '<signal name="IncomingMessage"><arg type="s"/><arg type="a{sv}"/></signal>'
    '<signal name="MessageAdded"><arg type="o"/><arg type="a{sv}"/></signal>'
    '<signal name="MessageRemoved"><arg type="o"/></signal>',
    'org.ofono.Message': _GP + _PC + _m('Cancel'),
    'org.ofono.SupplementaryServices': _GP + _PC + _m('Initiate', 's', 'sv') + _m('Respond', 's', 's') +
    _m('Cancel') + '<signal name="NotificationReceived"><arg type="s"/></signal>'
    '<signal name="RequestReceived"><arg type="s"/></signal>',
}
INFO = {k: Gio.DBusNodeInfo.new_for_xml('<node><interface name="%s">%s</interface></node>' % (k, v)).interfaces[0]
        for k, v in XML.items()}

# MMCallState -> oFono VoiceCall.State
CALL_STATE = {1: 'dialing', 2: 'alerting', 3: 'incoming', 4: 'active', 5: 'held', 6: 'waiting', 7: 'disconnected'}
# MMModem3gppRegistrationState -> oFono NetworkRegistration.Status
REG_STATE = {0: 'unregistered', 1: 'registered', 2: 'searching', 3: 'denied', 4: 'unknown', 5: 'roaming',
             6: 'registered', 7: 'roaming', 8: 'unregistered', 9: 'registered', 10: 'roaming', 11: 'unregistered'}
# MMModem3gppUssdSessionState -> oFono SupplementaryServices.State
USSD_STATE = {0: 'idle', 1: 'idle', 2: 'active', 3: 'user-response'}
# MMModemLock -> oFono SimManager.PinRequired
LOCKS = {1: 'none', 2: 'pin', 3: 'pin2', 4: 'puk', 5: 'puk2', 6: 'service', 7: 'servicepuk', 8: 'network',
         9: 'networkpuk', 10: 'phone', 11: 'corp', 12: 'corppuk', 13: 'firstphone', 14: 'firstphonepuk',
         15: 'netsub', 16: 'netsubpuk'}
# MMModemAccessTechnology bits -> oFono Technology, best first. 5GNR alone has no oFono value and is omitted.
TECH = ((1 << 14, 'lte'), (1 << 9 | 1 << 8 | 1 << 7 | 1 << 6, 'hspa'), (1 << 5, 'umts'), (1 << 4, 'edge'),
        (1 << 3 | 1 << 2 | 1 << 1, 'gsm'))
NUMBER = re.compile(r'^\+?[0-9*#]{1,80}$')
TS = re.compile(r'^(\d{4})-?(\d\d)-?(\d\d)[T ](\d\d):?(\d\d):?(\d\d)(?:\.\d+)?(Z|[+-]\d\d(?::?\d\d)?)?$')
OFMT = '%Y-%m-%dT%H:%M:%S%z'


def log(*a):
    print(*a, flush=True)


def ofono_times(ts):
    """MM Sms.Timestamp (ISO 8601, sender's zone) -> (SentTime in local zone, LocalSentTime in sender's zone), the
    "%Y-%m-%dT%H:%M:%S%z" form oFono uses. An empty/unparsable stamp uses the adapter's receive time."""
    m = TS.match(ts or '')
    if not m:
        s = datetime.datetime.now().astimezone().strftime(OFMT)
        return s, s
    y, mo, d, h, mi, se, z = m.groups()
    if z is None:
        tz = datetime.datetime.now().astimezone().tzinfo
    elif z == 'Z':
        tz = datetime.timezone.utc
    else:
        digits = z[1:].replace(':', '')
        off = datetime.timedelta(hours=int(digits[:2]), minutes=int(digits[2:4] or 0))
        tz = datetime.timezone(-off if z[0] == '-' else off)
    dt = datetime.datetime(int(y), int(mo), int(d), int(h), int(mi), int(se), tzinfo=tz)
    return dt.astimezone().strftime(OFMT), dt.strftime(OFMT)


def ofono_error(e, default='Failed'):
    """GLib.Error from an MM call -> (oFono error name, message)."""
    remote = Gio.DBusError.get_remote_error(e) or ''
    if e.matches(Gio.io_error_quark(), Gio.IOErrorEnum.TIMED_OUT) or remote.endswith('.NoReply'):
        return ERR + 'Timedout', 'backend did not answer in time'
    if remote.endswith('.Unsupported') or remote.endswith('.UnknownMethod'):
        return ERR + 'NotImplemented', 'backend: ' + remote
    if remote.endswith('.InProgress'):
        return ERR + 'InProgress', 'backend: ' + remote
    if remote.endswith('.IncorrectPassword'):
        return ERR + 'IncorrectPassword', 'backend: ' + remote
    if remote.endswith('.InvalidArgs'):
        return ERR + 'InvalidArguments', 'invalid request'
    return ERR + default, 'backend: ' + (remote or 'request failed')


class Adapter:
    def __init__(self, conn):
        self.conn = conn
        self.cache = {}          # MM path -> {iface: {prop: python value}}
        self.modems = {}         # MM modem path -> OfModem
        self.snap = {}           # (oFono path, iface) -> {prop: Variant} last published
        self.mm_owner = None
        self.generation = 0
        conn.register_object('/', INFO['org.ofono.Manager'], self.manager_call, None, None)

    def start_owned(self, conn, name):
        log(VERSION, 'owns', name)
        # A conflicting adapter must not enumerate or subscribe to any MM objects.
        for iface, member, path, cb in (
                (OM, 'InterfacesAdded', MM_ROOT, self.on_ifaces_added),
                (OM, 'InterfacesRemoved', MM_ROOT, self.on_ifaces_removed),
                (DPROPS, 'PropertiesChanged', None, self.on_props),
                (VOICE, 'CallAdded', None, self.on_call_added),
                (VOICE, 'CallDeleted', None, self.on_call_deleted),
                (MSG, 'Added', None, self.on_sms_added),
                (MSG, 'Deleted', None, self.on_sms_deleted),
                (CALL, 'StateChanged', None, self.on_call_state)):
            def dispatch(bus, sender, *args, callback=cb):
                if sender == self.mm_owner and self.mm_owner is not None:
                    callback(bus, sender, *args)
            conn.signal_subscribe(MM, iface, member, path, None, Gio.DBusSignalFlags.NONE, dispatch)
        Gio.bus_watch_name_on_connection(conn, MM, Gio.BusNameWatcherFlags.NONE, self.mm_appeared, self.mm_vanished)

    # ---- helpers -------------------------------------------------------------------------------------------------
    def emit(self, path, iface, name, params):
        try:
            self.conn.emit_signal(None, path, iface, name, params)
        except GLib.Error as e:
            log('emit failed', path, iface, name, e.code)

    def mm(self, path, iface, method, args, reply, cb, timeout=-1):
        # Never route a pending operation to a new process reusing the same
        # well-known name and object paths after a restart.
        owner, generation = self.mm_owner, self.generation

        def changed():
            cb(None, Gio.DBusError.new_for_dbus_error(
                'org.freedesktop.DBus.Error.NameHasNoOwner', 'Backend unavailable or changed'))

        if owner is None:
            return changed()

        def done(conn, res, *_):
            try:
                r = conn.call_finish(res)
            except GLib.Error as e:
                cb(None, e)
                return
            if owner != self.mm_owner or generation != self.generation:
                return changed()
            cb(r.unpack() if r is not None else (), None)
        self.conn.call(owner, path, iface, method, args, GLib.VariantType(reply) if reply else None,
                       Gio.DBusCallFlags.NO_AUTO_START, timeout, None, done)

    def fetch(self, path, iface, cb=None, *, valid=None):
        """GetAll(iface) on an MM object into the cache; cb(ok)."""
        def done(r, err):
            ok = err is None and (valid is None or valid())
            if ok:
                self.cache.setdefault(path, {})[iface] = r[0]
            if cb:
                cb(ok)
        self.mm(path, DPROPS, 'GetAll', V('(s)', (iface,)), '(a{sv})', done)

    def publish(self, path, iface, props):
        """Remember the property dict and emit PropertyChanged for changed or new keys."""
        old = self.snap.get((path, iface))
        self.snap[(path, iface)] = props
        if old is None:
            return
        for k, v in props.items():
            if k not in old or not old[k].equal(v):
                self.emit(path, iface, 'PropertyChanged', V('(sv)', (k, v)))

    # ---- MM lifecycle --------------------------------------------------------------------------------------------
    def mm_appeared(self, conn, name, owner):
        log('backend appeared', owner)
        self.generation += 1
        self.mm_owner = owner

        def done(r, err):
            if err is not None:
                log('GetManagedObjects failed', err.code)
                return
            for path, ifaces in sorted(r[0].items()):
                if MI in ifaces:
                    self.add_modem(path, ifaces)
        self.mm(MM_ROOT, OM, 'GetManagedObjects', None, '(a{oa{sa{sv}}})', done)

    def mm_vanished(self, conn, name):
        if self.mm_owner is not None:
            log('backend vanished')
        self.generation += 1
        self.mm_owner = None
        for path in list(self.modems):
            self.remove_modem(path)
        self.cache.clear()

    def on_ifaces_added(self, conn, sender, path, iface, member, params, *_):
        mpath, ifaces = params.unpack()
        if SIMI in ifaces:
            for m in self.modems.values():
                if m.sim_path == mpath:
                    m.new_card()
                    self.cache.setdefault(mpath, {})[SIMI] = ifaces[SIMI]
                    if m.registered:
                        m.refresh()
                    else:
                        m.go_live()
        if mpath in self.modems:
            self.cache.setdefault(mpath, {}).update(ifaces)
            self.modems[mpath].refresh()
        elif MI in ifaces:
            self.add_modem(mpath, ifaces)

    def on_ifaces_removed(self, conn, sender, path, iface, member, params, *_):
        mpath, ifaces = params.unpack()
        if mpath not in self.modems:
            m = self.owner_of(mpath)
            if m and m.sim_path == mpath and SIMI in ifaces:
                m.new_card()
                self.cache.pop(mpath, None)
                m.refresh()
            elif m and CALL in ifaces:
                m.call_gone(mpath)
            elif m and SMS in ifaces:
                m.sms_gone(mpath)
            return
        if MI in ifaces:
            self.remove_modem(mpath)
            return
        for i in ifaces:
            self.cache.get(mpath, {}).pop(i, None)
            if i in (MSG, VOICE):
                self.modems[mpath].interface_version[i] += 1
        self.modems[mpath].refresh()

    def add_modem(self, mpath, ifaces):
        if mpath in self.modems:
            return
        self.cache[mpath] = dict(ifaces)
        modem = OfModem(self, mpath)
        self.modems[mpath] = modem
        modem.start()

    def remove_modem(self, mpath):
        modem = self.modems.pop(mpath, None)
        if modem:
            modem.stop()
        self.cache.pop(mpath, None)

    def owner_of(self, path):
        for m in self.modems.values():
            if (path == m.mpath or path == m.sim_path or path in m.calls or path in m.call_wait or
                    path in m.sms_tx or path in m.sms_rx):
                return m
        return None

    # ---- MM signals ----------------------------------------------------------------------------------------------
    def on_props(self, conn, sender, path, iface, member, params, *_):
        piface, changed, invalidated = params.unpack()
        if path not in self.cache:
            return
        props = self.cache[path].setdefault(piface, {})
        replaced = (piface == SIMI and any(key in props and props[key] and
                    (key in invalidated or (key in changed and changed[key] != props[key]))
                    for key in ('SimIdentifier', 'Imsi')))
        for key in invalidated:
            props.pop(key, None)
        props.update(changed)
        m = self.owner_of(path)
        if m is None:
            return
        if replaced and m.sim_path == path:
            m.new_card()
        if path == m.mpath and piface == USSD:
            m.ussd_network(changed)
        if path == m.mpath and piface == MI and ('Sim' in changed or 'Sim' in invalidated):
            m.watch_sim()
        m.object_changed(path)

    def on_call_state(self, conn, sender, path, iface, member, params, *_):
        old, new, reason = params.unpack()
        if path in self.cache:
            self.cache[path].setdefault(CALL, {}).update(State=new, StateReason=reason)
            m = self.owner_of(path)
            if m:
                m.object_changed(path)

    def on_call_added(self, conn, sender, path, iface, member, params, *_):
        m = self.modems.get(path)
        if m:
            m.ensure_call(params.unpack()[0])

    def on_call_deleted(self, conn, sender, path, iface, member, params, *_):
        m = self.modems.get(path)
        if m:
            m.call_gone(params.unpack()[0])

    def on_sms_added(self, conn, sender, path, iface, member, params, *_):
        m = self.modems.get(path)
        spath, received = params.unpack()
        if m and received:
            m.sms_received(spath)

    def on_sms_deleted(self, conn, sender, path, iface, member, params, *_):
        m = self.modems.get(path)
        if m:
            m.sms_gone(params.unpack()[0])

    # ---- org.ofono.Manager ---------------------------------------------------------------------------------------
    def manager_call(self, conn, sender, path, iface, method, params, inv):
        if method == 'GetModems':
            inv.return_value(V('(a(oa{sv}))', ([(m.opath, m.modem_props()) for m in self.live_modems()],)))
        else:
            inv.return_dbus_error(ERR + 'NotImplemented', method)

    def live_modems(self):
        return sorted((m for m in self.modems.values() if m.registered), key=lambda m: m.opath)


class OfModem:
    """One oFono modem object for one MM modem object."""

    def __init__(self, ad, mpath):
        self.ad, self.mpath = ad, mpath
        self.opath = None
        self.regs = {}          # oFono iface -> registration id
        self.registered = False
        self.sim_path = None
        self.card_version = 0
        self.interface_version = {VOICE: 0, MSG: 0}
        self.reports = False
        self.calls = {}         # MM call path -> OfCall
        self.call_wait = {}     # MM call path -> [callbacks] while GetAll is pending
        self.call_seq = 0
        self.msgs = {}          # oFono message path -> OfMessage
        self.sms_tx = {}        # MM sms path -> OfMessage (outgoing, until final)
        self.sms_rx = set()     # MM sms paths received but not complete yet
        self.sms_seen = set()   # MM sms paths already reported on this modem
        self.msg_seq = 0
        self.ussd_busy = False
        self.last_net = {'NetworkRequest': '', 'NetworkNotification': ''}

    # ---- property access ----
    def p(self, iface, name, default=None, path=None):
        return self.ad.cache.get(path or self.mpath, {}).get(iface, {}).get(name, default)

    def has(self, iface):
        return iface in self.ad.cache.get(self.mpath, {})

    def slot_path(self):
        model = self.p(MI, 'Model', '') or ''
        dev = self.p(MI, 'DeviceIdentifier', '') or ''
        plugin = self.p(MI, 'Plugin', '') or ''
        num = self.mpath.rsplit('/', 1)[-1]
        if dev == 'a22x-slot2' or 'SIM 2' in model or plugin == 'a22x-ipc1':
            want = '/a22x_sim2'
        elif plugin.startswith('a22x') or dev.startswith('a22x'):
            want = '/a22x_sim1'
        else:
            want = '/mm_' + num
        if any(m.opath == want for m in self.ad.modems.values() if m is not self):
            want = '/mm_' + num
        return want

    # ---- lifecycle ----
    def start(self):
        self.opath = self.slot_path()
        self.watch_sim()

    def go_live(self):
        if self.ad.modems.get(self.mpath) is not self or self.registered:
            return
        self.sync_ifaces()
        self.registered = True
        self.ad.publish(self.opath, 'org.ofono.Modem', self.modem_props())
        self.ad.emit('/', 'org.ofono.Manager', 'ModemAdded', V('(oa{sv})', (self.opath, self.modem_props())))
        log('modem', self.opath, '<-', self.mpath)
        for c in self.p(VOICE, 'Calls', []) or []:
            self.ensure_call(c)

    def stop(self):
        was = self.registered
        self.registered = False
        if was:
            self.ad.emit('/', 'org.ofono.Manager', 'ModemRemoved', V('(o)', (self.opath,)))
            log('modem', self.opath, 'removed')
        for c in list(self.calls.values()):
            c.drop(emit=False)
        for msg in list(self.msgs.values()):
            msg.drop(emit=False)
        for cpath in list(self.call_wait):
            self.call_gone(cpath)
        for spath in self.sms_rx:
            self.ad.cache.pop(spath, None)
        self.sms_rx.clear()
        for iface in list(self.regs):
            self.ad.conn.unregister_object(self.regs.pop(iface))
            self.ad.snap.pop((self.opath, iface), None)
        if self.sim_path:
            self.ad.cache.pop(self.sim_path, None)

    def new_card(self):
        # A modem and its card can both return with their original object paths.
        self.card_version += 1
        self.reports = False
        self.last_net = {'NetworkRequest': '', 'NetworkNotification': ''}
        for cpath in list(self.call_wait):
            self.call_gone(cpath)
        for spath in self.sms_rx:
            self.ad.cache.pop(spath, None)
        self.sms_rx.clear()
        self.sms_seen.clear()
        for msg in list(self.msgs.values()):
            msg.drop()

    def operation_version(self, iface):
        return (self.card_version, self.interface_version[iface])

    def current(self, version, iface):
        return (self.registered and self.ad.modems.get(self.mpath) is self and self.has(iface)
                and version == self.operation_version(iface))

    def watch_sim(self):
        sim = self.p(MI, 'Sim', '/') or '/'
        path = sim if sim != '/' else None
        if self.sim_path != path:
            if self.sim_path:
                self.ad.cache.pop(self.sim_path, None)
            self.new_card()
            self.sim_path = path
        version = self.card_version

        def valid():
            return self.ad.modems.get(self.mpath) is self and self.card_version == version

        def loaded(ok):
            if valid():
                (self.refresh if self.registered else self.go_live)()

        if not self.sim_path:
            loaded(False)
            return
        self.ad.fetch(self.sim_path, SIMI, loaded, valid=valid)

    def ofono_ifaces(self):
        out = ['org.ofono.SimManager']
        if self.has(M3):
            out.append('org.ofono.NetworkRegistration')
        if self.has(VOICE):
            out.append('org.ofono.VoiceCallManager')
        if self.has(MSG):
            out.append('org.ofono.MessageManager')
        if self.has(USSD):
            out.append('org.ofono.SupplementaryServices')
        return out

    def sync_ifaces(self):
        want = ['org.ofono.Modem'] + self.ofono_ifaces()
        for iface in want:
            if iface not in self.regs:
                self.regs[iface] = self.ad.conn.register_object(self.opath, INFO[iface], self.method, None, None)
        for iface in list(self.regs):
            if iface not in want:
                self.ad.conn.unregister_object(self.regs.pop(iface))
                self.ad.snap.pop((self.opath, iface), None)
                if iface == 'org.ofono.VoiceCallManager':
                    for c in list(self.calls.values()):
                        c.drop(emit=False)
                    for cpath in list(self.call_wait):
                        self.call_gone(cpath)
                if iface == 'org.ofono.MessageManager':
                    for msg in list(self.msgs.values()):
                        msg.drop(emit=False)
                    for spath in self.sms_rx:
                        self.ad.cache.pop(spath, None)
                    self.sms_rx.clear()
        for iface in want:
            if iface != 'org.ofono.Modem' and (self.opath, iface) not in self.ad.snap:
                self.ad.snap[(self.opath, iface)] = self.iface_props(iface)

    def refresh(self):
        if not self.registered:
            return
        self.sync_ifaces()
        self.ad.publish(self.opath, 'org.ofono.Modem', self.modem_props())
        for iface in self.ofono_ifaces():
            self.ad.publish(self.opath, iface, self.iface_props(iface))

    def object_changed(self, path):
        if path in self.calls:
            self.calls[path].refresh()
        elif path in self.sms_tx:
            self.sms_tx[path].backend_state()
        elif path in self.sms_rx:
            self.sms_try(path)
        else:
            self.refresh()

    # ---- property builders ----
    def modem_props(self):
        state = self.p(MI, 'State', 0)
        power = self.p(MI, 'PowerState', None)
        ifaces = self.ofono_ifaces()
        feats = {'org.ofono.SimManager': 'sim', 'org.ofono.NetworkRegistration': 'net',
                 'org.ofono.MessageManager': 'sms', 'org.ofono.SupplementaryServices': 'ussd'}
        name = {'/a22x_sim1': 'A22x SIM 1', '/a22x_sim2': 'A22x SIM 2'}.get(self.opath, self.mpath)
        d = {'Powered': V('b', power != 1 if power is not None else state >= 3),
             'Online': V('b', state >= 6), 'Lockdown': V('b', False), 'Name': V('s', name),
             'Interfaces': V('as', ifaces), 'Features': V('as', [feats[i] for i in ifaces if i in feats]),
             'Type': V('s', 'hardware')}
        for k in ('Manufacturer', 'Model', 'Revision'):
            v = self.p(MI, k, '')
            if v:
                d[k] = V('s', v)
        serial = self.p(MI, 'EquipmentIdentifier', '') or self.p(M3, 'Imei', '')
        if serial:
            d['Serial'] = V('s', serial)
        if (self.p(MI, 'AccessTechnologies', 0) or 0) & (1 << 14):
            d['Capabilities'] = V('as', ['lte'])
        return d

    def iface_props(self, iface):
        if iface == 'org.ofono.SimManager':
            return self.sim_props()
        if iface == 'org.ofono.NetworkRegistration':
            return self.net_props()
        if iface == 'org.ofono.VoiceCallManager':
            nums = self.p(SIMI, 'EmergencyNumbers', None, self.sim_path) if self.sim_path else None
            return {'EmergencyNumbers': V('as', list(nums or []))}
        if iface == 'org.ofono.MessageManager':
            return {'UseDeliveryReports': V('b', self.reports)}
        if iface == 'org.ofono.SupplementaryServices':
            return {'State': V('s', self.ussd_state())}
        return {}

    def sim_props(self):
        # MM Active indicates selection, not physical presence or registration.
        # A PIN-locked card remains accessible via the current SIM object.
        present = bool(self.sim_path) and SIMI in self.ad.cache.get(self.sim_path, {})
        d = {'Present': V('b', present)}
        if not present:
            return d

        def s(n):
            return self.p(SIMI, n, '', self.sim_path) or ''
        if s('Imsi'):
            d['SubscriberIdentity'] = V('s', s('Imsi'))
        if s('OperatorName'):
            d['ServiceProviderName'] = V('s', s('OperatorName'))
        op = s('OperatorIdentifier')
        if len(op) in (5, 6) and op.isdigit():
            d['MobileCountryCode'], d['MobileNetworkCode'] = V('s', op[:3]), V('s', op[3:])
        if s('SimIdentifier'):
            d['CardIdentifier'] = V('s', s('SimIdentifier'))
        d['SubscriberNumbers'] = V('as', list(self.p(MI, 'OwnNumbers', []) or []))
        lock = self.p(MI, 'UnlockRequired', 0)
        if lock in LOCKS:
            d['PinRequired'] = V('s', LOCKS[lock])
        if self.has(M3):
            fac = self.p(M3, 'EnabledFacilityLocks', 0) or 0
            d['LockedPins'] = V('as', ['pin'] if fac & 1 else [])
        return d

    def net_props(self):
        status = REG_STATE.get(self.p(M3, 'RegistrationState', 4), 'unknown')
        on = status in ('registered', 'roaming')
        d = {'Status': V('s', status), 'Name': V('s', (self.p(M3, 'OperatorName', '') or '') if on else '')}
        code = self.p(M3, 'OperatorCode', '') or ''
        if on and len(code) in (5, 6) and code.isdigit():
            d['MobileCountryCode'], d['MobileNetworkCode'] = V('s', code[:3]), V('s', code[3:])
        sq = self.p(MI, 'SignalQuality', None)
        if sq is not None:
            d['Strength'] = V('y', max(0, min(100, int(sq[0]))))
        act = self.p(MI, 'AccessTechnologies', 0) or 0
        for bits, name in TECH:
            if on and act & bits:
                d['Technology'] = V('s', name)
                break
        return d

    # ---- oFono method dispatch ----
    def method(self, conn, sender, path, iface, method, params, inv):
        if not self.registered:
            inv.return_dbus_error(ERR + 'Failed', 'modem is gone')
            return
        if method == 'GetProperties':
            props = self.modem_props() if iface == 'org.ofono.Modem' else self.iface_props(iface)
            inv.return_value(V('(a{sv})', (props,)))
            return
        h = getattr(self, 'm_%s_%s' % (iface.rsplit('.', 1)[-1], method), None)
        if h is None:
            inv.return_dbus_error(ERR + 'NotImplemented', '%s.%s has no backend equivalent' % (iface, method))
            return
        if method == 'SetProperty':   # keep the variant's own type for the checks
            h(inv, params.get_child_value(0).get_string(), params.get_child_value(1).get_variant())
        else:
            h(inv, *params.unpack())

    def reply_mm(self, inv, out=None):
        """Callback for an MM call whose result the oFono caller does not need."""
        def done(r, err):
            if err is not None:
                inv.return_dbus_error(*ofono_error(err))
            else:
                inv.return_value(out)
        return done

    # Modem
    def m_Modem_SetProperty(self, inv, name, value):
        if name in ('Powered', 'Online'):
            if value.get_type_string() != 'b':
                inv.return_dbus_error(ERR + 'InvalidArguments', 'boolean expected')
            elif self.modem_props()[name].get_boolean() == value.get_boolean():
                inv.return_value(None)
            else:
                # Radio power and flight mode belong to the backend (Modem/1 lifecycle); not mapped here.
                inv.return_dbus_error(ERR + 'NotImplemented', '%s is controlled by the backend' % name)
        elif name == 'Lockdown':
            inv.return_dbus_error(ERR + 'NotImplemented', 'Lockdown is not supported')
        else:
            inv.return_dbus_error(ERR + 'InvalidArguments', 'unknown or read-only property')

    # SimManager
    def _sim(self, inv, method, args, sig):
        if not self.sim_path:
            inv.return_dbus_error(ERR + 'NotImplemented', 'no SIM object')
            return
        self.ad.mm(self.sim_path, SIMI, method, V(sig, args), None, self.reply_mm(inv), LONG)

    def m_SimManager_SetProperty(self, inv, name, value):
        inv.return_dbus_error(ERR + 'NotImplemented', 'SIM properties are read-only in this adapter')

    def m_SimManager_EnterPin(self, inv, kind, pin):
        if kind != 'pin':
            inv.return_dbus_error(ERR + 'NotImplemented', 'only "pin"')
        else:
            self._sim(inv, 'SendPin', (pin,), '(s)')

    def m_SimManager_ResetPin(self, inv, kind, puk, pin):
        if kind != 'puk':
            inv.return_dbus_error(ERR + 'NotImplemented', 'only "puk"')
        else:
            self._sim(inv, 'SendPuk', (puk, pin), '(ss)')

    def m_SimManager_ChangePin(self, inv, kind, old, new):
        if kind != 'pin':
            inv.return_dbus_error(ERR + 'NotImplemented', 'only "pin"')
        else:
            self._sim(inv, 'ChangePin', (old, new), '(ss)')

    def m_SimManager_LockPin(self, inv, kind, pin):
        if kind != 'pin':
            inv.return_dbus_error(ERR + 'NotImplemented', 'only "pin"')
        else:
            self._sim(inv, 'EnablePin', (pin, True), '(sb)')

    def m_SimManager_UnlockPin(self, inv, kind, pin):
        if kind != 'pin':
            inv.return_dbus_error(ERR + 'NotImplemented', 'only "pin"')
        else:
            self._sim(inv, 'EnablePin', (pin, False), '(sb)')

    # NetworkRegistration: the backend has no Register/Scan and no operator objects.
    def m_NetworkRegistration_GetOperators(self, inv):
        inv.return_value(V('(a(oa{sv}))', ([],)))

    # VoiceCallManager
    def m_VoiceCallManager_GetCalls(self, inv):
        calls = [(c.opath, c.props()) for c in sorted(self.calls.values(), key=lambda c: c.opath) if c.reg]
        inv.return_value(V('(a(oa{sv}))', (calls,)))

    def m_VoiceCallManager_Dial(self, inv, number, clir):
        if not NUMBER.fullmatch(number):
            inv.return_dbus_error(ERR + 'InvalidFormat', 'number must match [+][0-9*#]{1,80}')
            return
        if clir in ('enabled', 'disabled'):
            inv.return_dbus_error(ERR + 'NotImplemented', 'the backend has no per-call CLIR override')
            return
        if clir not in ('', 'default'):
            inv.return_dbus_error(ERR + 'InvalidArguments', 'hide_callerid')
            return
        log('Dial on', self.opath, '->', self.mpath)
        version = self.operation_version(VOICE)

        def created(r, err):
            if err is not None:
                inv.return_dbus_error(*ofono_error(err))
                return
            if not self.current(version, VOICE):
                inv.return_dbus_error(ERR + 'Failed', 'line changed during call setup')
                return

            def have(call):
                if (call is None or call.done or call.mm_dir() != 2 or not self.current(version, VOICE)
                        or self.calls.get(call.mpath) is not call):
                    inv.return_dbus_error(ERR + 'Failed', 'the call ended before it could be reported')
                elif call.mm_state() == 0:
                    # CreateCall exports the outgoing object. Only Start initiates dialing.
                    def started(r2, e2):
                        if e2 is not None:
                            inv.return_dbus_error(*ofono_error(e2))
                        elif not self.current(version, VOICE) or call.done or self.calls.get(call.mpath) is not call:
                            inv.return_dbus_error(ERR + 'Failed', 'call no longer available')
                        else:
                            inv.return_value(V('(o)', (call.opath,)))
                    self.ad.mm(call.mpath, CALL, 'Start', None, None, started, LONG)
                else:
                    inv.return_value(V('(o)', (call.opath,)))
            self.ensure_call(r[0], have)
        self.ad.mm(self.mpath, VOICE, 'CreateCall', V('(a{sv})', ({'number': V('s', number)},)), '(o)', created, LONG)

    def m_VoiceCallManager_HangupAll(self, inv):
        for c in self.calls.values():
            c.local = True
        self.ad.mm(self.mpath, VOICE, 'HangupAll', None, None, self.reply_mm(inv), LONG)

    def m_VoiceCallManager_HoldAndAnswer(self, inv):
        self.ad.mm(self.mpath, VOICE, 'HoldAndAccept', None, None, self.reply_mm(inv), LONG)

    def m_VoiceCallManager_ReleaseAndAnswer(self, inv):
        self.ad.mm(self.mpath, VOICE, 'HangupAndAccept', None, None, self.reply_mm(inv), LONG)

    def m_VoiceCallManager_SendTones(self, inv, tones):
        if not tones or any(t not in '0123456789*#ABCDabcd' for t in tones):
            inv.return_dbus_error(ERR + 'InvalidFormat', 'tones')
            return
        active = [c for c in self.calls.values() if c.mm_state() == 4]
        if not active:
            inv.return_dbus_error(ERR + 'Failed', 'no active call')
            return
        self.ad.mm(active[0].mpath, CALL, 'SendDtmf', V('(s)', (tones.upper(),)), None, self.reply_mm(inv), LONG)

    def ensure_call(self, cpath, cb=None):
        if cpath in self.calls:
            if cb:
                cb(self.calls[cpath])
            return
        if cpath in self.call_wait:
            if cb:
                self.call_wait[cpath].append(cb)
            return
        waiters = self.call_wait[cpath] = [cb] if cb else []
        version = self.operation_version(VOICE)

        def valid():
            return self.call_wait.get(cpath) is waiters and self.current(version, VOICE)

        def done(ok):
            if self.call_wait.get(cpath) is not waiters:
                return
            cbs = self.call_wait.pop(cpath, [])
            call = None
            if ok and self.registered and 'org.ofono.VoiceCallManager' in self.regs:
                if self.ad.cache[cpath][CALL].get('State', 0) != 7:
                    self.call_seq += 1
                    call = OfCall(self, cpath, '%s/voicecall%02d' % (self.opath, self.call_seq))
                    self.calls[cpath] = call
                    call.register()
            if call is None and self.current(version, VOICE):
                self.ad.cache.pop(cpath, None)
            for f in cbs:
                f(call)
        self.ad.fetch(cpath, CALL, done, valid=valid)

    def call_gone(self, cpath):
        for cb in self.call_wait.pop(cpath, []):
            cb(None)
        call = self.calls.get(cpath)
        if call:
            call.finish()

    # MessageManager
    def m_MessageManager_GetMessages(self, inv):
        inv.return_value(V('(a(oa{sv}))', ([(m.opath, m.props()) for m in self.msgs.values()],)))

    def m_MessageManager_SetProperty(self, inv, name, value):
        if name in ('Bearer', 'ServiceCenterAddress', 'Alphabet'):
            inv.return_dbus_error(ERR + 'NotImplemented', 'message setting is not supported')
        elif name != 'UseDeliveryReports' or value.get_type_string() != 'b':
            inv.return_dbus_error(ERR + 'InvalidArguments', 'expected UseDeliveryReports and a boolean')
        else:
            self.reports = value.get_boolean()
            self.refresh()
            inv.return_value(None)

    def m_MessageManager_SendMessage(self, inv, to, text):
        if len(to) > 64 or not re.fullmatch(r'\+?[0-9]{1,20}', to.replace(' ', '')) or not text:
            inv.return_dbus_error(ERR + 'InvalidFormat', 'recipient')
            return
        log('SendMessage on', self.opath, '->', self.mpath)
        version = self.operation_version(MSG)

        def created(r, err):
            if err is not None:
                inv.return_dbus_error(*ofono_error(err))
                return
            if not self.current(version, MSG) or r[0] == '/' or self.ad.owner_of(r[0]) or r[0] in self.sms_seen:
                inv.return_dbus_error(ERR + 'Failed', 'message no longer available on this line')
                return
            msg = self.new_message(r[0])
            inv.return_value(V('(o)', (msg.opath,)))
            msg.send()
        args = {'number': V('s', to), 'text': V('s', text)}
        if self.reports:
            args['delivery-report-request'] = V('b', True)
        self.ad.mm(self.mpath, MSG, 'Create', V('(a{sv})', (args,)), '(o)', created, LONG)

    def new_message(self, spath):
        self.msg_seq += 1
        msg = OfMessage(self, spath, '%s/message_%02d' % (self.opath, self.msg_seq))
        msg.register()
        return msg

    def sms_received(self, spath):
        if spath in self.sms_seen or spath in self.sms_rx or spath in self.sms_tx:
            return
        self.sms_rx.add(spath)
        version = self.operation_version(MSG)

        def valid():
            return self.current(version, MSG) and spath in self.sms_rx

        def loaded(ok):
            if valid():
                if ok:
                    self.sms_try(spath)
                else:
                    self.sms_rx.discard(spath)
        self.ad.fetch(spath, SMS, loaded, valid=valid)

    def sms_gone(self, spath):
        if spath in self.sms_tx:
            self.sms_tx[spath].drop()
        if spath in self.sms_rx:
            self.sms_rx.discard(spath)
            self.ad.cache.pop(spath, None)
        self.sms_seen.discard(spath)

    def sms_try(self, spath):
        props = self.ad.cache.get(spath, {}).get(SMS, {})
        state, pdu = props.get('State', 0), props.get('PduType', 1)
        if state == 2:          # RECEIVING: wait for the complete message
            return
        self.sms_rx.discard(spath)
        self.sms_seen.add(spath)
        self.ad.cache.pop(spath, None)
        if state != 3 or pdu == 3:   # only RECEIVED deliveries; status reports are not text messages
            return
        text = props.get('Text', '')
        if not text and props.get('Data'):
            log('binary SMS on', self.opath, 'not reported (no oFono text equivalent)')
            return
        sent, local = ofono_times(props.get('Timestamp', ''))
        info = {'Sender': V('s', props.get('Number', '')), 'SentTime': V('s', sent), 'LocalSentTime': V('s', local)}
        sig = 'ImmediateMessage' if props.get('Class', -1) == 0 else 'IncomingMessage'
        if 'org.ofono.MessageManager' in self.regs:
            self.ad.emit(self.opath, 'org.ofono.MessageManager', sig, V('(sa{sv})', (text, info)))
            log(sig, 'on', self.opath)

    # SupplementaryServices (USSD only; SS control strings go to the network as USSD, like MM does)
    def ussd_state(self):
        return USSD_STATE.get(self.p(USSD, 'State', 1), 'idle')

    def m_SupplementaryServices_Initiate(self, inv, command):
        if not command:
            inv.return_dbus_error(ERR + 'InvalidFormat', 'empty command')
            return
        if self.ussd_busy or self.ussd_state() != 'idle':
            inv.return_dbus_error(ERR + 'InProgress', 'a USSD session is active')
            return
        self.ussd_busy = True
        log('USSD Initiate on', self.opath, '->', self.mpath)

        def done(r, err):
            self.ussd_busy = False
            if err is not None:
                inv.return_dbus_error(*ofono_error(err))
            else:
                inv.return_value(V('(sv)', ('USSD', V('s', r[0]))))
            self.refresh()
        self.ad.mm(self.mpath, USSD, 'Initiate', V('(s)', (command,)), '(s)', done, LONG)

    def m_SupplementaryServices_Respond(self, inv, reply):
        if self.ussd_busy:
            inv.return_dbus_error(ERR + 'InProgress', 'waiting for the network')
            return
        if self.ussd_state() != 'user-response':
            inv.return_dbus_error(ERR + 'NotActive', 'the network is not waiting for a response')
            return
        self.ussd_busy = True

        def done(r, err):
            self.ussd_busy = False
            if err is not None:
                inv.return_dbus_error(*ofono_error(err))
            else:
                inv.return_value(V('(s)', (r[0],)))
            self.refresh()
        self.ad.mm(self.mpath, USSD, 'Respond', V('(s)', (reply,)), '(s)', done, LONG)

    def m_SupplementaryServices_Cancel(self, inv):
        if self.ussd_state() == 'idle' and not self.ussd_busy:
            inv.return_dbus_error(ERR + 'NotActive', 'no USSD session')
            return
        self.ad.mm(self.mpath, USSD, 'Cancel', None, None, self.reply_mm(inv), LONG)

    def ussd_network(self, changed):
        """Network-initiated USSD. While our own Initiate/Respond is pending, its answer is the method reply."""
        for prop, sig in (('NetworkRequest', 'RequestReceived'), ('NetworkNotification', 'NotificationReceived')):
            if prop not in changed:
                continue
            text, before = changed[prop], self.last_net[prop]
            self.last_net[prop] = text
            if text and text != before and not self.ussd_busy and 'org.ofono.SupplementaryServices' in self.regs:
                self.ad.emit(self.opath, 'org.ofono.SupplementaryServices', sig, V('(s)', (text,)))


class OfCall:
    def __init__(self, modem, mpath, opath):
        self.m, self.mpath, self.opath = modem, mpath, opath
        self.reg = None
        self.local = False
        self.start_time = None
        self.done = False

    def _c(self):
        return self.m.ad.cache.get(self.mpath, {}).get(CALL, {})

    def mm_state(self):
        return self._c().get('State', 0)

    def mm_dir(self):
        return self._c().get('Direction', 0)

    def props(self):
        c = self._c()
        state = 'disconnected' if self.done else CALL_STATE.get(c.get('State', 0)) or (
            'incoming' if c.get('Direction', 0) == 1 else 'dialing')
        if state == 'active' and self.start_time is None:
            self.start_time = datetime.datetime.now().astimezone().strftime(OFMT)
        number = c.get('Number', '') or ''
        emerg = (self.m.p(SIMI, 'EmergencyNumbers', [], self.m.sim_path) or []) if self.m.sim_path else []
        d = {'State': V('s', state), 'LineIdentification': V('s', number), 'Name': V('s', ''),
             'Multiparty': V('b', bool(c.get('Multiparty', False))),
             'Emergency': V('b', bool(number) and c.get('Direction', 0) == 2 and number in emerg)}
        if self.start_time:
            d['StartTime'] = V('s', self.start_time)
        return d

    def register(self):
        self.reg = self.m.ad.conn.register_object(self.opath, INFO['org.ofono.VoiceCall'], self.method, None, None)
        props = self.props()
        self.m.ad.publish(self.opath, 'org.ofono.VoiceCall', props)
        self.m.ad.emit(self.m.opath, 'org.ofono.VoiceCallManager', 'CallAdded', V('(oa{sv})', (self.opath, props)))
        log('call', self.opath, '<-', self.mpath, props['State'].get_string())

    def refresh(self):
        if self.done or not self.reg:
            return
        if self.mm_state() == 7:
            self.finish()
        else:
            self.m.ad.publish(self.opath, 'org.ofono.VoiceCall', self.props())

    def finish(self):
        """MM call terminated or deleted: DisconnectReason (only when known), State disconnected, CallRemoved."""
        if self.done:
            return
        self.done = True
        if self.reg:
            if self.local:
                self.m.ad.emit(self.opath, 'org.ofono.VoiceCall', 'DisconnectReason', V('(s)', ('local',)))
            self.m.ad.publish(self.opath, 'org.ofono.VoiceCall', self.props())
        GLib.idle_add(self.drop)

    def drop(self, emit=True):
        if self.reg:
            if emit and self.m.registered:
                self.m.ad.emit(self.m.opath, 'org.ofono.VoiceCallManager', 'CallRemoved', V('(o)', (self.opath,)))
            self.m.ad.conn.unregister_object(self.reg)
            self.reg = None
            self.m.ad.snap.pop((self.opath, 'org.ofono.VoiceCall'), None)
            log('call', self.opath, 'removed')
        self.done = True
        if self.m.calls.get(self.mpath) is self:
            self.m.calls.pop(self.mpath)
            self.m.ad.cache.pop(self.mpath, None)
        return False

    def method(self, conn, sender, path, iface, method, params, inv):
        if self.done:
            inv.return_dbus_error(ERR + 'Failed', 'call is disconnected')
            return
        if method == 'GetProperties':
            inv.return_value(V('(a{sv})', (self.props(),)))
        elif method == 'Answer':
            if CALL_STATE.get(self.mm_state()) != 'incoming':
                inv.return_dbus_error(ERR + 'Failed', 'call is not incoming')
            else:
                self.m.ad.mm(self.mpath, CALL, 'Accept', None, None, self.m.reply_mm(inv), LONG)
        elif method == 'Hangup':
            self.local = True
            self.m.ad.mm(self.mpath, CALL, 'Hangup', None, None, self.m.reply_mm(inv), LONG)
        else:
            inv.return_dbus_error(ERR + 'NotImplemented', method)


class OfMessage:
    """Outgoing message: pending -> sent/failed, then removed (as oFono does when a message reaches a final state)."""

    def __init__(self, modem, spath, opath):
        self.m, self.spath, self.opath = modem, spath, opath
        self.state = 'pending'
        self.sending = False
        self.reg = None

    def props(self):
        return {'State': V('s', self.state)}

    def register(self):
        self.reg = self.m.ad.conn.register_object(self.opath, INFO['org.ofono.Message'], self.method, None, None)
        self.m.msgs[self.opath] = self
        self.m.sms_tx[self.spath] = self
        self.m.ad.cache.setdefault(self.spath, {})
        self.m.ad.publish(self.opath, 'org.ofono.Message', self.props())
        self.m.ad.emit(self.m.opath, 'org.ofono.MessageManager', 'MessageAdded',
                       V('(oa{sv})', (self.opath, self.props())))

    def send(self):
        # A provider may acknowledge queuing before the network response. Only
        # Sms.State=SENT proves submission. Never issue Send twice.
        def live():
            return self.reg and self.state == 'pending' and self.m.sms_tx.get(self.spath) is self

        def queried(r, err):
            if live() and err is None and not self.sending and r[0] in (4, 5):
                self.observe(r[0])

        def done(r, err):
            if not live():
                return
            if err is None or ofono_error(err)[0] == ERR + 'Timedout':
                if not self.sending:
                    self.m.ad.mm(self.spath, DPROPS, 'Get', V('(ss)', (SMS, 'State')), '(v)', queried)
            else:
                log('SMS send failed on', self.m.opath, err.code)
                self.final('failed')
        self.m.ad.mm(self.spath, SMS, 'Send', None, None, done, LONG)

    def backend_state(self):
        self.observe(self.m.ad.cache.get(self.spath, {}).get(SMS, {}).get('State'))

    def observe(self, state):
        if state == 5:
            self.final('sent')
        elif state == 4:
            self.sending = True
        elif state == 0 and self.sending:
            # Submission was not confirmed. oFono has no separate unknown state.
            self.final('failed')

    def final(self, state):
        if self.state != 'pending' or not self.reg:
            return
        self.state = state
        self.m.ad.publish(self.opath, 'org.ofono.Message', self.props())
        log('message', self.opath, state)
        GLib.idle_add(self.drop)

    def drop(self, emit=True):
        if self.reg:
            if emit and self.m.registered:
                self.m.ad.emit(self.m.opath, 'org.ofono.MessageManager', 'MessageRemoved', V('(o)', (self.opath,)))
            self.m.ad.conn.unregister_object(self.reg)
            self.reg = None
            self.m.ad.snap.pop((self.opath, 'org.ofono.Message'), None)
        if self.m.msgs.get(self.opath) is self:
            self.m.msgs.pop(self.opath)
        if self.m.sms_tx.get(self.spath) is self:
            self.m.sms_tx.pop(self.spath)
            self.m.sms_seen.add(self.spath)
            self.m.ad.cache.pop(self.spath, None)
        return False

    def method(self, conn, sender, path, iface, method, params, inv):
        if method == 'GetProperties':
            inv.return_value(V('(a{sv})', (self.props(),)))
        elif method == 'Cancel':
            inv.return_dbus_error(ERR + 'AccessDenied', 'the message was already handed to the backend')
        else:
            inv.return_dbus_error(ERR + 'NotImplemented', method)


def main():
    addr = os.environ.get('A22X_OFONO_BUS')
    if addr:
        conn = Gio.DBusConnection.new_for_address_sync(
            addr, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
            None, None)
    else:
        conn = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
    loop = GLib.MainLoop()
    status = {'code': 0}
    adapter = Adapter(conn)

    def lost(c, name):
        log('could not own', name, '(another oFono running?)')
        status['code'] = 1 if c is None or c.is_closed() else 73
        loop.quit()
    owner = Gio.bus_own_name_on_connection(conn, OF, Gio.BusNameOwnerFlags.DO_NOT_QUEUE,
                                           adapter.start_owned, lost)
    try:  # GLib >= 2.86 moved this to GLibUnix; older images (Mobian/Ubuntu Touch) only have GLib.unix_signal_add
        gi.require_version('GLibUnix', '2.0')
        from gi.repository import GLibUnix
        add_signal = GLibUnix.signal_add
    except (ImportError, ValueError, AttributeError):  # Debian 13 PyGObject: GLibUnix exists without signal_add
        add_signal = GLib.unix_signal_add
    for s in (signal.SIGTERM, signal.SIGINT):
        add_signal(GLib.PRIORITY_HIGH, s, lambda *_: (loop.quit(), False)[1])
    try:
        loop.run()
    finally:
        Gio.bus_unown_name(owner)
    return status['code']


if __name__ == '__main__':
    sys.exit(main())
