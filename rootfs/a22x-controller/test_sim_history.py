"""Card discovery with a fake status file, a synthetic eight-record history and no radio."""
import ast
from binascii import unhexlify
from pathlib import Path
import sys
import tempfile
from types import MethodType, SimpleNamespace
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_status import load, SOURCE


def decoder():
    new, = [f for f in ast.parse(SOURCE.read_bytes()).body
            if isinstance(f, ast.FunctionDef) and f.name == '_new_events']
    scope = {'unhexlify': unhexlify}
    exec(compile(ast.Module([new], []), '<event decoder>', 'exec'), scope)
    return scope[new.name]


def line(count, channel='ipc0', kind='0a02/2', letter='a'):
    return f'{count} 13 {channel} {kind} {letter.encode().hex()}\n'


class History(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.events = staticmethod(decoder())

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.feed = Path(folder.name) / 'history'
        self.feed.write_text('')
        self.writes = []
        self.updates = []
        self.now = 12.0
        self.error = None
        self.state = 'READY'
        self.unlocked = True
        self.host = SimpleNamespace(sim_prev=None, home=None, imsi_seq=None, imsi_at=-1e9,
                                    imsi_high=0, imsi_received=False, cb_dedicated=False,
                                    cb_seq=None, sec_seq=None, cs_action=None, cs_floor=None,
                                    sim_lock=lambda: int(self.unlocked), command=self.write,
                                    ussi_reset=lambda: None,
                                    update=lambda *a, **v: self.updates.append(v))
        methods = load({'sim_identity', '_sec_head'}, _new_events=self.events,
                       _read_text=self.read, SEC=str(self.feed), SIM_STATUS='state',
                       CB_PROFILE_MODE='default', time=SimpleNamespace(monotonic=lambda: self.now),
                       imsi_answer=lambda data: {b'a': 'alpha', b'b': 'beta'}.get(data),
                       home_plmn=lambda value: value, operator=lambda name: name,
                       V=lambda kind, value: value, I='test', SIM='sim')
        for name, method in methods.items():
            setattr(self.host, name, MethodType(method, self.host))

    def read(self, name):
        if name == 'state':
            if self.state is None:
                raise OSError('unavailable')
            return 'SIM1 ' + self.state + '\n'
        self.assertEqual(name, str(self.feed))
        return self.feed.read_text()

    def write(self, command):
        self.assertEqual(command, 'raw 0a0202')
        self.writes.append(self.host.imsi_seq)
        if self.error:
            raise self.error

    def poll(self, value=None):
        if value is not None:
            self.feed.write_text(value)
        self.host.sim_identity()
        return self.host.home

    def test_existing_reply_and_later_reply(self):
        self.assertIsNone(self.poll(line(1)))
        self.assertEqual(self.host.imsi_seq, 1)
        self.assertIsNone(self.poll())
        self.assertEqual(self.poll(line(1) + line(2, letter='b')), 'beta')
        self.assertEqual(self.writes, [None])
        self.assertEqual(len(self.updates), 1)
        self.assertEqual(self.poll(line(3)), 'beta')
        self.assertEqual(len(self.updates), 1)

    def test_empty_history_on_startup(self):
        self.assertIsNone(self.poll())
        self.assertEqual(self.host.imsi_seq, 0)
        self.assertEqual(self.poll(line(1, kind='0a02/3')), 'alpha')

    def test_unavailable_history(self):
        self.feed.unlink()
        self.assertIsNone(self.poll())
        self.assertFalse(self.writes)
        self.assertIsNone(self.poll(line(5)))
        self.assertEqual(self.poll(line(6, letter='b')), 'beta')

    def test_partial_last_record(self):
        for row in (line(1)[:-1], '2 3 ipc0 0a02/2 cc0\n', '4 8\n', 'broken boundary\n'):
            with self.subTest(value=row):
                self.assertIsNone(self.poll(row))
                self.assertFalse(self.writes)
        self.assertIsNone(self.poll(line(1)))
        self.assertIsNone(self.poll(line(2, letter='b')[:-1]))
        self.assertEqual(self.poll(line(2, letter='b')), 'beta')

    def reject_failed_write(self, error):
        self.error = error
        self.assertIsNone(self.poll(line(1)))
        self.assertIsNone(self.host.imsi_seq)
        self.error = None
        self.assertIsNone(self.poll(line(2)))
        self.assertEqual(self.writes, [None, None])
        self.assertEqual(self.poll(line(3, letter='b')), 'beta')

    def test_file_error(self):
        self.reject_failed_write(OSError('not written'))

    def test_busy(self):
        self.reject_failed_write(RuntimeError('busy'))

    def test_error_on_retry(self):
        self.assertIsNone(self.poll(line(5)))
        self.now += 29.99
        self.assertIsNone(self.poll())
        self.assertEqual(len(self.writes), 1)
        self.now += 0.02
        self.error = OSError('closed')
        self.assertIsNone(self.poll())
        self.assertIsNone(self.host.imsi_seq)
        self.error = None
        self.assertIsNone(self.poll(line(6)))
        self.assertEqual(self.poll(line(7, letter='b')), 'beta')
        self.assertEqual(self.writes, [None, None, None])

    def test_status_change_while_waiting(self):
        for seq, state in ((1, None), (3, 'PIN_REQUIRED'), (5, 'READY')):
            self.assertIsNone(self.poll(line(seq, kind='1604/2')))
            self.state = state
            self.unlocked = state != 'READY'
            self.assertIsNone(self.poll(line(seq + 1)))
            self.assertIsNone(self.host.imsi_seq)
            self.state = 'READY'
            self.unlocked = True
            self.assertIsNone(self.poll())
        self.assertEqual(self.poll(line(7, letter='b')), 'beta')

    def test_interleaved_channels_and_other_readers(self):
        self.host.sec_seq = 6
        self.host.cb_seq = 7
        self.assertIsNone(self.poll(line(8)))
        rows = (line(9, channel='ipc1') + line(10, kind='1604/2') + line(11, letter='c'))
        self.assertIsNone(self.poll(rows))
        self.assertEqual(self.poll(rows + line(12, kind='0a02/3', letter='b')), 'beta')
        self.assertEqual((self.host.sec_seq, self.host.cb_seq), (6, 7))

    def test_regression_against_other_reader(self):
        self.host.sec_seq = 5
        self.assertIsNone(self.poll(line(4)))
        self.assertFalse(self.writes)
        self.assertIsNone(self.poll(line(5)))
        self.assertEqual(self.poll(line(6)), 'alpha')
        self.assertEqual(self.host.sec_seq, 5)

    def test_lost_entries_do_not_authorize_an_answer(self):
        self.assertIsNone(self.poll(line(1)))
        self.assertIsNone(self.poll(''.join(line(i) for i in range(3, 11))))
        self.assertIsNone(self.host.imsi_seq)
        self.assertEqual(len(self.writes), 1)
        self.now += 30
        self.assertIsNone(self.poll())
        self.assertEqual(len(self.writes), 2)
        self.assertEqual(self.poll(line(11, letter='b')), 'beta')

    def test_empty_after_nonempty_history(self):
        self.assertIsNone(self.poll(line(8)))
        self.assertIsNone(self.poll(''))
        self.now += 30
        self.assertIsNone(self.poll(line(2)))
        self.assertEqual(len(self.writes), 1)
        self.assertIsNone(self.host.imsi_seq)

    def test_no_new_request_after_success(self):
        self.assertIsNone(self.poll(line(1)))
        self.assertEqual(self.poll(line(2)), 'alpha')
        self.now += 90
        self.feed.unlink()
        self.assertEqual(self.poll(), 'alpha')
        self.assertEqual(len(self.writes), 1)


if __name__ == '__main__':
    unittest.main()
