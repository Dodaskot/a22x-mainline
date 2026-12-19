"""Offline MM peer over an anonymous socket pair. All radio files are in memory."""
from contextlib import suppress
from io import BytesIO, StringIO
import os
from pathlib import Path
import socket
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from gi.repository import Gio, GLib

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_simple_status import implementation

RUN = 9_000_000
NOW = RUN + 90_000_000_000
MAX = 2**64 - 1
STATE = dict(t_first=9, finished=0, stop=0, error=0, blocked=0)


def row(**overrides):
    fields = dict(version=2, run_ns=RUN, channel=195, boundary=1, card_event=2,
                  cs_event=0, ps_event=3, epoch=1, events=3, status='READY',
                  cs=-1, ps=2, cs_act=-1, ps_act=33)
    fields.update(overrides)
    return (' '.join(f'{k}={v}' for k, v in fields.items()) + '\n').encode('ascii')


def nr(scg=1, stamp=RUN, **changes):
    return row(version=1, observed_boot_ns=stamp, scg=scg, **changes)


def peer(sock):
    stream = Gio.UnixConnection(socket=Gio.Socket.new_from_fd(sock.detach()))
    return Gio.DBusConnection.new_sync(stream, None, Gio.DBusConnectionFlags.NONE, None, None)


class SecondaryNR(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with patch.dict(os.environ, {}, clear=True):
            cls.m = implementation()

    def setUp(self):
        m = self.m
        self.now = NOW
        self.changes = []
        self.server, self.client = map(peer, socket.socketpair())
        self.addCleanup(self.close)
        self.client.signal_subscribe(None, m.DBUS_PROPS, 'PropertiesChanged', None, None,
                                     Gio.DBusSignalFlags.NONE, self.changed)
        with patch.dict(os.environ, {}, clear=True):
            self.line = m.AutomaticCard(f'{RUN},1,2')
        self.line.closed = True  # Never schedule settings commands.
        self.d = m.Modemd.__new__(m.Modemd)
        self.d.mms = SimpleNamespace(reserved=lambda *_: False)
        self.d.sim2 = self.line
        self.d.data2 = m.Sim2Data.__new__(m.Sim2Data)
        self.d.data2.owner = self.d
        self.d.data2.connected = lambda: False
        self.d.data2.pending = None
        self.line.plane = self.d.data2
        self.line.exchange = lambda *_: self.fail('unexpected settings operation')
        self.frame = nr()
        self.rows = []
        self.reads = []
        self.enterContext(patch.object(m, 'open', self.open, create=True))
        self.enterContext(patch.object(m, 'time', SimpleNamespace(
            CLOCK_BOOTTIME=7, clock_gettime_ns=lambda clock: self.now if clock == 7 else 0)))
        self.enterContext(patch.dict(m.PROPS[m.MODEM][m.MM_MODEM], {
            'State': m.V('i', m.REGISTERED), 'AccessTechnologies': m.V('u', m.LTE | m.NR)}))
        for iface in (m.MM_MODEM, m.MM_MODEM + '.Simple'):
            self.server.register_object(m.MODEM, m.info(iface, m.XML[iface]), self.d.call, self.d.get, None)

    def close(self):
        for bus in (self.server, self.client):
            with suppress(GLib.Error):
                bus.close_sync(None)

    def changed(self, bus, sender, path, iface, name, args):
        self.changes.append((path, args.unpack()))

    def open(self, path, mode, **kwargs):
        m = self.m
        self.reads.append(path)
        if path == m.SIM_STATUS:
            self.assertEqual(mode, 'rt')
            return StringIO('SIM1 READY events=2 latest=READY query=NOT_SENT\n'
                            'SIM2 READY events=2 latest=READY query=NOT_SENT\n')
        self.assertEqual(mode, 'rb')
        if path == m.STATE:
            return BytesIO(' '.join(f'{k}={v}' for k, v in STATE.items()).encode('ascii'))
        if path == m.SIM2_V2_STATE:
            return BytesIO(self.rows.pop(0))
        if path == m.SIM2_NR_V1:
            if isinstance(self.frame, OSError):
                raise self.frame
            return BytesIO(self.frame)
        self.fail('unexpected file')

    def poll(self, first, last=None):
        self.rows = [first, first if last is None else last]
        self.reads.clear()
        self.line.poll(self.server, STATE)
        self.assertFalse(self.rows)

    def call(self, path, iface, method, parameters=None):
        loop, responses = GLib.MainLoop(), []

        def done(bus, result):
            responses.append(result)
            loop.quit()

        self.client.call(None, path, iface, method, parameters, None, Gio.DBusCallFlags.NONE, 1500, None, done)
        loop.run()
        return self.client.call_finish(responses[0]).get_child_value(0)

    def mask(self, expected, primary=False):
        m = self.m
        path = m.MODEM if primary else m.MODEM2
        props = self.call(path, m.DBUS_PROPS, 'GetAll', m.V('(s)', (m.MM_MODEM,)))
        status = self.call(path, m.MM_MODEM + '.Simple', 'GetStatus')
        for data, key in [(props, 'AccessTechnologies'), (status, 'access-technologies')]:
            self.assertEqual(data.lookup_value(key, None).get_type_string(), 'u')
            self.assertEqual(data.unpack()[key], expected)
        return props.unpack()

    def attach(self):
        self.poll(row(ps_event=0, events=2, ps=-1, ps_act=-1))
        self.frame = nr(0)
        self.poll(row())
        self.mask(self.m.LTE)
        self.changes.clear()

    def test_scg_only_transitions_on_the_wire(self):
        m = self.m
        self.attach()
        self.line.signal_set((67, True))
        self.assertEqual(self.mask(m.LTE)['SignalQuality'], (67, True))
        for active, changed in [(1, True), (1, False), (0, True), (0, False), (1, True)]:
            self.changes.clear()
            self.frame = nr(active)
            self.poll(row())
            self.assertEqual([x for x in self.reads if x in (m.SIM2_V2_STATE, m.SIM2_NR_V1)],
                             [m.SIM2_V2_STATE, m.SIM2_NR_V1, m.SIM2_V2_STATE])
            expected = m.LTE | (m.NR if active else 0)
            self.assertEqual(self.mask(expected)['SignalQuality'], (67, True))
            self.mask(m.LTE | m.NR, primary=True)
            signal = (m.MODEM2, (m.MM_MODEM, {'AccessTechnologies': expected}, []))
            self.assertEqual(self.changes, [signal] if changed else [])

    def test_old_kernel_bad_records_and_io_errors_clear_the_bit(self):
        self.attach()
        m = self.m
        for bad in [FileNotFoundError(), BlockingIOError(), OSError(), b'', b'\xff', b'x' * 513,
                    nr()[:-1], nr() + b'\n', nr() + nr(), nr(scg=2), nr(scg='01'),
                    nr(stamp=0), nr(stamp=RUN-1), nr(stamp=NOW+1), nr(stamp=MAX),
                    nr(stamp='0' + str(RUN)), nr(channel=193), nr(epoch=0), nr(ps=6),
                    nr(ps_act=3), nr(cs_event=4, cs=2, cs_act=33, events=4),
                    nr(card_event=1), nr(boundary=2), nr(run_ns=RUN-1),
                    nr().replace(b'version=1', b'version=2'), nr().replace(b'epoch=1', b'epoch=01')]:
            self.frame = nr(stamp=NOW)
            self.poll(row())
            self.mask(m.LTE | m.NR)
            self.frame = bad
            self.changes.clear()
            self.poll(row())
            self.mask(m.LTE)
            self.assertEqual(self.changes, [(m.MODEM2, (m.MM_MODEM, {'AccessTechnologies': m.LTE}, []))])

    def test_ps_eligibility_and_clock_boundaries(self):
        m = self.m
        for fields, expected in [({}, True), ({'ps': 6}, True), ({'ps': 1}, False),
                                 ({'ps_act': 3}, False), ({'ps_event': 2, 'card_event': 3}, False),
                                 (dict(ps_event=0, ps=-1, ps_act=-1, cs_event=3, cs=2, cs_act=33), False),
                                 (dict(status='PIN_REQUIRED', card_event=1, ps_event=0, ps=-1, ps_act=-1), False)]:
            e = m.slot2_v2(row(**fields).decode('ascii'))
            self.assertIsNotNone(e)
            self.frame = nr(**fields)
            self.assertIs(m.slot2_nr(e), expected)
        self.frame = nr(stamp=MAX-1)
        self.now = MAX-1
        e = m.slot2_v2(row().decode('ascii'))
        self.assertTrue(m.slot2_nr(e))
        self.now = MAX
        self.assertFalse(m.slot2_nr(e))

    def test_changed_bracket_and_older_ps_cannot_authorize_nr(self):
        self.poll(row())
        self.assertFalse(self.line.objects[self.m.MODEM2][self.m.MM_MODEM]['AccessTechnologies'].unpack())
        self.poll(row(), row(ps_event=4, events=4, ps=6))
        self.assertFalse(self.line.objects)

    def test_card_replacement_does_not_inherit_active_scg(self):
        self.attach()
        self.frame = nr()
        self.poll(row())
        self.mask(self.m.LTE | self.m.NR)
        replacement = dict(epoch=2, boundary=4, card_event=4, ps_event=5, events=5)
        self.poll(row(**replacement))
        self.mask(self.m.LTE)
        self.frame = nr(**replacement)
        self.poll(row(**replacement))
        self.mask(self.m.LTE | self.m.NR)

    def test_pre_attachment_ps_requires_independent_confirmation(self):
        m = self.m
        e = m.slot2_v2(row().decode('ascii'))
        self.line.contact = self.server
        d = self.line.domains
        d.anchor, d.visible = e, True
        d.ps, d.cs = (2, 33, RUN), (2, 33, RUN)
        d.current = lambda event: event == d.anchor
        self.poll(row())
        self.mask(m.LTE | m.NR)
        self.frame = nr(0)
        self.poll(row())
        self.mask(m.LTE)
        d.drop()
        self.line.refresh_mode()
        self.assertEqual(self.line.objects[m.MODEM2][m.MM_MODEM]['AccessTechnologies'].unpack(), 0)

    def test_readonly_v2_preserves_other_technologies_and_drops_nr_on_unequal_pair(self):
        m = self.m
        self.line = self.d.sim2 = m.ReadOnlySlot2V2()
        self.line.plane = self.d.data2
        self.poll(row(status='NO_REPORT', epoch=0, boundary=0, events=0, card_event=0,
                      ps_event=0, ps=-1, ps_act=-1))
        self.poll(row())
        self.mask(m.LTE | m.NR)
        changes = dict(events=4, cs_event=4, cs=2, cs_act=3)
        self.poll(row(), row(**changes))
        self.mask(m.LTE | m.EDGE)
        self.frame = nr(**changes)
        self.poll(row(**changes))
        self.mask(m.LTE | m.EDGE | m.NR)
        self.poll(row(events=5, ps_event=5, ps=1, ps_act=33, cs_event=4, cs=2, cs_act=3))
        self.mask(m.EDGE)


if __name__ == '__main__':
    unittest.main()
