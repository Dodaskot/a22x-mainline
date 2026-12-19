"""Test the daemon's exact helper selector without importing D-Bus or touching /run."""
import ast
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


def sha(data):
    return hashlib.sha256(data).hexdigest()


class Selection(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        source = (Path(__file__).resolve().parents[2] /
                  'modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py')
        tree = ast.parse(source.read_bytes())
        functions = [node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef)
                     and node.name in ('_notification_command', 'notify_user')]
        assert len(functions) == 2
        cls.scope = dict(hashlib=hashlib, json=json, os=os, stat=stat, sys=sys, subprocess=subprocess)
        exec(compile(ast.Module(functions, []), str(source), 'exec'), cls.scope)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / 'selected'
        self.entry = self.root / 'lib/a22x-modem/a22x-modemd.py'
        self.entry.parent.mkdir(parents=True)
        self.helper = self.entry.with_name('a22x-notify')
        self.lock = self.root.parent / 'a22x-selector.lock'

    def program(self):
        return self.scope['_notification_command'](self.entry, self.root, os.geteuid())

    def stage(self, version=2, source='boot', **changes):
        path = self.helper if version == 2 else self.helper.with_suffix('.py')
        data = b'synthetic notification'
        path.write_bytes(data)
        path.chmod(0o755 if version == 2 else 0o644)
        schema = 'a22x-userspace-v' + str(version)
        record = dict(size=len(data), sha256=sha(data))
        manifest = json.dumps(dict(schema=schema, files={str(path.relative_to(self.root)): record})).encode()
        receipt = dict(schema='a22x-selection-v1', root=str(self.root), entry=str(self.entry),
                       state='selected', source=source, manifest_sha256=sha(manifest))
        if version == 2:
            receipt['userspace_schema'] = schema
        receipt.update(changes)
        raw = json.dumps(receipt).encode()
        for name, blob in [('runtime.json', manifest), ('selection.json', raw)]:
            (self.root / name).write_bytes(blob)
            (self.root / name).chmod(0o644)
        self.lock.write_text(sha(raw))
        self.lock.chmod(0o600)
        return path

    def test_native_argv_once(self):
        for source in ('boot', 'package'):
            self.stage(source=source)
            command = self.program()
            self.assertEqual(command, (str(self.helper),))
            with patch.dict(self.scope, NOTIFY_COMMAND=command), patch.object(subprocess, 'Popen') as launch:
                self.scope['notify_user']('urgent', 'text with spaces')
                launch.assert_called_once_with([str(self.helper), 'cell-broadcast', 'urgent', 'text with spaces'],
                                               stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                               stderr=subprocess.DEVNULL)

    def test_legacy_and_v1(self):
        py = self.stage(1)
        self.assertEqual(self.program(), (sys.executable, '-I', str(py)))
        original = self.root.parent / 'legacy/a22x-modemd.py'
        other = self.scope['_notification_command'](original, self.root)
        self.assertEqual(other, (sys.executable, '-I', str(original.with_name('a22x-notify.py'))))

    def test_invalid_selection(self):
        self.assertEqual(self.program(), ())
        for args in (dict(version=3), dict(version=1, userspace_schema='a22x-userspace-v1'),
                     dict(source='invalid'), dict(root='/other'), dict(entry='/other'), dict(state='pending'),
                     dict(userspace_schema=None), dict(userspace_schema='a22x-userspace-v1'),
                     dict(manifest_sha256='0'*64)):
            with self.subTest(args=args):
                self.stage(**args)
                self.assertEqual(self.program(), ())
                for name in (self.helper, self.helper.with_suffix('.py')):
                    name.unlink(missing_ok=True)

    def test_reject_modified_helper_and_conflicting_alias(self):
        self.stage()
        self.helper.write_bytes(b'changed')
        self.assertEqual(self.program(), ())
        self.stage()
        self.helper.chmod(0o775)
        self.assertEqual(self.program(), ())
        self.stage()
        self.helper.with_suffix('.py').symlink_to('absent')
        self.assertEqual(self.program(), ())

    def test_bad_receipt_or_lock(self):
        for path in (self.lock, self.root / 'runtime.json', self.root / 'selection.json'):
            self.stage()
            path.write_bytes(b'{')
            self.assertEqual(self.program(), ())

    def test_replaced_helper(self):
        self.stage()
        other = self.helper.with_name('other')
        self.helper.rename(other)
        self.helper.symlink_to(other)
        self.assertEqual(self.program(), ())

    def test_no_retry_after_failed_exec(self):
        self.stage()
        with patch.dict(self.scope, NOTIFY_COMMAND=self.program()), patch('builtins.print'), \
                patch.object(subprocess, 'Popen', side_effect=OSError()) as launch:
            self.scope['notify_user']('urgent', 'test')
            launch.assert_called_once()
        with patch.dict(self.scope, NOTIFY_COMMAND=()), patch('builtins.print'), \
                patch.object(subprocess, 'Popen') as launch:
            self.scope['notify_user']('urgent', 'test')
            launch.assert_not_called()


if __name__ == '__main__':
    unittest.main()
