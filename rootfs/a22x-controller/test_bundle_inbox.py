"""Synthetic userspace and the three published collector files. No device I/O."""
from contextlib import redirect_stdout, redirect_stderr
import io
import json
import os
from pathlib import Path
import sys
import tarfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bundle_inbox as app
import test_bundle as standard_tests


class Selection(unittest.TestCase):
    def setUp(self):
        self.fixture = fx = standard_tests.Build()
        self.addCleanup(fx.doCleanups)
        fx.setUp()
        self.out = fx.work / 'private selection'
        self.args = dict(inactive=True, owner_count=0, ims=fx.ims, ims_sha256=fx.sums,
                         bridge=fx.bridge, bridge_sha256=fx.elf)
        self.standard = fx.inputs()
        self.original = app.base.archive(self.standard)
        self.pin = app.base.digest(self.original)
        self.args['base_sha256'] = self.pin

    def prepare(self, **overrides):
        receipt = app.prepare(self.out, **(self.args | overrides))
        self.pin28 = receipt['sha256']
        return receipt

    def discard(self):
        app.rollback(self.out, self.pin28, inactive=True)
        self.assertFalse(os.path.lexists(self.out))

    def refused(self, **overrides):
        with self.assertRaises((ValueError, OSError)):
            self.prepare(**overrides)
        self.assertFalse(os.path.lexists(self.out))

    def test_roundtrip(self):
        receipt = self.prepare()
        self.assertEqual(receipt, dict(program_files=23, service_files=5, sha256=self.pin28,
                                       base_sha256=self.pin))
        app.inspect(self.out, self.pin28)
        raw = (self.out / app.TAR).read_bytes()
        self.assertEqual(app.base.digest(raw), self.pin28)
        self.assertEqual(app.base.archive(self.fixture.inputs()), self.original)
        mirror = self.out / app.TREE
        self.assertEqual({str(p.relative_to(mirror)) for p in mirror.rglob('*') if p.is_file()},
                         set(app.NAMES))
        with tarfile.open(fileobj=io.BytesIO(raw), mode='r:') as tar:
            self.assertEqual(tar.getnames(), sorted(app.NAMES))
            self.assertEqual(len(tar.getmembers()), 28)
            self.assertTrue(all(m.isfile() and m.uid == m.gid == m.mtime == 0 for m in tar))
            self.assertEqual({m.name for m in tar if m.mode == 0o755}, app.base.EXECUTABLE)
            self.assertEqual(sum(m.mode == 0o644 for m in tar), 26)
            files = {m.name: tar.extractfile(m).read() for m in tar}
        self.assertEqual({n: files[n] for n in self.standard}, self.standard)
        self.assertEqual({n: app.base.digest(files[n]) for n in files.keys() - self.standard.keys()},
                         app.EXTRA)
        self.assertEqual(sum(n.endswith('.service') for n in files), 5)
        self.assertTrue(all((mirror / n).read_bytes() == data for n, data in files.items()))
        units = [v for k, v in files.items() if k.endswith('.service')]
        self.assertEqual(sum(b'sms_events.py' in u for u in units), 1)
        self.assertTrue(all(b'sms_store.py' not in u and b'sms_store.sh' not in u for u in units))
        self.assertFalse(any(n.startswith('var/') or '.wants/' in n for n in files))
        self.discard()

    def test_equivalent_builds(self):
        first = self.prepare(base_sha256=None)
        before = (self.out / app.TAR).read_bytes()
        self.discard()
        self.out = self.out.with_name('different')
        self.assertEqual(first, self.prepare())
        self.assertEqual((self.out / app.TAR).read_bytes(), before)
        self.discard()
        self.assertEqual(app.base.archive(self.fixture.inputs()), self.original)

    def test_owner_declaration(self):
        for count in (None, True, False, '0', 0.0, -1, 1, 2):
            self.refused(owner_count=count)
        self.refused(inactive=False)
        self.refused(inactive=1)

    def test_prior_owner_outside_target(self):
        old = self.out.parent / 'old-image'
        for name in ('usr/lib/systemd/system/another.service',
                     'etc/systemd/system/a22x-sms-store.service', 'usr/local/lib/a22x-modem/sms_store.sh'):
            p = old / name
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(b'previous selection\n')
        self.refused(owner_count=1)
        self.assertTrue(all(x.read_bytes() == b'previous selection\n'
                            for x in old.rglob('*') if x.is_file()))

    def test_existing_directory_and_unit(self):
        self.out.mkdir()
        with self.assertRaises(ValueError):
            self.prepare()
        unit = self.out / app.inbox.UNIT
        unit.parent.mkdir(parents=True)
        unit.write_bytes(b'old selection')
        with self.assertRaises(ValueError):
            self.prepare()
        self.assertEqual(unit.read_bytes(), b'old selection')

    def test_source_pins(self):
        for arg in ('ims_sha256', 'bridge_sha256', 'base_sha256'):
            self.refused(**{arg: '0' * 64})
        for rel in app.inbox.FILES:
            with patch.dict(app.inbox.FILES, {rel: '0' * 64}):
                self.refused()

    def test_directory_alias(self):
        foreign = self.out.parent / 'foreign'
        foreign.mkdir()
        self.out.symlink_to(foreign, target_is_directory=True)
        with self.assertRaises(ValueError):
            self.prepare()
        self.out = self.out / 'inside'
        self.refused()
        self.assertEqual(list(foreign.iterdir()), [])

    def test_refuse_source_tree(self):
        with self.assertRaises(ValueError):
            app.destination(app.HERE / 'draft')
        with self.assertRaises(ValueError):
            app.destination(app.INBOX / 'draft')

    def test_refuse_output_within_ims(self):
        self.out = self.fixture.ims / 'previously reviewed'
        self.refused()
        self.assertEqual(app.base.archive(self.fixture.inputs()), self.original)

    def test_missing_and_changed_mode(self):
        self.prepare()
        path = self.out / app.TREE / app.inbox.UNIT
        elsewhere = self.out.parent / 'moved'
        path.rename(elsewhere)
        with self.assertRaises(ValueError):
            self.discard()
        with os.fdopen(os.open(path, os.O_CREAT | os.O_WRONLY | os.O_EXCL, 0o700), 'wb') as out:
            out.write(elsewhere.read_bytes())
        with self.assertRaises(ValueError):
            self.discard()
        path.unlink()
        elsewhere.rename(path)
        self.discard()

    def test_preexisting_wants_and_wrapper(self):
        old = self.out / 'etc/systemd/system'
        wants = old / 'multi-user.target.wants'
        wants.mkdir(parents=True)
        unit = old / 'legacy.service'
        unit.write_bytes(b'old selection')
        (wants / unit.name).symlink_to('../' + unit.name)
        with self.assertRaises(ValueError):
            self.prepare()
        self.assertEqual(os.readlink(wants / unit.name), '../legacy.service')
        self.assertEqual((wants / unit.name).read_bytes(), b'old selection')
        self.assertFalse((self.out / app.TAR).exists())

    def test_only_declared_paths(self):
        self.prepare()
        extra = self.out / app.TREE / 'etc/systemd/system/other.service'
        extra.write_bytes(b'external')
        with self.assertRaises(ValueError):
            self.discard()
        self.assertEqual(extra.read_bytes(), b'external')
        self.assertTrue((self.out / app.TAR).exists())
        extra.unlink()
        self.discard()

    def test_rollback_all_members(self):
        self.prepare()
        for rel in app.FILES:
            p = self.out / rel
            data = p.read_bytes()
            p.write_bytes(data + b'!')
            with self.assertRaises(ValueError):
                self.discard()
            self.assertTrue(all((self.out / item).is_file() for item in app.FILES))
            p.write_bytes(data)
        self.discard()

    def test_rollback_aliases(self):
        self.prepare()
        file = self.out / app.TREE / app.inbox.UNIT
        external = self.out.parent / 'ref'
        os.link(file, external)
        with self.assertRaises(ValueError):
            self.discard()
        external.unlink()
        directory = file.parent
        saved = self.out.parent / 'elsewhere'
        directory.rename(saved)
        directory.symlink_to(saved, target_is_directory=True)
        with self.assertRaises(ValueError):
            self.discard()
        self.assertTrue((saved / file.name).is_file())
        directory.unlink()
        saved.rename(directory)
        self.discard()

    def test_rollback_identity(self):
        self.prepare()
        for inactive, pin in ((False, self.pin28), (True, self.pin), (True, '')):
            with self.assertRaises(ValueError):
                app.rollback(self.out, pin, inactive=inactive)
        self.discard()

    def test_failed_writes(self):
        real = app.write_one
        for position in (0, 7, 27, 28):
            calls = []
            def interrupted(path, rel, body, entries):
                real(path, rel, body, entries)
                calls.append(rel)
                if len(calls) == position + 1:
                    raise OSError('synthetic interruption')
            with patch.object(app, 'write_one', interrupted):
                self.refused()
            self.assertEqual(len(calls), position + 1)

    def test_foreign_file_during_failure(self):
        def changed(path, rel, body, entries):
            path.write_bytes(b'unrelated file')
            raise OSError('synthetic interruption')
        with patch.object(app, 'write_one', changed):
            with self.assertRaises(OSError):
                self.prepare()
        self.assertEqual((self.out / app.FILES[0]).read_bytes(), b'unrelated file')

    def test_cli(self):
        cmd = ['prepare', str(self.out), '--inactive', '--ims', str(self.fixture.ims),
               '--ims-sha256', self.fixture.sums, '--bridge', str(self.fixture.bridge),
               '--bridge-sha256', self.fixture.elf, '--base-sha256', self.pin]
        with redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit):
                app.main(cmd)
        for decl in (['1'], ['0', '0'], ['1', '0'], ['0', '1']):
            with self.assertRaises(ValueError):
                app.main(cmd + [arg for count in decl for arg in ('--owner-count', count)])
        with redirect_stdout(io.StringIO()) as output:
            app.main(cmd + ['--owner-count', '0'])
        recorded = json.loads(output.getvalue())
        self.assertEqual(recorded['base_sha256'], self.pin)
        args = [str(self.out), '--sha256', recorded['sha256']]
        with redirect_stdout(io.StringIO()):
            app.main(['verify'] + args)
            app.main(['rollback', '--inactive'] + args)
        self.assertFalse(self.out.exists())


if __name__ == '__main__':
    unittest.main()
