"""The local reply token belongs to one command and never becomes the destination."""
import ast
from pathlib import Path
import re
from types import SimpleNamespace
import unittest

FILE = Path(__file__).resolve().parents[1] / 'src' / 'a22x_ims.py'


class SessionLost(Exception):
    pass


class ReplyOwner(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tree = ast.parse(FILE.read_bytes())
        defs = [n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == 'outgoing_command']
        defs += [f for k in tree.body if isinstance(k, ast.ClassDef) and k.name == 'Service'
                 for f in k.body if isinstance(f, ast.FunctionDef) and f.name == 'step']
        if len(defs) != 2 or any(d.decorator_list for d in defs):
            raise ValueError('unexpected service methods')
        cls.code = compile(ast.Module(defs, []), '<in-memory worker>', 'exec')
        decisions = [f for k in tree.body if isinstance(k, ast.ClassDef) and k.name == 'Service'
                     for method in k.body if isinstance(method, ast.FunctionDef) and method.name == 'outgoing'
                     for f in method.body if isinstance(f, ast.FunctionDef) and f.name == 'hang']
        if len(decisions) != 1:
            raise ValueError('outgoing dialog decision')
        cls.stop_code = compile(ast.Module(decisions, []), '<dialog owner>', 'exec')

    def setUp(self):
        self.events = []
        self.losses = []
        env = dict(re=re, say=self.events.append, log=lambda *a: None, SessionLost=SessionLost)
        exec(self.code, env)
        self.reply = env['outgoing_command']
        self.step = env['step']
        self.next = '@41 unnamed'
        commands = SimpleNamespace(poll=lambda value: None, take=self.take)
        self.calls = []
        self.service = SimpleNamespace(
            stopping=False, registered=True, cmds=commands,
            ussi=SimpleNamespace(control=lambda **kwargs: None),
            usable=lambda: True, outgoing=self.calls.append, lost=self.losses.append)

    def take(self, *actions):
        if 'call' in actions and self.next is not None:
            payload = self.next
            self.next = None
            return 'call', payload

    def decision(self, items):
        def drop(*keys):
            items[:] = [k for k in items if k not in keys]

        def take(*keys):
            for idx, action in enumerate(items):
                if action in keys:
                    return items.pop(idx), ''

        self.service.cmds.take = take
        self.service.cmds.drop = drop
        env = {'self': self.service}
        exec(self.stop_code, env)
        return env['hang']()

    def test_previous_incoming_busy_is_not_a_hangup(self):
        pending = ['busy']
        self.assertFalse(self.decision(pending))
        self.assertEqual(pending, [])

    def test_current_hangup_is_preserved(self):
        self.assertTrue(self.decision(['busy', 'hangup']))
        self.assertFalse(self.service.stopping)

    def test_current_stop_is_preserved(self):
        self.assertTrue(self.decision(['busy', 'quit']))
        self.assertTrue(self.service.stopping)

    def test_destination_excludes_the_local_token(self):
        target, emit = self.reply('@21 unnamed')
        self.assertEqual(target, 'unnamed')
        emit('progress')
        emit('active')
        self.assertEqual(self.events, ['out 21 progress', 'out 21 active'])

    def test_two_independent_callbacks(self):
        _, old = self.reply('@7 unused')
        _, current = self.reply('@9 unused')
        current('ringing')
        old('ended remote')
        current('active')
        self.assertEqual(self.events, ['out 9 ringing', 'out 7 ended remote', 'out 9 active'])

    def test_collision_does_not_change_previous_token(self):
        _, old = self.reply('@8 unused')
        _, rejected = self.reply('@10 unused')
        rejected('fallback incoming-collision')
        old('ended local')
        self.assertEqual(self.events, ['out 10 fallback incoming-collision', 'out 8 ended local'])

    def test_unavailable_before_call(self):
        self.service.usable = lambda: False
        self.step(self.service)
        self.assertEqual(self.calls, [])
        self.assertEqual(self.events, ['out 41 fallback not-registered'])

    def test_registered_handoff_once(self):
        self.step(self.service)
        self.assertEqual(self.calls, ['@41 unnamed'])
        self.assertEqual(self.events, [])

    def test_session_loss_is_attributed(self):
        def fail(_):
            raise SessionLost()
        self.service.outgoing = fail
        self.step(self.service)
        self.assertEqual(self.events, ['out 41 ended failed:session-lost'])
        self.assertEqual(self.losses, ['session-lost'])

    def test_unexpected_error_is_attributed(self):
        def fail(_):
            raise RuntimeError('synthetic detail')
        self.service.outgoing = fail
        self.step(self.service)
        self.assertEqual(self.events, ['out 41 ended failed:RuntimeError'])
        self.assertEqual(self.losses, ['error'])

    def test_plain_command_never_invents_a_token(self):
        destination, emit = self.reply('unrouted')
        self.assertEqual(destination, 'unrouted')
        emit('ended remote')
        self.assertEqual(self.events, ['ended remote'])


if __name__ == '__main__':
    unittest.main()
