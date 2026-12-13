#!/usr/bin/env python3
"""Exercise the actual pair journal and preserved copies in new local directories only."""
import argparse
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import ui_pair as ui

d = ui.d
REF, PRE, OUT = None, None, None


class FakeGUI:
    def __init__(self):
        self.uid = os.getuid()
        self.generation = 1
        self.fail_wait = 0
        self.busy = False
        self.checks = 0
        self.interrupt_at = 0
        self.restart_count = 0

    def identity(self, pending=False):
        return self.generation, ':lab'

    def idle(self, identity):
        self.checks += 1
        if self.checks == self.interrupt_at:
            self.busy = True
        ui.require(identity == self.identity() and not self.busy, 'simulated active call')

    def health(self, plugin, old, witness):
        ui.require(old == self.identity(), 'simulated owner drift')

    def restart(self):
        self.restart_count += 1
        self.generation += 1

    def wait(self, plugin, old, witness):
        ui.require(self.identity() != old, 'old process')
        if self.fail_wait:
            self.fail_wait -= 1
            raise RuntimeError('simulated restart failure')
        return self.identity()


class Pair(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.base = (REF / 'usr/bin/gnome-calls').read_bytes()
        cls.old = (REF / str(d.PLUGIN).lstrip('/')).read_bytes()
        cls.pre = PRE.read_bytes()
        cls.new = ui.source(OUT)
        cls.prev = {'gnome-calls': (OUT / 'gnome-calls-before-d16').read_bytes(),
                    'libmm.so': (OUT / 'libmm-before-d16.so').read_bytes()}
        ui.require({k:ui.digest(v) for k,v in cls.prev.items()} == ui.d9.PINS, 'wrong D9 reference')
        ui.require([ui.digest(v) for v in (cls.base, cls.old, cls.pre)] ==
                   [d.BINARY, d.STOCK, ui.D13], 'wrong local reference')

    def setUp(self):
        self.enterContext(patch.object(d, 'command', side_effect=AssertionError('forbidden bus access')))
        self.enterContext(patch.object(ui.d9.d, 'command', side_effect=AssertionError('forbidden D9 bus access')))
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.app, self.plugin = self.root / 'gnome-calls', self.root / 'libmm.so'
        self.app.write_bytes(self.base)
        self.plugin.write_bytes(self.old)
        self.gui = FakeGUI()

    def baseline(self):
        return [ui.snapshot(self.plugin), ui.snapshot(self.app), ui.legacy(self.plugin, self.app)]

    def d13(self):
        d.transact(self.plugin, 'install', ui.D13, self.pre, self.gui)
        self.gui = FakeGUI()
        return self.baseline()

    def apply(self, action='install', data=None):
        data = self.new if action == 'install' and data is None else data
        return ui.transact(self.plugin, self.app, action, data, self.gui)

    def verify_installed(self):
        self.assertEqual(self.plugin.read_bytes(), self.new['libmm.so'])
        self.assertEqual(self.app.read_bytes(), self.new['gnome-calls'])
        self.assertEqual(ui.load_record(self.plugin)['status'], 'installed')

    def roundtrip(self):
        expected = self.baseline()
        self.assertEqual(self.apply('preflight'), 'baseline')
        self.assertEqual(self.apply(), 'installed')
        self.verify_installed()
        self.assertEqual(ui.snapshot(ui.backup(self.plugin)), expected[0])
        self.assertEqual(ui.snapshot(ui.backup(self.app)), expected[1])
        self.assertEqual(ui.legacy(self.plugin, self.app), expected[2])
        self.assertEqual(self.apply(), 'installed')
        self.assertEqual(self.apply('preflight'), 'installed')
        self.assertEqual(self.gui.restart_count, 1)
        self.assertEqual(self.apply('rollback'), 'baseline')
        self.assertEqual(self.baseline(), expected)
        self.assertEqual(self.apply('rollback'), 'baseline')
        self.assertEqual(self.gui.restart_count, 2)
        self.assertEqual(self.apply(), 'installed')
        self.assertEqual(self.apply('rollback'), 'baseline')
        self.assertEqual(self.baseline(), expected)

    def test_from_d13(self):
        self.d13()
        self.roundtrip()
        d.transact(self.plugin, 'rollback', ui.D13, None, self.gui)
        self.assertEqual(self.plugin.read_bytes(), self.old)

    def test_from_package(self):
        self.roundtrip()

    def previous(self, install=True):
        state = ui.d9.transact(self.plugin, self.app, 'install' if install else 'rollback',
                               self.prev if install else None, self.gui)
        self.assertEqual(state, 'installed' if install else 'baseline')
        self.gui = FakeGUI()
        return self.baseline()

    def test_from_verified_d9(self):
        self.previous()
        self.roundtrip()
        self.previous(False)
        self.assertEqual(self.app.read_bytes(), self.base)
        self.assertEqual(self.plugin.read_bytes(), self.old)

    def test_from_verified_d9_over_d13(self):
        self.d13()
        self.previous()
        self.roundtrip()
        self.previous(False)
        self.assertEqual(self.plugin.read_bytes(), self.pre)
        d.transact(self.plugin, 'rollback', ui.D13, None, self.gui)
        self.assertEqual(self.plugin.read_bytes(), self.old)

    def test_d9_already_rolled_back(self):
        self.previous()
        self.previous(False)
        self.roundtrip()

    def test_no_d9_journal(self):
        self.app.write_bytes(self.prev['gnome-calls'])
        self.plugin.write_bytes(self.prev['libmm.so'])
        with self.assertRaises(RuntimeError):
            self.apply()

    def test_missing_d9_backup(self):
        self.previous()
        ui.d9.backup(self.app).unlink()
        with self.assertRaises(RuntimeError):
            self.apply()

    def test_pending_d9_pair(self):
        self.previous()
        d.save(ui.d9.receipt(self.plugin), dict(ui.d9.load_record(self.plugin), status='pending'))
        with self.assertRaises(RuntimeError):
            self.apply()

    def test_owner_changed_between_deployments(self):
        self.previous()
        self.gui.uid += 1
        with self.assertRaises(RuntimeError):
            self.apply()

    def test_changed_d9_history_not_overwritten(self):
        self.previous()
        self.apply()
        ui.d9.receipt(self.plugin).write_text('{}')
        with self.assertRaises(RuntimeError):
            self.apply('rollback')
        self.verify_installed()
        self.assertEqual(ui.d9.receipt(self.plugin).read_text(), '{}')

    def test_previous_pair_restore_after_restart_failure(self):
        expected = self.previous()
        self.gui.fail_wait = 1
        with self.assertRaises(RuntimeError):
            self.apply()
        self.assertEqual(self.baseline(), expected)
        self.assertEqual(ui.load_record(self.plugin)['status'], 'baseline')

    def test_previous_pair_after_interrupt(self):
        expected = self.previous()
        self.gui.interrupt_at = 3
        with self.assertRaises(RuntimeError):
            self.apply()
        self.assertEqual(ui.load_record(self.plugin)['status'], 'pending')
        self.gui.busy = False
        self.apply('rollback')
        self.assertEqual(self.baseline(), expected)

    def test_old_pair_cannot_enable_bluetooth(self):
        for replacement in (self.prev,dict(self.new, **{'gnome-calls': self.prev['gnome-calls']}),
                            dict(self.new, **{'libmm.so': self.prev['libmm.so']})):
            with self.assertRaises(RuntimeError):
                self.apply(data=replacement)
        self.assertFalse(ui.receipt(self.plugin).exists())
        self.assertEqual(self.gui.restart_count, 0)

    def test_unmodified_preflight(self):
        self.d13()
        old = sorted(self.root.iterdir())
        self.apply('preflight')
        self.assertEqual(sorted(self.root.iterdir()), old)
        self.assertEqual(self.gui.restart_count, 0)

    def test_uid_changed(self):
        self.apply()
        self.gui.uid += 1
        with self.assertRaises(RuntimeError):
            self.apply('rollback')
        self.verify_installed()

    def test_bad_plugin_before(self):
        self.plugin.write_bytes(b'unknown')
        with self.assertRaises(RuntimeError):
            self.apply()
        self.assertEqual(self.app.read_bytes(), self.base)

    def test_no_d13_receipt(self):
        self.plugin.write_bytes(self.pre)
        with self.assertRaises(RuntimeError):
            self.apply()

    def test_altered_d13_history(self):
        self.d13()
        self.apply()
        d.receipt_path(self.plugin).write_text('{}')
        with self.assertRaises(RuntimeError):
            self.apply('rollback')
        self.verify_installed()

    def test_foreign_backup(self):
        ui.backup(self.app).write_bytes(b'earlier backup')
        with self.assertRaises(RuntimeError):
            self.apply()
        self.assertEqual(ui.backup(self.app).read_bytes(), b'earlier backup')
        self.assertFalse(ui.backup(self.plugin).exists())

    def test_preexisting_exact_backup(self):
        ui.copy_before(self.plugin, ui.snapshot(self.plugin))
        self.roundtrip()

    def test_unexpected_partial_pair_blocked(self):
        self.plugin.write_bytes(self.new['libmm.so'])
        with self.assertRaises(RuntimeError):
            self.apply('rollback')

    def test_busy_before(self):
        before = self.d13()
        self.gui.busy = True
        with self.assertRaises(RuntimeError):
            self.apply()
        self.assertEqual(self.baseline(), before)
        self.assertFalse(ui.receipt(self.plugin).exists())

    def test_busy_after_one_file(self):
        before = self.d13()
        self.gui.interrupt_at = 3
        with self.assertRaises(RuntimeError):
            self.apply()
        self.assertEqual(ui.load_record(self.plugin)['status'], 'pending')
        self.assertEqual(self.plugin.read_bytes(), self.new['libmm.so'])
        self.assertEqual(self.app.read_bytes(), self.base)
        self.assertEqual(self.gui.restart_count, 0)
        self.gui.busy = False
        with self.assertRaises(RuntimeError):
            self.apply()
        self.apply('rollback')
        self.assertEqual(self.baseline(), before)

    def test_both_published_before_call(self):
        before = self.baseline()
        self.gui.interrupt_at = 4
        with self.assertRaises(RuntimeError):
            self.apply()
        self.assertEqual(self.app.read_bytes(), self.new['gnome-calls'])
        self.assertEqual(ui.load_record(self.plugin)['status'], 'pending')
        self.assertEqual(self.gui.restart_count, 0)
        self.gui.busy = False
        self.apply('rollback')
        self.assertEqual(self.baseline(), before)

    def test_restart_auto_rollback(self):
        before = self.d13()
        self.gui.fail_wait = 1
        with self.assertRaises(RuntimeError):
            self.apply()
        self.assertEqual(self.gui.restart_count, 2)
        self.assertEqual(self.baseline(), before)
        self.assertEqual(ui.load_record(self.plugin)['status'], 'baseline')

    def test_double_restart_failure_keeps_receipt(self):
        before = self.d13()
        self.gui.fail_wait = 2
        with self.assertRaises(RuntimeError):
            self.apply()
        self.assertEqual(self.baseline(), before)
        self.assertEqual(ui.load_record(self.plugin)['status'], 'pending')
        self.apply('rollback')
        self.assertEqual(self.baseline(), before)

    def test_replaced_link(self):
        self.apply()
        ui.backup(self.plugin).unlink()
        ui.backup(self.plugin).symlink_to(self.app)
        with self.assertRaises(RuntimeError):
            self.apply('rollback')
        self.verify_installed()

    def test_no_hardlinked_binary(self):
        os.link(self.app, self.root / 'other')
        with self.assertRaises(RuntimeError):
            self.apply()

    def test_unknown_app(self):
        self.app.write_bytes(b'unexpected')
        with self.assertRaises(RuntimeError):
            self.apply()
        self.assertFalse(ui.receipt(self.plugin).exists())

    def test_modified_app_after(self):
        self.apply()
        self.app.write_bytes(b'foreign')
        with self.assertRaises(RuntimeError):
            self.apply('rollback')
        self.assertEqual(self.app.read_bytes(), b'foreign')

    def test_bad_pair_input(self):
        for data in ({}, {'libmm.so': self.pre}, dict(self.new, **{'gnome-calls': self.base})):
            with self.assertRaises(RuntimeError):
                self.apply(data=data)
        self.assertFalse(ui.receipt(self.plugin).exists())

    def test_staged_candidate_symlink(self):
        target = self.root / 'test'
        target.mkdir()
        (target / 'libmm.so').symlink_to(OUT / 'libmm.so')
        with self.assertRaises(RuntimeError):
            ui.source(target)

    def test_failed_first_stage_does_not_restart(self):
        before = self.baseline()
        with patch.object(ui, 'rewrite', side_effect=RuntimeError('simulated')):
            with self.assertRaises(RuntimeError):
                self.apply()
        self.assertEqual(self.baseline(), before)
        self.assertEqual(self.gui.restart_count, 0)
        self.assertEqual(ui.load_record(self.plugin)['status'], 'baseline')

    def test_failed_second_stage_rollback(self):
        before = self.d13()
        old = ui.rewrite
        def second(p, meta, payload):
            if p == self.app and payload:
                raise RuntimeError('injected')
            old(p, meta, payload)
        with patch.object(ui, 'rewrite', side_effect=second):
            with self.assertRaises(RuntimeError):
                self.apply()
        self.assertEqual(self.baseline(), before)
        self.assertEqual(ui.load_record(self.plugin)['status'], 'baseline')

    def test_owner_changed_after_first(self):
        before = self.d13()
        old = ui.rewrite
        def publish(p, meta, payload):
            old(p, meta, payload)
            if p == self.plugin and payload:
                self.gui.generation += 1
        with patch.object(ui, 'rewrite', side_effect=publish):
            with self.assertRaises(RuntimeError):
                self.apply()
        self.assertEqual(self.gui.restart_count, 0)
        self.assertEqual(ui.load_record(self.plugin)['status'], 'pending')
        self.apply('rollback')
        self.assertEqual(self.baseline(), before)

    def test_restart_health_requires_new_owner(self):
        before = self.d13()
        with patch.object(self.gui, 'restart', return_value=None):
            with self.assertRaises(RuntimeError):
                self.apply()
        self.assertEqual(self.baseline(), before)
        self.assertEqual(ui.load_record(self.plugin)['status'], 'pending')

    def test_incomplete_d13(self):
        self.d13()
        path = d.receipt_path(self.plugin)
        rec = ui.json.loads(path.read_text())
        d.save(path, dict(rec, pending=True))
        with self.assertRaises(RuntimeError):
            self.apply()

    def test_corrupt_backup_preserved(self):
        self.d13()
        self.apply()
        ui.backup(self.app).write_bytes(b'modified')
        with self.assertRaises(RuntimeError):
            self.apply('rollback')
        self.assertEqual(ui.backup(self.app).read_bytes(), b'modified')
        self.verify_installed()

    def test_requested_modes(self):
        voice = d.MM + '.Modem.Voice'
        ussd = d.MM + '.Modem.Modem3gpp.Ussd'
        xml = '<node><interface name="%s"><property name="A22xCallManagement" type="b"/></interface>' \
              '<interface name="%s"/></node>' % (voice, ussd)
        for enabled, state, ok in [('b false','u 1',True), ('b true','u 1',False),
                                   ('b false','u 2',False), ('b false','u 3',False)]:
            with patch.object(d, 'command', side_effect=[d.MODEMS+'/0',xml,enabled,state]):
                if ok:
                    ui.mm_quiet()
                else:
                    with self.assertRaises(RuntimeError):
                        ui.mm_quiet()

    def test_guard_d13_without_extension(self):
        xml = '<node><interface name="%s"/></node>' % (d.MM + '.Modem.Voice')
        with patch.object(d, 'command', side_effect=[d.MODEMS+'/0',xml]):
            ui.mm_quiet()

    def test_no_voice_guard(self):
        with patch.object(d, 'command', side_effect=[d.MODEMS+'/0','<node/>']):
            with self.assertRaises(RuntimeError):
                ui.mm_quiet()

    def test_second_voice_modem_also_checked(self):
        iface = d.MM + '.Modem.Voice'
        xml = '<node><interface name="%s"><property name="A22xCallManagement" type="b"/></interface></node>' % iface
        paths = d.MODEMS + '/0\n' + d.MODEMS + '/1'
        with patch.object(d, 'command', side_effect=[paths, xml, 'b false', xml, 'b true']):
            with self.assertRaises(RuntimeError):
                ui.mm_quiet()

    def fake_owner(self, uid='u 67', owner='u 71'):
        # No process, user account, service manager or bus is queried.
        gui = ui.GUI.__new__(ui.GUI)
        gui.uid = 67
        gui.holder = lambda: 's ":1.31"'
        gui.systemctl = lambda *a: 'ActiveState=active\nMainPID=71'
        gui.bus = lambda *a: owner if a[-3]=='GetConnectionUnixProcessID' else uid
        return gui

    def test_detached_owner_valid_both_directions(self):
        gui = self.fake_owner()
        with patch.object(Path,'samefile',return_value=False), \
             patch.object(ui.os, 'readlink', return_value=str(d.BIN)+' (deleted)'):
            for content in (self.base,self.prev['gnome-calls'],self.new['gnome-calls']):
                with patch.object(Path,'read_bytes',return_value=content):
                    self.assertEqual(gui.identity(True),(71,':1.31'))

    def test_unknown_detached_owner(self):
        gui=self.fake_owner()
        with patch.object(Path,'samefile',return_value=False), \
             patch.object(ui.os,'readlink',return_value=str(d.BIN)+' (deleted)'), \
             patch.object(Path,'read_bytes',return_value=b'unknown'):
            with self.assertRaises(RuntimeError):
                gui.identity(True)

    def test_wrong_detached_path(self):
        gui=self.fake_owner()
        with patch.object(Path,'samefile',return_value=False), \
             patch.object(ui.os,'readlink',return_value='/other (deleted)'), \
             patch.object(Path,'read_bytes',side_effect=AssertionError('unexpected file read')):
            with self.assertRaises(RuntimeError):
                gui.identity(True)

    def test_inconsistent_owner(self):
        with patch.object(Path,'samefile',side_effect=AssertionError('unexpected process lookup')):
            for gui in (self.fake_owner('u 66'), self.fake_owner(owner='u 73')):
                with self.assertRaises(RuntimeError):
                    gui.identity(True)

    def test_missing_owner_only_in_inactive_state(self):
        gui=self.fake_owner()
        gui.holder=lambda:None
        with self.assertRaises(RuntimeError):
            gui.identity(True)
        gui.systemctl=lambda *a:'ActiveState=inactive\nMainPID=0'
        self.assertIsNone(gui.identity(True))


if __name__ == '__main__':
    ui.require(sys.flags.isolated and sys.flags.dont_write_bytecode and os.geteuid() != 0,
               'Use python3 -IB as ordinary user')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--reference', type=Path, required=True, help='extracted Debian package root')
    parser.add_argument('--build', type=Path, required=True, help='verified binary output directory')
    parser.add_argument('--previous', type=Path, help='D13 plugin, defaults to libmm-before-d12.so in the build output')
    args, remaining = parser.parse_known_args()
    REF, OUT = args.reference.resolve(), args.build.resolve()
    PRE = args.previous or OUT / 'libmm-before-d12.so'
    ui.require(REF != Path('/') and OUT != Path('/'), 'Use extracted files only')
    unittest.main(argv=[sys.argv[0], *remaining])
