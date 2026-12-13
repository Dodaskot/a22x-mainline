"""Run isolated controller methods against synthetic counters and a fake journal."""
import ast
from pathlib import Path
from types import SimpleNamespace
import stat
import unittest

SOURCE = Path(__file__).with_name('a22x-modemd.py')


def load(methods, **dependencies):
    tree = ast.parse(SOURCE.read_bytes())
    defs = [node for cls in tree.body if isinstance(cls, ast.ClassDef)
            for node in cls.body if isinstance(node, ast.FunctionDef) and node.name in methods]
    if len(defs) != len(methods) or any(node.decorator_list for node in defs):
        raise ValueError('unexpected controller methods')
    scope = dict(dependencies)
    exec(compile(ast.Module(defs, []), '<status methods>', 'exec'), scope)
    return {f.name: scope[f.name] for f in defs}


class Broadcast(unittest.TestCase):
    def setUp(self):
        self.log = []
        self.pages = []
        self.start = 100
        self.end = 140
        self.elapsed = 40_000_000
        self.head = 'v1 1 4\n'
        clock = SimpleNamespace(CLOCK_BOOTTIME=7, clock_gettime_ns=lambda kind: self.elapsed,
                                monotonic_ns=lambda: self.end * 1_000_000)
        funcs = load({'cb_poll', 'cb_head'}, time=clock, CB_HEADS=object(),
                     _read_text=lambda path: self.head,
                     print=lambda line, **kwargs: self.log.append(line))
        self.poll, self.counter = funcs['cb_poll'], funcs['cb_head']
        self.host = SimpleNamespace(cb_seq=0, cb_dedicated=True, cb_pages={},
                                    cb_pending=(0, self.start, 0), cb_page=self.pages.append,
                                    _cb_context=lambda: 'current', _cb_outstanding='current')

    @staticmethod
    def answer(seq=1, stamp=110, body='041a030080', port='ipc0'):
        return [str(seq), str(stamp), port, '8001/2', body]

    def count(self, *rows):
        self.poll(self.host, rows)
        return sum('accepted by the modem' in line for line in self.log)

    def test_confirmed(self):
        self.assertEqual(self.count(self.answer()), 1)
        self.assertIsNone(self.host.cb_pending)
        self.assertIsNone(self.host._cb_outstanding)

    def test_rejected(self):
        self.assertEqual(self.count(self.answer(body='041a030100')), 0)
        self.assertTrue(any('refused' in line for line in self.log))

    def test_conflict(self):
        page = ['3', '120', 'ipc0', '040d/3', 'aa']
        self.assertEqual(self.count(self.answer(), self.answer(2, body='041a030100'), page), 0)
        self.assertEqual(self.pages, [b'\xaa'])
        self.assertEqual(self.host.cb_seq, 3)

    def test_same_tick(self):
        self.assertEqual(self.count(self.answer(stamp=self.start)), 0)

    def test_early(self):
        self.assertEqual(self.count(self.answer(stamp=self.start - 1)), 0)

    def test_future(self):
        self.assertEqual(self.count(self.answer(stamp=self.end + 1)), 0)

    def test_counter_wrap(self):
        self.host.cb_pending = (0, (1 << 32) - 5, 0)
        self.end = (1 << 32) + 10
        self.assertEqual(self.count(self.answer(stamp=2)), 1)

    def test_expired(self):
        self.elapsed = 5_000_000_001
        self.assertEqual(self.count(self.answer()), 0)

    def test_expired_while_handling_pages(self):
        def slow_page(data):
            self.elapsed = 5_000_000_001
        self.host.cb_page = slow_page
        self.assertEqual(self.count(self.answer(), ['2', '120', 'ipc0', '040d/3', 'aa']), 0)

    def test_context_changed(self):
        self.host._cb_context = lambda: 'other'
        self.assertEqual(self.count(self.answer()), 0)

    def test_gap(self):
        self.assertEqual(self.count(self.answer(seq=2)), 0)

    def test_malformed(self):
        self.assertEqual(self.count(self.answer(body='041a0300')), 0)

    def test_other_port(self):
        self.assertEqual(self.count(self.answer(port='ipc1')), 0)

    def test_no_dedicated_source(self):
        self.host.cb_dedicated = False
        self.assertEqual(self.count(self.answer()), 0)

    def test_complete_counter(self):
        self.assertEqual(self.counter(self.host), 1)
        self.head = self.head.rstrip()
        with self.assertRaises(ValueError):
            self.counter(self.host)


class ChildResult(unittest.TestCase):
    def setUp(self):
        self.lines = []
        self.domain = 1
        self.mode = stat.S_IFSOCK

        def send(data, flags):
            self.lines.append((data, flags))
            if self.fail:
                raise BlockingIOError
            return len(data)

        self.fail = False
        channel = SimpleNamespace(getsockopt=lambda *a: self.domain, send=send)
        self.socket = SimpleNamespace(AF_UNIX=1, SOCK_STREAM=2, SOL_SOCKET=3, SO_DOMAIN=4,
                                      MSG_DONTWAIT=8, MSG_NOSIGNAL=16, fromfd=lambda *a: self)
        self.channel = channel
        os = SimpleNamespace(fstat=lambda fd: SimpleNamespace(st_mode=self.mode))
        self.release = load({'_ims_reaped'}, os=os, stat=stat, socket=self.socket)['_ims_reaped']
        self.host = SimpleNamespace(ims_proc=SimpleNamespace(pid=99, returncode=0))

    def __enter__(self):
        return self.channel

    def __exit__(self, *exc):
        return False

    def test_once(self):
        self.release(self.host)
        self.assertIsNone(self.host.ims_proc)
        self.release(self.host)
        self.assertEqual(self.lines, [(b'IMS reaped v1 99 0\n', 24)])

    def test_exit_signal(self):
        self.host.ims_proc.returncode = -9
        self.release(self.host)
        self.assertEqual(self.lines, [(b'IMS reaped v1 99 -9\n', 24)])

    def test_blocked(self):
        self.fail = True
        self.release(self.host)
        self.assertIsNone(self.host.ims_proc)
        self.assertEqual(len(self.lines), 1)

    def test_not_journal(self):
        self.mode = stat.S_IFREG
        self.release(self.host)
        self.assertFalse(self.lines)

    def test_other_domain(self):
        self.domain = 2
        self.release(self.host)
        self.assertFalse(self.lines)

    def test_no_status(self):
        self.host.ims_proc.returncode = None
        self.release(self.host)
        self.assertFalse(self.lines)


if __name__ == '__main__':
    unittest.main()
