"""Local read-only parser checks. Never import or start the modem programs."""
import ast
import ipaddress
from pathlib import Path
import re
import stat
from types import SimpleNamespace
import unittest

HERE = Path(__file__).resolve().parent


def parsers():
    tree = ast.parse((HERE / 'a22x-modemd.py').read_bytes())
    wanted = {'dns64_resolvers', 'session_addresses'}
    defs = [node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name in wanted]
    if {node.name for node in defs} != wanted or len(defs) != 2 or any(node.decorator_list for node in defs):
        raise ValueError('unexpected parser definitions')
    limited = dict(enumerate=enumerate, any=any, len=len, map=map, set=set, str=str, tuple=tuple,
                   dict=dict, OSError=OSError, ValueError=ValueError)
    scope = dict(__builtins__=limited, ipaddress=ipaddress, re=re, stat=stat,
                 DNS64_FILE=object(), os=None)
    exec(compile(ast.Module(defs, []), '<isolated parsers>', 'exec'), scope)
    return scope


class ParserChecks(unittest.TestCase):
    def setUp(self):
        self.scope = parsers()

    def resolvers(self, raw):
        closed = []

        def fake_open(path, flags):
            self.assertIs(path, self.scope['DNS64_FILE'])
            if raw is None:
                raise FileNotFoundError
            return 7

        self.scope['os'] = SimpleNamespace(
            O_RDONLY=1, O_CLOEXEC=2, O_NOFOLLOW=4, O_NONBLOCK=8,
            open=fake_open, fstat=lambda fd: SimpleNamespace(st_mode=stat.S_IFREG),
            read=lambda fd, amount: raw[:amount], close=closed.append)
        value = self.scope['dns64_resolvers']()
        self.assertEqual(closed, [] if raw is None else [7])
        return value

    def test_dns64_order(self):
        self.assertEqual(self.resolvers(b'2001:db8::54\r\n2001:db8::53\n'),
                         ('2001:db8::54', '2001:db8::53'))

    def test_no_guessing(self):
        for raw in (None, b'', b'2001:db8::1\nbroken', b'::1', b'2001:db8::1\n2001:db8::01',
                    b'192.0.2.1', b'fe80::1', b'ff02::1', b'::', b'2001:db8::1%net'):
            self.assertFalse(self.resolvers(raw))

    def test_dual_stack(self):
        alias = 'fixture 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53,192.0.2.54'
        v6, v4 = self.scope['session_addresses'](alias)
        self.assertEqual(v6, '2001:db8::1')
        self.assertEqual(v4, {'address': '192.0.2.1', 'dns': ['192.0.2.53', '192.0.2.54']})

    def test_single_stack_and_empty(self):
        parse = self.scope['session_addresses']
        self.assertEqual(parse('fixture 2001:db8::1'), ('2001:db8::1', None))
        self.assertEqual(parse('fixture :: v4=192.0.2.1'), (None, {'address': '192.0.2.1', 'dns': []}))
        self.assertEqual(parse('fixture :: v4=0.0.0.0'), (None, None))
        self.assertEqual(parse(''), (None, None))

    def test_python_syntax(self):
        for name in ('a22x-modem', 'a22x-modemd.py'):
            compile((HERE / name).read_bytes(), name, 'exec')


if __name__ == '__main__':
    unittest.main()
