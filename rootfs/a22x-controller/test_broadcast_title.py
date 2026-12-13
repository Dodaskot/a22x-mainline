"""Synthetic pages and an in-memory notification sink. No desktop, radio or files written."""
import ast
from pathlib import Path
import time
from types import SimpleNamespace
import unittest
from unittest.mock import mock_open


def receiver(source, codec):
    module = ast.parse(source)
    parts = [n for n in module.body if isinstance(n, ast.FunctionDef)
             and n.name in ('cb_page_parse', 'cb_text')]
    owner, = [c for c in module.body if isinstance(c, ast.ClassDef) and c.name == 'Modemd']
    handler, = [n for n in owner.body if isinstance(n, ast.FunctionDef) and n.name == 'cb_page']
    if len(parts) != 2:
        raise ValueError('missing decoder')
    env = dict(a22x_sms=codec, print=lambda *a, **k: None, time=time,
               CB_LOG='memory', open=mock_open())
    exec(compile(ast.Module(parts + [handler], type_ignores=[]), '<pages>', 'exec'), env)
    return env['cb_page']


def page(mid, serial=1, number=1, total=1, text='Example'):
    head = serial.to_bytes(2, 'big') + mid.to_bytes(2, 'big') + bytes([0x48, number << 4 | total])
    return bytes([1, 88]) + head + text.encode('utf-16-be').ljust(82, b'\0')


class Titles(unittest.TestCase):
    @classmethod
    def from_sources(cls, script, sms):
        codec = {}
        exec(compile(sms, '<offline SMS codec>', 'exec'), codec)
        cls.sms = SimpleNamespace(**codec)
        cls.receive = staticmethod(receiver(script, cls.sms))

    @classmethod
    def setUpClass(cls):
        here = Path(__file__).resolve().parent
        cls.from_sources((here / 'a22x-modemd.py').read_bytes(),
                         (here.parent / 'a22x-messaging/a22x_sms.py').read_bytes())

    def setUp(self):
        self.shown = []
        self.state = SimpleNamespace(cb_seen={}, cb_pages={},
                                     notify_user=lambda *args: self.shown.append(args))

    def test_parallel_identifier(self):
        self.receive(self.state, page(919))
        self.assertEqual(self.shown, [('Екстрене сповіщення', 'Example')])

    def test_second_test_language(self):
        self.receive(self.state, page(4399))
        self.assertEqual(self.shown, [('Екстрене сповіщення (тест)', 'Example')])

    def test_standard_tests(self):
        for mid in (4380, 4393, 4398):
            self.receive(self.state, page(mid))
        self.assertEqual(self.shown, [('Екстрене сповіщення (тест)', 'Example')] * 3)

    def test_public_alerts(self):
        for mid in (4370, 4383, 4372, 4385, 4378, 4391, 4396, 4397):
            self.receive(self.state, page(mid, text='Перевірка'))
        self.assertEqual(self.shown, [('Екстрене сповіщення', 'Перевірка')] * 8)

    def test_text_does_not_decide_class(self):
        self.receive(self.state, page(919, text='Test'))
        self.receive(self.state, page(4399, text='Message'))
        self.assertEqual(self.shown, [('Екстрене сповіщення', 'Test'),
                                      ('Екстрене сповіщення (тест)', 'Message')])

    def test_repeated_out_of_order(self):
        for mid in (919, 4399):
            pages = [page(mid, number=k, total=2, text=str(k)) for k in (2, 1)]
            for data in pages + pages:
                self.receive(self.state, data)
        self.assertEqual(self.shown, [('Екстрене сповіщення', '12'),
                                      ('Екстрене сповіщення (тест)', '12')])

    def test_gsm_text(self):
        septets = self.sms.to7('Example') + [13] * 100
        for mid in (919, 4399):
            self.receive(self.state, page(mid)[:6] + bytes([0x0f, 0x11]) + self.sms.pack7(septets[:94])[:82])
        self.assertEqual(self.shown, [('Екстрене сповіщення', 'Example'),
                                      ('Екстрене сповіщення (тест)', 'Example')])

    def test_unknown_identifier(self):
        self.receive(self.state, page(300))
        self.assertEqual(self.shown, [('Екстрене сповіщення', 'Example')])

    def test_short(self):
        for mid in (919, 4399):
            for size in (0, 2, 8, 89):
                self.receive(self.state, page(mid)[:size])
        self.assertFalse(self.shown)


if __name__ == '__main__':
    unittest.main()
