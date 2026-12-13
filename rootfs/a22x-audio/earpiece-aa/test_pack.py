"""Offline checks for the one-member AA worker archive."""
from pathlib import Path
import io
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pack


class Package(unittest.TestCase):
    def test_relative_destination(self):
        with tempfile.TemporaryDirectory() as name:
            sub = Path(name) / 'source'
            sub.mkdir()
            for action in ('build', 'verify'):
                subprocess.run([sys.executable, '-IB', str(pack.HERE / 'pack.py'),
                                action, '../earpiece-aa.tar'], cwd=sub, capture_output=True,
                               check=True, timeout=30)
            self.assertEqual(pack.checked(sub.parent / 'earpiece-aa.tar', pack.ARCHIVE), pack.build()[0])

    def test_exact_member(self):
        data, _ = pack.build()
        self.assertEqual(len(data), 40960)
        self.assertEqual(data, pack.build()[0])
        with tarfile.open(fileobj=io.BytesIO(data), mode='r:') as tar:
            member, = tar.getmembers()
            self.assertEqual(member.name, pack.MEMBER)
            self.assertEqual(member.type, tarfile.REGTYPE)
            self.assertEqual((member.uid, member.gid, member.mode, member.mtime), (0, 0, 0o755, 0))
            self.assertFalse(member.linkname)
            self.assertEqual(tar.extractfile(member).read(), pack.checked(pack.HERE / 'a22x-voice', pack.WORKER))

    def test_input_identity(self):
        with tempfile.TemporaryDirectory() as name:
            tree = Path(name)
            for path, digest in pack.PINS.items():
                target = tree / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(pack.checked(pack.ROOT / path, digest))
            with patch.object(pack, 'ROOT', tree):
                expected = pack.build()[0]
                for path in pack.PINS:
                    f = tree / path
                    body = f.read_bytes()
                    f.write_bytes(body + b'\n')
                    with self.assertRaises(ValueError):
                        pack.build()
                    f.write_bytes(body)
                self.assertEqual(pack.build()[0], expected)

    def test_noncanonical(self):
        data, write_new = pack.build()
        with tempfile.TemporaryDirectory() as name:
            out = Path(name) / 'candidate.tar'
            write_new(out, data)
            self.assertEqual(pack.checked(out, pack.ARCHIVE), data)
            with self.assertRaises(FileExistsError):
                write_new(out, data)
            for changed in (data[:-1], data + b'\0' * 512, b'X' + data[1:]):
                out.write_bytes(changed)
                with self.assertRaises(ValueError):
                    pack.checked(out, pack.ARCHIVE)


if __name__ == '__main__':
    unittest.main()
