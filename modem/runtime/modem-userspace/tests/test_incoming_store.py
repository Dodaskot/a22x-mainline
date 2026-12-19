"""Faults at the SMS persistence boundary. Queues and messages are synthetic."""
from pathlib import Path
import hashlib
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'root-usr/lib/a22x/lib/a22x-modem/sms_store.sh'
PDU = '020100000103abcdef'


def name(plain, suffix='.sim2'):
    key = hashlib.sha256((plain[:4] + plain[10:]).encode()).hexdigest()[:32]
    return key + suffix + '.hex'


class Store(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.spool = self.root / 'messages'
        self.inbox = self.spool / 'inbox'
        self.inbox.mkdir(parents=True)
        self.queue = self.root / 'queue'
        self.queue.mkdir()
        self.sink = self.queue / 'inbox'
        self.sink.write_bytes(b'')
        self.input = self.queue / 'inbox2'
        self.log = self.root / 'steps'
        self.stub = self.root / 'tools'
        self.stub.mkdir()
        code = '''#!/bin/sh
op=${0##*/}
case $op in
 sync) if [ -d "$1" ]; then op=dir; else op=file; fi;;
esac
printf '%s\\n' "$op" >>"$TRACE"
if [ "$op" = "$FAULT" ]; then exit 1; fi
exec "/usr/bin/${0##*/}" "$@"
'''
        for tool in ('sync', 'mv', 'sha256sum'):
            path = self.stub / tool
            path.write_text(code)
            path.chmod(0o700)

    def transfer(self, row=None, fault='', legacy=False):
        self.log.write_text('')
        self.sink.write_text('')
        if legacy:
            self.input.unlink(missing_ok=True)
            self.sink.write_text(row)
        else:
            self.input.write_text(row if row is not None else f'7 1 {PDU}\n')
        env = dict(PATH=f'{self.stub}:/usr/bin:/bin', LC_ALL='C', TRACE=str(self.log), FAULT=fault,
                   A22X_SMS_DEBUGFS=str(self.queue), A22X_SMS_DIR=str(self.spool),
                   A22X_SMS_TICK='0', A22X_SMS_ONCE='1')
        p = subprocess.run(['/bin/sh', str(SCRIPT)], cwd=self.root, env=env, capture_output=True,
                           timeout=6, stdin=subprocess.DEVNULL)
        self.assertEqual(p.returncode, 0)
        stored = [s for s in (self.spool / 'status').read_text().splitlines() if s.startswith('stored and confirmed')]
        self.assertEqual(bool(stored), self.sink.read_text().strip().isdigit())
        return self.sink.read_text().strip(), self.log.read_text().splitlines()

    def test_durable_publish_and_existing_copy(self):
        for i in range(2):
            ack, ops = self.transfer()
            self.assertEqual(ack, '7')
            self.assertIn('file', ops)
            self.assertIn('dir', ops)
            self.assertLess(ops.index('file'), ops.index('dir'))
            if not i:
                self.assertLess(ops.index('file'), ops.index('mv'))
                self.assertLess(ops.index('mv'), ops.index('dir'))
            dest = self.inbox / name(PDU)
            self.assertEqual(dest.read_text(), PDU + '\n')
            self.assertEqual(dest.stat().st_mode & 0o777, 0o600)
            self.assertEqual(list(self.inbox.iterdir()), [dest])

    def test_failed_directory_sync_and_redelivery(self):
        for _ in range(2):
            ack, steps = self.transfer(fault='dir')
            self.assertIn('dir', steps)
            self.assertEqual(ack, '')
        self.assertTrue((self.inbox / name(PDU)).is_file())
        self.assertEqual(self.transfer()[0], '7')

    def test_file_sync_before_and_after_publish(self):
        self.assertEqual(self.transfer(fault='file')[0], '')
        self.assertFalse(any(self.inbox.iterdir()))
        self.assertEqual(self.transfer()[0], '7')
        self.assertEqual(self.transfer(fault='file')[0], '')

    def test_failed_publication(self):
        for fault in ('mv', 'sha256sum'):
            with self.subTest(fault=fault):
                self.assertEqual(self.transfer(fault=fault)[0], '')
                self.assertFalse(any(self.inbox.iterdir()))

    def test_distinct_lanes_and_legacy(self):
        new = PDU[:4] + 'aabbcc' + PDU[10:]
        self.assertEqual(self.transfer(f'3 0 {PDU}\n')[0], '3')
        self.assertEqual(self.transfer(f'5 1 {PDU}\n')[0], '5')
        self.assertEqual(self.transfer(f'6 1 {new}\n')[0], '6')
        self.assertEqual(self.transfer(f'7 {PDU}\n', legacy=True)[0], '7')
        self.assertEqual({q.name: q.read_text() for q in self.inbox.iterdir()},
                         {name(PDU, k): PDU + '\n' for k in ('', '.sim1', '.sim2')})

    def test_no_ack_for_bad_output(self):
        for raw in ('', PDU, 'no\n', PDU + '\n\n', PDU + '\n00\n', PDU[:4] + '!!!!!!' + PDU[10:] + '\n'):
            with self.subTest(length=len(raw)):
                path = self.inbox / name(PDU)
                path.write_text(raw)
                self.assertEqual(self.transfer()[0], '')
                self.assertEqual(path.read_text(), raw)

    def test_reject_bad_frames_without_writing(self):
        for row in ('0x00 1 ', '-1 0 ', '7 2 ', '7 1 aa ', '7 1 x', '7 1 1'):
            with self.subTest(row=row):
                self.assertEqual(self.transfer(row + PDU + '\n')[0], '')
                self.assertFalse(any(self.inbox.iterdir()))

    def test_space_in_path(self):
        new = self.root / 'test inbox'
        self.spool.rename(new)
        self.spool = new
        self.inbox = new / 'inbox'
        self.assertEqual(self.transfer()[0], '7')
        self.assertEqual((self.inbox / name(PDU)).read_text(), PDU + '\n')
