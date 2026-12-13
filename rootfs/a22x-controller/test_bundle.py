"""Synthetic files only. No packages, device, system services, network or privileges required."""
import io
import json
import os
from pathlib import Path
import struct
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bundle as b


class Build(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.work = Path(work.name)
        self.root = self.work/'src/rootfs'
        self.ims = self.work/'ims'
        self.ims.mkdir()
        self.bridge = self.work/'bridge'
        self.bridge.write_bytes(b'\x7fELF\x02\x01\x01'+bytes(9)+struct.pack('<HHI', 3, 183, 1)
                                +bytes(40)+b'/lib/ld-linux-aarch64.so.1\x00')
        self.elf = b.digest(self.bridge.read_bytes())
        for name in b.paths().values():
            path = self.root/name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b'# fixture\n')
        src = self.root/'a22x-ims/src'
        src.mkdir(parents=True)
        for name in b.IMS:
            for folder in (self.ims, src):
                (folder/name).write_bytes(('# '+name+'\n').encode())
        voice = dict(ussi_by_plmn={'00101': True})
        expected = b.digest((json.dumps(voice, indent=2, sort_keys=True)+'\n').encode())
        mock = patch.multiple(b, ROOT=self.root, VOICE=expected)
        mock.start()
        self.addCleanup(mock.stop)
        self.doc = dict(voice, data_profiles_v1={'00101': ['ipv4v6', 'example.invalid'], '001002': None})
        self.update()

    def update(self, raw=None):
        (self.ims/b.PROFILE).write_bytes(raw if raw is not None else json.dumps(self.doc).encode())
        names = sorted(b.IMS | {b.PROFILE})
        data = ''.join(b.digest((self.ims/n).read_bytes())+'  '+n+'\n' for n in names).encode()
        (self.ims/'SHA256SUMS').write_bytes(data)
        self.sums = b.digest(data)

    def inputs(self):
        return b.collect(self.ims, self.sums, self.bridge, self.elf)

    def test_inventory(self):
        files = self.inputs()
        self.assertEqual(len(files), 25)
        self.assertEqual(sum(name.endswith('.service') for name in files), 4)
        self.assertTrue(all(not path.startswith('/') and '..' not in path.split('/') for path in files))
        self.assertEqual([x for x in files if x.endswith('.json')], [b.VOLTE+b.PROFILE])
        self.assertTrue(all(not path.endswith(('.ko', '.so', '.params', '/modem.conf')) for path in files))

    def test_determinism(self):
        files = self.inputs()
        raw = b.archive(files)
        self.assertEqual(raw, b.archive(dict(reversed(list(files.items())))))
        with tarfile.open(fileobj=io.BytesIO(raw)) as tar:
            self.assertEqual({m.name for m in tar if m.mode == 0o755}, b.EXECUTABLE)
            self.assertTrue(all(m.mtime == m.uid == m.gid == 0 and m.isfile() for m in tar))

    def test_separate_destination(self):
        output = self.work/'package.tar'
        b.write_new(output, b'first')
        with self.assertRaises(FileExistsError):
            b.write_new(output, b'second')
        self.assertEqual(output.read_bytes(), b'first')

    def test_link_destination(self):
        output = self.work/'package.tar'
        output.symlink_to(self.bridge)
        with self.assertRaises(FileExistsError):
            b.write_new(output, b'second')
        self.assertEqual(self.elf, b.digest(self.bridge.read_bytes()))

    def test_different_ims(self):
        (self.ims/'ims.py').write_bytes(b'# different\n')
        self.update()
        with self.assertRaises(ValueError):
            self.inputs()

    def test_extra_ims(self):
        (self.ims/'leftover').touch()
        with self.assertRaises(ValueError):
            self.inputs()

    def test_index_required(self):
        del self.doc['data_profiles_v1']
        self.update()
        with self.assertRaises(ValueError):
            self.inputs()

    def test_duplicate_network(self):
        self.update(b'{"ussi_by_plmn":{"00101":true},"data_profiles_v1":{"00101":null,"00101":null}}')
        with self.assertRaises(ValueError):
            self.inputs()

    def test_index(self):
        for rows in ({}, {'bad': None}, {'00101': ['ipv6', '.x']}, {'00101': ['x', 'one']},
                     {'00101': ['ip', 'ok', 'extra']}, {'00101': 'string'}, {'00101': False}):
            self.doc['data_profiles_v1'] = rows
            self.update()
            with self.assertRaises(ValueError):
                self.inputs()

    def test_altered_voice(self):
        self.doc['ussi_by_plmn'] = {}
        self.update()
        with self.assertRaises(ValueError):
            self.inputs()

    def test_ims_hash(self):
        self.sums = '0'*64
        with self.assertRaises(ValueError):
            self.inputs()

    def test_altered_manifest(self):
        path = self.ims/'SHA256SUMS'
        path.write_bytes(path.read_bytes()+b'\n')
        self.sums = b.digest(path.read_bytes())
        with self.assertRaises(ValueError):
            self.inputs()

    def test_bridge_hash(self):
        self.elf = '0'*64
        with self.assertRaises(ValueError):
            self.inputs()

    def test_wrong_elf(self):
        self.bridge.write_bytes(self.bridge.read_bytes().replace(struct.pack('<H', 183), struct.pack('<H', 62)))
        self.elf = b.digest(self.bridge.read_bytes())
        with self.assertRaises(ValueError):
            self.inputs()

    def test_symlink_input(self):
        entry = self.ims/'ims.py'
        entry.unlink()
        entry.symlink_to(self.root/'a22x-ims/src/ims.py')
        with self.assertRaises(ValueError):
            self.inputs()

    def test_fifo_input(self):
        entry = self.root/'a22x-controller/ims-up.sh'
        entry.unlink()
        os.mkfifo(entry)
        with self.assertRaises(ValueError):
            self.inputs()

    def test_missing_service(self):
        (self.root/'a22x-controller/a22x-modemd.service').unlink()
        with self.assertRaises(FileNotFoundError):
            self.inputs()

    def test_syntax(self):
        (self.root/'a22x-controller/a22x-modemd.py').write_bytes(b'def broken(\n')
        with self.assertRaises(SyntaxError):
            self.inputs()

    def test_foreign_member(self):
        files = self.inputs()
        extra = dict(files, unexpected=b'data')
        with self.assertRaises(ValueError):
            b.validate(b.archive(extra), files)

    def test_no_missing_or_changed_file(self):
        files = self.inputs()
        normal = b.archive(files)
        for name in files:
            without = dict(files)
            del without[name]
            with self.assertRaises(ValueError):
                b.validate(normal, without)
            without[name] = b'different'
            with self.assertRaises(ValueError):
                b.validate(normal, without)


if __name__ == '__main__':
    unittest.main()
