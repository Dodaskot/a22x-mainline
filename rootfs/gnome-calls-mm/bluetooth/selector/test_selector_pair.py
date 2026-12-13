#!/usr/bin/env python3
"""Exercise the D16 -> selector -> D16 transaction using local ELF copies only."""
import argparse
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).absolute().parent
sys.path.insert(0, str(HERE))
import selector_pair as s

sys.path.insert(0, str(HERE.parent))
import check_symbols

ui = s.d16
d = s.d
ROOT = OUT = None


class Desktop:
    """An in-memory desktop owner. No service activation, sockets or bus calls."""
    def __init__(self):
        self.uid = os.getuid()
        self.generation = 1
        self.fail_wait = 0
        self.checks = self.interrupt = 0
        self.busy = False
        self.on_restart = lambda: None

    def identity(self, pending=False):
        return self.generation, 'fixture-' + str(self.generation)

    def idle(self, identity):
        self.checks += 1
        if self.checks == self.interrupt:
            self.busy = True
        s.require(not self.busy and identity == self.identity(), 'simulated call')

    def health(self, plugin, old, witness):
        s.require(old == self.identity(), 'simulated stale desktop')

    def restart(self):
        self.on_restart()
        self.generation += 1

    def wait(self, plugin, old, witness):
        s.require(old != self.identity(), 'missing restart')
        if self.fail_wait:
            self.fail_wait -= 1
            raise RuntimeError('simulated unavailable desktop')
        return self.identity()


class Layer(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.stock = {f.name:(ROOT / str(f).lstrip('/')).read_bytes() for f in (d.PLUGIN, d.BIN)}
        cls.pre = (OUT / 'libmm-before-d12.so').read_bytes()
        cls.d9 = {'libmm.so':(OUT / 'libmm-before-d16.so').read_bytes(),
                  'gnome-calls':(OUT / 'gnome-calls-before-d16').read_bytes()}
        cls.base = {'libmm.so':(OUT / 'libmm.so').read_bytes(),
                    'gnome-calls':(OUT / 'gnome-calls-before-selector').read_bytes()}
        cls.new = s.source(OUT)
        for data, pins in [(cls.stock, {'libmm.so':d.STOCK, 'gnome-calls':d.BINARY}),
                           (cls.d9, ui.d9.PINS), (cls.base, ui.PINS), (cls.new, s.PINS)]:
            s.require({k:s.digest(v) for k,v in data.items()} == pins, 'unexpected input pair')
        s.require(s.digest(cls.pre) == ui.D13, 'unexpected D13 provider')

    def setUp(self):
        for mod in (d, ui.d9.d):
            self.enterContext(patch.object(mod, 'command', side_effect=AssertionError('unexpected service')))
        self.folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.p = self.folder / 'libmm.so'
        self.a = self.folder / 'gnome-calls'
        self.p.write_bytes(self.stock[self.p.name])
        self.a.write_bytes(self.stock[self.a.name])
        self.gui = Desktop()

    def previous(self, d13=True, d9=True):
        if d13:
            d.transact(self.p, 'install', ui.D13, self.pre, self.gui)
        if d9:
            self.assertEqual(ui.d9.transact(self.p, self.a, 'install', self.d9, self.gui), 'installed')
        self.assertEqual(ui.transact(self.p, self.a, 'install', self.base, self.gui), 'installed')
        self.gui = Desktop()
        self.baseline = [s.snapshot(self.p), s.snapshot(self.a)]
        self.history = s.legacy(self.p, self.a)
        self.provider_inode = self.p.stat().st_ino
        self.journal = ui.receipt(self.p).read_bytes()
        self.gui.on_restart = self.integrity

    def integrity(self):
        self.assertEqual(self.p.stat().st_ino, self.provider_inode)
        self.assertEqual(s.snapshot(self.p), self.baseline[0])
        self.assertEqual(s.legacy(self.p, self.a), self.history)
        self.assertEqual(ui.receipt(self.p).read_bytes(), self.journal)

    def act(self, op='install', data=None):
        if data is None and op == 'install':
            data = self.new
        return s.transact(self.p, self.a, op, data, self.gui)

    def restored(self):
        self.integrity()
        self.assertEqual([s.snapshot(self.p), s.snapshot(self.a)], self.baseline)
        self.assertEqual(s.load_record(self.p)['status'], 'baseline')
        self.assertEqual(ui.load_record(self.p)['status'], 'installed')
        self.assertEqual(ui.transact(self.p, self.a, 'preflight', None, self.gui), 'installed')

    def roundtrip(self):
        self.assertEqual(self.act('preflight'), 'baseline')
        self.assertFalse(s.receipt(self.p).exists())
        self.assertEqual(self.act(), 'installed')
        self.assertEqual(s.snapshot(s.backup(self.p)), self.baseline[0])
        self.assertEqual(s.snapshot(s.backup(self.a)), self.baseline[1])
        self.assertEqual(self.a.read_bytes(), self.new['gnome-calls'])
        self.integrity()
        self.assertEqual(self.act('preflight'), 'installed')
        self.assertEqual(self.act(), 'installed')
        self.assertEqual(self.gui.generation, 2)
        with self.assertRaises(RuntimeError):
            ui.transact(self.p, self.a, 'rollback', None, self.gui)
        self.integrity()
        self.assertEqual(self.act('rollback'), 'baseline')
        self.restored()
        self.assertEqual(self.act('rollback'), 'baseline')
        self.assertEqual(self.gui.generation, 3)
        self.assertEqual(self.act(), 'installed')
        self.assertEqual(self.act('rollback'), 'baseline')
        self.restored()

    def test_from_d16_on_stock(self):
        self.previous(False, False)
        self.roundtrip()

    def test_from_d16_on_d13(self):
        self.previous(True, False)
        self.roundtrip()

    def test_from_d16_on_d9(self):
        self.previous(False, True)
        self.roundtrip()

    def test_full_chain_and_original_rollbacks(self):
        self.previous()
        self.roundtrip()
        self.gui = Desktop()
        for helper in (ui, ui.d9):
            self.assertEqual(helper.transact(self.p, self.a, 'rollback', None, self.gui), 'baseline')
        d.transact(self.p, 'rollback', ui.D13, None, self.gui)
        self.assertEqual({p.name:p.read_bytes() for p in (self.p,self.a)}, self.stock)

    def test_restart_failure_rolls_back(self):
        self.previous()
        self.gui.fail_wait = 1
        with self.assertRaisesRegex(RuntimeError,'simulated unavailable desktop'):
            self.act()
        self.assertEqual(self.gui.generation, 3)
        self.restored()

    def test_restart_and_recovery_failure(self):
        self.previous()
        self.gui.fail_wait = 2
        with self.assertRaises(RuntimeError):
            self.act()
        self.assertEqual(s.load_record(self.p)['status'], 'pending')
        self.integrity()
        with self.assertRaises(RuntimeError):
            self.act()
        self.act('rollback')
        self.restored()

    def test_interruption_after_rename(self):
        self.previous()
        self.gui.interrupt = 3
        with self.assertRaises(RuntimeError):
            self.act()
        self.assertEqual(s.load_record(self.p)['status'], 'pending')
        self.assertEqual(self.a.read_bytes(), self.new['gnome-calls'])
        self.assertEqual(self.gui.generation, 1)
        self.integrity()
        self.gui.busy = False
        for op in ('install', 'preflight'):
            with self.assertRaises(RuntimeError):
                self.act(op)
        self.act('rollback')
        self.restored()

    def test_preexisting_call(self):
        self.previous()
        self.gui.busy = True
        with self.assertRaises(RuntimeError):
            self.act()
        self.assertFalse(s.receipt(self.p).exists())
        self.integrity()

    def test_new_call_after_restart(self):
        self.previous()
        self.gui.interrupt = 4
        with self.assertRaises(RuntimeError):
            self.act()
        self.assertEqual(s.load_record(self.p)['status'], 'pending')
        self.integrity()
        self.gui.busy = False
        self.act('rollback')
        self.restored()

    def test_both_pins_required(self):
        self.previous()
        for bad in (self.base, self.stock, self.d9, {'gnome-calls':self.new['gnome-calls']},
                    {**self.new, 'libmm.so':self.pre}):
            with self.assertRaises(RuntimeError):
                self.act(data=bad)
        self.assertFalse(s.receipt(self.p).exists())
        self.integrity()

    def test_reject_without_installed_d16(self):
        with self.assertRaises(RuntimeError):
            self.act()
        self.a.write_bytes(self.base['gnome-calls'])
        self.p.write_bytes(self.base['libmm.so'])
        with self.assertRaises(RuntimeError):
            self.act()
        self.assertFalse(s.receipt(self.p).exists())

    def test_reject_pending_d16(self):
        self.previous()
        d.save(ui.receipt(self.p), dict(ui.load_record(self.p), status='pending'))
        with self.assertRaises(RuntimeError):
            self.act()
        self.assertFalse(s.receipt(self.p).exists())

    def test_old_journal_mutation_blocks_rollback(self):
        self.previous()
        self.act()
        with ui.receipt(self.p).open('ab') as stream:
            stream.write(b'\n')
        with self.assertRaises(RuntimeError):
            self.act('rollback')
        self.assertEqual(self.a.read_bytes(), self.new['gnome-calls'])

    def test_old_backup_mutation(self):
        self.previous()
        self.act()
        ui.backup(self.p).write_bytes(b'changed')
        with self.assertRaises(RuntimeError):
            self.act('preflight')

    def test_selector_backup_mutation(self):
        self.previous()
        self.act()
        s.backup(self.a).write_bytes(b'changed')
        with self.assertRaises(RuntimeError):
            self.act('rollback')
        self.integrity()

    def test_changed_provider(self):
        self.previous()
        self.act()
        self.p.write_bytes(self.pre)
        with self.assertRaises(RuntimeError):
            self.act('rollback')
        self.assertEqual(self.a.read_bytes(), self.new['gnome-calls'])

    def test_wrong_owner(self):
        self.previous()
        self.gui.uid += 1
        with self.assertRaises(RuntimeError):
            self.act()
        self.integrity()

    def test_foreign_backup(self):
        self.previous()
        s.backup(self.a).write_bytes(b'changed')
        with self.assertRaises(RuntimeError):
            self.act()
        self.integrity()

    def test_linked_backup(self):
        self.previous()
        s.backup(self.a).symlink_to(self.a)
        with self.assertRaises(RuntimeError):
            self.act()
        self.assertFalse(s.receipt(self.p).exists())
        self.integrity()

    def test_two_links(self):
        self.previous()
        os.link(self.p, self.folder / 'linked')
        with self.assertRaises(RuntimeError):
            self.act()
        self.assertFalse(s.receipt(self.p).exists())

    def test_owner_change_before_restart(self):
        self.previous()
        normal = self.gui.identity
        def owner(pending=False):
            if self.gui.generation == 1 and self.a.read_bytes() == self.new['gnome-calls']:
                self.gui.generation += 1
            return normal(pending)
        self.gui.identity = owner
        with self.assertRaises(RuntimeError):
            self.act()
        self.assertEqual(s.load_record(self.p)['status'], 'pending')
        self.integrity()
        self.act('rollback')
        self.restored()

    def test_exact_application_and_provider_abi(self):
        for path, pin in ((d.BIN, d.BINARY), (d.PLUGIN, d.STOCK)):
            before = check_symbols.inventory(ROOT / str(path).lstrip('/'), pin)
            after = check_symbols.inventory(OUT / path.name, s.PINS[path.name])
            self.assertEqual(before, after)

    def test_detached_application_during_restart(self):
        owner = s.GUI.__new__(s.GUI)
        owner.uid = 67
        owner.holder = lambda: 's ":1.31"'
        owner.systemctl = lambda *a: 'ActiveState=active\nMainPID=71'
        owner.bus = lambda *a: 'u 71' if a[-3] == 'GetConnectionUnixProcessID' else 'u 67'
        with patch.object(Path, 'samefile', return_value=False), \
                patch.object(s.os, 'readlink', return_value=str(d.BIN)+' (deleted)'):
            for pair in (self.base, self.new):
                with patch.object(Path, 'read_bytes', return_value=pair['gnome-calls']):
                    self.assertEqual(owner.identity(True), (71, ':1.31'))
            for pair in (self.stock, self.d9):
                with patch.object(Path, 'read_bytes', return_value=pair['gnome-calls']):
                    with self.assertRaises(RuntimeError):
                        owner.identity(True)

    def test_failed_release_recovery_requires_retry(self):
        self.previous()
        self.act()
        self.gui.fail_wait = 1
        with self.assertRaises(RuntimeError):
            self.act('rollback')
        self.assertEqual(s.load_record(self.p)['status'], 'pending')
        self.integrity()
        self.act('rollback')
        self.restored()


if __name__ == '__main__':
    s.require(sys.flags.isolated and sys.flags.dont_write_bytecode and os.geteuid() != 0,
              'Use python3 -IB as an ordinary user')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--reference', type=Path, required=True)
    parser.add_argument('--build', type=Path, required=True)
    args, remaining = parser.parse_known_args()
    ROOT, OUT = args.reference.resolve(), args.build.resolve()
    s.require(ROOT != Path('/') and OUT != Path('/'), 'Use extracted files only')
    unittest.main(argv=[sys.argv[0], *remaining])
