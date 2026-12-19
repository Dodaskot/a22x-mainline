"""Public MM calls and D18 lane decisions. Only in-memory devices and documentation addresses."""
import importlib.util
import os
from pathlib import Path
import sys
import types
import unittest
from unittest.mock import patch

LIB = Path(__file__).resolve().parents[1] / 'root-usr/lib/a22x/lib'
AUTO = LIB / 'a22x-d17-auto-v1'
SAMPLE = ('version=2 run_ns=20021786385 channel=195 boundary=9 card_event=9 cs_event=16 '
          'ps_event=19 epoch=5 events=19 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n')


class Invocation:
    value = error = None

    def return_value(self, value):
        self.value = value

    def return_dbus_error(self, name, message):
        self.error = name


class SelectionTest(unittest.TestCase):
    def setUp(self):
        spec = importlib.util.spec_from_file_location('d18', AUTO / 'a22x-modemd.py')
        self.m = m = importlib.util.module_from_spec(spec)
        with patch.object(sys, 'path', [str(LIB / 'a22x-modem'), str(AUTO / 'lib'), *sys.path]):
            spec.loader.exec_module(m)
        self.t = 24.0
        self.commands, self.writes, self.setup = [], [], []
        self.signals = []
        self.blocked = set()
        self.files = {m.DATA_SIM_FILE: '2\n'}
        self.sample = None
        m._read_text = self.read
        m.slot2_sample_now = lambda: self.sample
        m.airplane = lambda: False
        m.os = types.SimpleNamespace(path=types.SimpleNamespace(exists=self.exists), environ={
            'A22X_SIM2_AUTOMATIC': '1', 'A22X_SIM2_NMDEV': '1', 'A22X_PERSIM': '1'})
        m.time = types.SimpleNamespace(monotonic=lambda: self.t)
        m.subprocess = types.SimpleNamespace(run=self.fake_run, Popen=self.fake_process, DEVNULL=None)
        m.open = self.writer
        m.apn_auto = lambda _: (6, 'example', '', '')
        m.session_addresses = lambda: (None, dict(address='192.0.2.42', dns=['192.0.2.53']))
        self.d = d = m.Modemd()
        self.plane = d.data2
        d.bus = types.SimpleNamespace(emit_signal=lambda *a: self.signals.append(a))
        d.present = d.session = d.owns_bus_name = True
        d.sim_prev = 'READY'
        d.poll = lambda: True
        d.sim2.profile = types.SimpleNamespace(card=None, home='00101', work='submitted')
        self.plane.visible = lambda: True
        self.plane.refresh = lambda: None
        self.plane.kick = lambda: None
        self.plane.peer_busy = lambda _: False
        self.plane.enabled = (True, True)
        self.lane(0)

    def exists(self, path):
        return path in self.blocked or path == '/sys/class/net/a22x0'

    def read(self, path):
        if path not in self.files:
            raise FileNotFoundError(path)
        v = self.files[path]
        if isinstance(v, Exception):
            raise v
        return v

    def writer(self, path, mode):
        self.assertEqual((path, mode), (self.m.DATA_LANE, 'w'))
        from contextlib import nullcontext
        return nullcontext(types.SimpleNamespace(write=self.writes.append))

    def fake_run(self, argv, **kwargs):
        self.setup.append(argv)
        return types.SimpleNamespace(returncode=0)

    def fake_process(self, argv, **kwargs):
        self.commands.append(argv)
        return types.SimpleNamespace(poll=lambda: 0)

    def select(self, value):
        self.files[self.m.DATA_SIM_FILE] = value

    def lane(self, slot, **changes):
        stats = dict(lane=slot, phase=5, step=0, want=0, fail=0, switches=0)
        stats.update(changes)
        self.files[self.m.DATA_LANE] = ' '.join(f'{k}={v}' for k, v in stats.items())

    def reg(self, sample=SAMPLE):
        self.sample = self.m.slot2_v2(sample)
        self.assertIsNotNone(self.sample)
        self.d.sim2.profile.card = self.m.LocalSlot2.witness(self.sample)

    def step(self, t):
        self.t = t
        self.plane.poll()
        self.d.data_sim_poll({})

    def connect(self, k, *, bearer=False):
        m = self.m
        inv = Invocation()
        path = (m.BEARER, m.BEARER2)[k] if bearer else (m.MODEM, m.MODEM2)[k]
        iface = m.I + ('.Bearer' if bearer else '.Modem.Simple')
        args = m.V('()', ()) if bearer else m.V('(a{sv})', ({},))
        (self.plane if k else self.d).call(self.d.bus, ':1.30', path, iface, 'Connect', args, inv)
        return inv

    def refused(self, k):
        for bearer in (False, True):
            self.assertEqual(self.connect(k, bearer=bearer).error, self.m.I + '.Error.Core.WrongState')

    def test_proto5_cold_start(self):
        # Recorded ordering: old Modem/0 handed over at 30.945 s before SIM2 attached.
        self.d._data_reconnect = [27., 3]
        for t in (28.28, 31.03, 47.05, 91.17):
            self.step(t)
            self.refused(0)
            self.refused(1)
        self.reg()
        self.step(149)
        self.step(158.9)
        self.assertFalse(self.writes or self.commands or self.setup or self.d.connected())
        self.step(159)
        self.assertEqual(self.writes, ['1 ipv4v6 example'])
        self.lane(0, want=1)
        self.step(160)
        self.refused(0)
        self.lane(1, switches=1)
        self.refused(1)  # lane changed, even though no primary bearer was granted at boot
        self.step(163)
        self.assertEqual(self.commands, [['nmcli', 'device', 'connect', 'a22x-sim2']])
        self.assertEqual(self.connect(1).value.unpack(), (self.m.BEARER2,))
        self.assertFalse(self.d.connected())
        self.assertTrue(self.plane.connected())
        self.refused(0)

    def test_ps_loss_and_manual_backup(self):
        self.lane(1)
        self.reg()
        self.assertIsNone(self.connect(1).error)
        self.sample = None
        for t in (30, 55, 190, 560):
            self.step(t)
        self.assertEqual(self.writes, [])
        self.refused(0)
        self.select('1')
        self.step(570)
        self.assertFalse(self.plane.connected())
        self.assertEqual(self.writes, ['0'])
        self.lane(0, switches=2)
        self.step(574)
        self.assertEqual(self.commands, [['nmcli', 'device', 'connect', 'a22x-sim1']])
        self.assertEqual(self.connect(0).value.unpack(), (self.m.BEARER,))
        self.refused(1)

    def test_primary_release_and_recovery(self):
        self.select('1')
        self.assertIsNone(self.connect(0).error)
        self.select('2')
        self.step(50)
        self.assertFalse(self.d.connected())
        self.assertIsNone(self.d._nm_bound)
        self.d._data_reconnect = [54., 3]
        self.step(55)
        self.assertEqual(self.commands, [])
        with self.assertRaises(self.m._NMIncomplete):
            self.d._nm_stamp('up')
        self.refused(0)

    def test_registration_gap_never_consumes_the_switch_settle_time(self):
        self.select('1')
        self.assertIsNone(self.connect(0).error)
        self.select('2')
        self.reg()
        self.step(90)
        self.assertFalse(self.d.connected())
        self.step(100)
        self.lane(1)
        self.refused(1)
        self.step(102)
        self.assertIsNone(self.connect(1).error)

    def test_bad_preference_and_missing_lane(self):
        for bad in ('', '0', '3', '2 1', PermissionError(), BlockingIOError(), UnicodeError()):
            self.select(bad)
            self.step(60)
            self.refused(0)
            self.refused(1)
        self.select('1')
        clean = self.files[self.m.DATA_LANE]
        for bad in (FileNotFoundError(), TypeError(), '', clean + ' lane=0', clean.replace('step=0','step=-1')):
            self.files[self.m.DATA_LANE] = bad
            self.refused(0)
            self.refused(1)
        self.assertFalse(self.writes or self.commands or self.setup)

    def test_uncertain_lane_and_radio_off(self):
        self.select('1')
        for states in ({'step': 1}, {'phase': 4}, {'want': 1}, {'lane': 2}):
            self.lane(0, **states)
            self.refused(0)
        self.lane(0)
        for flag in (self.m.SWITCH, self.m.RADIO_OFF):
            self.blocked = {flag}
            self.refused(0)
            self.step(60)
        self.assertFalse(self.setup or self.writes or self.commands)

    def test_choice_changes_during_setup(self):
        for k in (0, 1):
            self.select(str(k+1))
            self.lane(k)
            self.m.session_addresses = lambda: (self.select(str(2-k)), dict(address='192.0.2.42', dns=[]))
            self.assertEqual(self.connect(k).error, self.m.I + '.Error.Core.WrongState')
            self.assertFalse(self.d.connected() or self.plane.connected())

    def test_new_card_restarts_dwell(self):
        self.reg()
        self.step(100)
        self.reg(SAMPLE.replace('epoch=5', 'epoch=6'))
        self.step(109)
        self.step(111)
        self.assertFalse(self.writes)
        self.step(119)
        self.assertEqual(self.writes, ['1 ipv4v6 example'])

    def test_new_card_cannot_reuse_old_apn(self):
        self.reg()
        self.step(100)
        self.sample = self.m.slot2_v2(SAMPLE.replace('epoch=5', 'epoch=6'))
        self.step(111)
        self.step(200)
        self.assertFalse(self.writes)

    def test_invalidated_switch_cannot_reconnect_wrong_slot(self):
        self.reg()
        self.step(100)
        self.step(111)
        self.lane(1)
        self.select('1')
        self.plane.peer_busy = lambda _: True
        self.step(116)
        self.step(120)
        self.assertEqual(self.commands, [])
        self.assertEqual(self.writes, ['1 ipv4v6 example'])

    def test_default_single_sim(self):
        del self.files[self.m.DATA_SIM_FILE]
        self.d.data2 = self.d.sim2 = None
        del self.files[self.m.DATA_LANE]
        self.assertEqual(self.connect(0).value.unpack(), (self.m.BEARER,))


if __name__ == '__main__':
    unittest.main()
