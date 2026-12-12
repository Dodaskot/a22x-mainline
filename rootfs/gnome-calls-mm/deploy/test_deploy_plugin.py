import contextlib
import hashlib
import mmap
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import deploy_plugin as d

def sha(value):
    return hashlib.sha256(value).hexdigest()


class GUI:
    uid = os.getuid()

    def __init__(self, path):
        self.path = path
        self.pid = 14
        self.owner = ':1.4'
        self.mapped = path.stat().st_ino
        self.busy = False
        self.fail_once = False
        self.restarts = 0

    def identity(self, pending=False):
        if self.owner is None:
            if pending:
                return None
            raise RuntimeError('missing owner')
        return self.pid, self.owner

    def idle(self, identity):
        if self.busy:
            raise RuntimeError('call active')

    def health(self, plugin, identity, witness=None):
        d.require(self.mapped == plugin.stat().st_ino and identity == self.identity(), 'unverified mapping')

    def restart(self):
        self.pid += 1
        self.owner = f':1.{self.pid}'
        self.mapped = self.path.stat().st_ino
        self.restarts += 1

    def wait(self, plugin, old, witness):
        if self.fail_once:
            self.fail_once = False
            raise RuntimeError('GUI postcheck failed')
        self.health(plugin, self.identity())
        return self.identity()


class DeployTest(unittest.TestCase):
    def setUp(self):
        temp = self.enterContext(tempfile.TemporaryDirectory())
        self.base = bytes(range(96))
        self.elf = bytearray(self.base)
        self.elf[:6] = b'\x7fELF\x02\x01'
        self.elf[16:20] = b'\x03\x00\xb7\x00'
        self.data = bytes(self.elf)
        self.pin = sha(self.data)
        self.enterContext(patch.object(d, 'STOCK', sha(self.base)))
        self.path = Path(temp) / 'libmm.so'
        self.path.write_bytes(self.base)
        os.chmod(self.path, 0o644)
        os.setxattr(self.path, 'user.test', b'original')
        self.reference = d.stamp(self.path), d.original_metadata(self.path)
        self.gui = GUI(self.path)

    def tx(self, action):
        return d.transact(self.path, action, self.pin, self.data if action == 'install' else None, self.gui)

    def actual(self, path):
        return d.stamp(path), d.original_metadata(path)

    def test_preflight_has_no_side_effects(self):
        self.tx('preflight')
        self.assertEqual(list(self.path.parent.iterdir()), [self.path])
        self.assertEqual(self.actual(self.path), self.reference)
        self.assertEqual(self.gui.restarts, 0)

    def test_install_and_rollback_preserve_attributes(self):
        installed = self.tx('install')
        self.assertEqual(d.stamp(self.path), [self.pin, *self.reference[0][1:]])
        self.assertEqual(self.actual(d.backup(self.path)), self.reference)
        self.assertEqual(self.tx('install'), installed)
        self.assertEqual(self.gui.restarts, 1)
        self.tx('rollback')
        self.assertEqual(self.actual(self.path), self.reference)
        self.tx('rollback')
        self.assertEqual(self.gui.restarts, 2)

    def test_recorded_candidate_supports_preflight_and_rollback_without_pin(self):
        self.tx('install')
        d.transact(self.path, 'preflight', None, None, self.gui)
        d.transact(self.path, 'rollback', None, None, self.gui)
        self.assertEqual(self.actual(self.path), self.reference)

    def test_new_build_preserves_existing_receipt_until_rollback(self):
        self.tx('install')
        previous = d.receipt_path(self.path).read_bytes()
        new = self.data + b'different rebuild'
        with self.assertRaises(RuntimeError):
            d.transact(self.path, 'install', sha(new), new, self.gui)
        self.assertEqual(d.receipt_path(self.path).read_bytes(), previous)
        self.assertEqual(self.path.read_bytes(), self.data)

    def test_secondary_voice_modem_blocks_restart(self):
        first, data, second = [d.MODEMS + '/' + n for n in ('3', '4', '8')]
        seen = []

        def respond(argv):
            if 'tree' in argv:
                return '\n'.join((first, data, second))
            if 'introspect' in argv:
                interface = d.MM + ('.Modem' if argv[-1] == data else '.Modem.Voice')
                return f'<node><interface name="{interface}"/></node>'
            path = argv[argv.index(d.MM) + 1]
            seen.append(path)
            return 'ao 1 "/org/freedesktop/ModemManager1/Call/1"' if path == second else 'ao 0'

        with patch.object(d, 'command', respond):
            with self.assertRaisesRegex(RuntimeError, 'not empty'):
                d.GUI(os.getuid()).idle(None)
        self.assertEqual(seen, [first, second])

    def test_confirmed_rollback_after_unhealthy_start(self):
        self.gui.fail_once = True
        with self.assertRaisesRegex(RuntimeError, 'postcheck failed'):
            self.tx('install')
        self.assertEqual(self.actual(self.path), self.reference)
        self.assertEqual(self.gui.mapped, self.path.stat().st_ino)
        self.assertEqual(self.gui.restarts, 2)
        self.assertFalse(d.inspect(self.path, self.pin)[2]['pending'])

    def test_explicit_rollback_repairs_an_unhealthy_running_gui(self):
        self.tx('install')
        self.gui.mapped = -1
        self.tx('rollback')
        self.assertEqual(self.actual(self.path), self.reference)
        self.assertEqual(self.gui.mapped, self.path.stat().st_ino)

    def test_wrong_owner_and_busy_calls_cannot_install(self):
        self.gui.owner = None
        with self.assertRaisesRegex(RuntimeError, 'missing owner'):
            self.tx('install')
        self.gui.owner = ':1.4'
        self.gui.busy = True
        with self.assertRaisesRegex(RuntimeError, 'call active'):
            self.tx('install')
        self.assertEqual(list(self.path.parent.iterdir()), [self.path])

    def test_foreign_file_blocks_rollback(self):
        self.tx('install')
        self.path.write_bytes(b'outside update')
        with self.assertRaisesRegex(RuntimeError, 'Unexpected installed plugin'):
            self.tx('rollback')
        self.assertEqual(self.path.read_bytes(), b'outside update')

    def test_backup_foreign_xattr_blocks_mutation(self):
        self.tx('install')
        os.setxattr(d.backup(self.path), 'user.test', b'changed')
        with self.assertRaisesRegex(RuntimeError, 'Backup differs'):
            self.tx('rollback')
        self.assertEqual(self.path.read_bytes(), self.data)

    def test_unrecorded_backup_needs_original_timestamp(self):
        saved = d.backup(self.path)
        d.preserve(self.path, saved)
        os.utime(saved, ns=(1000000000, 1000000000))
        with self.assertRaisesRegex(RuntimeError, 'Unrecorded backup'):
            self.tx('install')
        self.assertEqual(self.actual(self.path), self.reference)

    def test_user_unit_pid_must_own_the_name(self):
        gui = d.GUI(os.getuid())
        gui.systemctl = lambda *args: 'ActiveState=active\nMainPID=1400'
        gui.holder = lambda: 's ":1.31"'
        gui.bus = lambda *args: 'u 1401'
        with self.assertRaisesRegex(RuntimeError, 'service and bus owner disagree'):
            gui.identity()

    def test_independent_sha_and_elf(self):
        stage = self.path.with_name('candidate')
        stage.write_bytes(self.data)
        self.assertEqual(d.inputs(stage, self.pin), self.data)
        with self.assertRaisesRegex(RuntimeError, 'SHA mismatch'):
            d.inputs(stage, '0' * 64)
        stage.write_bytes(b'wrong arch')
        with self.assertRaisesRegex(RuntimeError, 'AArch64'):
            d.inputs(stage, sha(stage.read_bytes()))

    def test_recover_after_interruption(self):
        self.tx('install')
        journal = d.receipt_path(self.path)
        import json
        state = json.loads(journal.read_text())
        state['pending'] = True
        d.save(journal, state)
        self.gui.owner = None
        self.tx('rollback')
        self.assertEqual(self.actual(self.path), self.reference)
        self.assertEqual(self.gui.mapped, self.path.stat().st_ino)

    def test_inode_check_rejects_replaced_loaded_library(self):
        with self.path.open('rb') as fd:
            with mmap.mmap(fd.fileno(), 0, flags=mmap.MAP_PRIVATE,
                           prot=mmap.PROT_READ | mmap.PROT_EXEC):
                self.assertTrue(d.mapping(os.getpid(), self.path)[0])
                new = self.path.with_name('copy')
                new.write_bytes(self.path.read_bytes())
                new.replace(self.path)
                self.assertFalse(d.mapping(os.getpid(), self.path)[0])

    def test_repin_only_after_baseline_recovered(self):
        self.tx('install')
        changed = self.data + b'new build'
        with self.assertRaisesRegex(RuntimeError, 'different candidate'):
            d.transact(self.path, 'install', sha(changed), changed, self.gui)
        self.tx('rollback')
        d.transact(self.path, 'install', sha(changed), changed, self.gui)
        self.assertEqual(self.path.read_bytes(), changed)


if __name__ == '__main__':
    unittest.main()
