"""An unsolicited call-state change must not let a new helper confirm a previous route."""
import contextlib
from pathlib import Path
import sys
from types import MethodType, SimpleNamespace
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_status import load


class Restart(unittest.TestCase):
    def controller(self, receipt, incoming=True):
        self.next_receipt = receipt
        self.status = '42 active'
        self.state = 4
        self.operations = []
        self.pending = []
        self.starts = []

        def variant(kind, value):
            return SimpleNamespace(unpack=lambda: value)

        self.props = {key: variant('b', True) for key in ('BluetoothRequested', 'BluetoothActive')}
        self.props.update({key: variant('b', False) for key in ('BluetoothBlocked', 'Speaker', 'Mute')})
        current = SimpleNamespace(unpack=lambda: self.state)
        table = {'root': {'audio': self.props}, 'call': {'test.Call': {'State': current}}}
        methods = load({'bluetooth_clear', 'bluetooth_poll', 'audio', 'require_local_audio'},
                       V=variant, ROOT='root', CA='audio', I='test', PROPS=table, BT_STATUS=object(),
                       time=SimpleNamespace(monotonic=lambda: 10), Path=lambda p: self,
                       os=SimpleNamespace(path=SimpleNamespace(exists=lambda p: False)),
                       open=lambda *args: contextlib.nullcontext(object()), VOICE_CTL=object(),
                       VOICE='voice', subprocess=SimpleNamespace(Popen=self.spawn, STDOUT=None))
        self.old = SimpleNamespace(poll=lambda: None)
        self.call = SimpleNamespace(ACTIVE=4, RINGING_OUT=3, WAITING=5, HELD=6, TERMINATED=7,
                                    calls=['call'], call_value=lambda p: self.state,
                                    call_current=lambda: 'call' if self.call.calls else None,
                                    update=self.update, bt_request='42', bt_releasing=None,
                                    bt_confirming=None, bt_attempted=True, bt_since=9,
                                    voice=self.old, awake=object(), tone=lambda b: None,
                                    volte_path='call' if incoming else None,
                                    multi_target=lambda state: False, multi_pending=None,
                                    voice_ctl=self.control, _stop_proc=self.stop)
        for key, method in methods.items():
            setattr(self.call, key, MethodType(method, self.call))

    def stop(self, proc, timeout):
        if proc is self.old:
            self.assertEqual(timeout, 7.5)
            self.status = self.next_receipt
            self.operations.append('exit')
        else:
            self.assertIs(proc, self.call.awake or self.previous_inhibitor)

    def update(self, root, interface, **values):
        self.props.update(values)

    def control(self):
        self.pending.append((self.call.bt_request, self.call.bt_releasing, self.call.bt_confirming))
        return True

    def spawn(self, argv, **kwargs):
        self.assertEqual(argv, ['voice', 'run', 'earpiece'])
        self.operations.append('new')
        self.starts.append(self.call.bt_releasing)
        return SimpleNamespace(poll=lambda: None)

    def read_text(self):
        self.operations.append('read')
        if isinstance(self.status, Exception):
            raise self.status
        return self.status

    def hold(self):
        self.state = self.call.HELD
        inhibitor = self.call.awake
        self.call.audio()
        self.assertIsNone(self.call.voice)
        self.assertIs(inhibitor, self.call.awake)
        self.assertEqual(self.operations, ['exit'])

    def test_missing_release_when_active_list_arrives(self):
        for receipt in ('42 active', '42 blocked', '41 reverted', '41 blocked', '', OSError(), UnicodeError()):
            for ims in (True, False):
                with self.subTest(receipt=receipt, ims=ims):
                    self.controller(receipt, ims)
                    self.hold()
                    self.state = self.call.ACTIVE
                    self.call.audio()
                    self.call.audio()
                    self.assertIsNone(self.call.voice)
                    self.assertEqual(self.operations, ['exit', 'read'])
                    self.assertTrue(self.props['BluetoothBlocked'].unpack())
                    self.assertIsNone(self.call.bt_releasing)
                    self.assertIsNone(self.call.bt_confirming)
                    self.assertEqual(self.pending[-1], (None, None, None))
                    with self.assertRaises(RuntimeError):
                        self.call.require_local_audio()

    def test_matching_shutdown_receipt_precedes_new_owner(self):
        for ims in (True, False):
            with self.subTest(ims=ims):
                self.controller('42 reverted', ims)
                self.hold()
                self.state = self.call.ACTIVE
                self.call.audio()
                self.call.audio()
                self.assertEqual(self.operations, ['exit', 'read', 'new'])
                self.assertEqual(self.starts, [None])
                self.assertFalse(self.props['BluetoothBlocked'].unpack())
                self.call.require_local_audio()

    def test_poll_before_unsolicited_transition(self):
        for ok in (True, False):
            with self.subTest(ok=ok):
                self.controller('42 reverted' if ok else '42 blocked')
                self.hold()
                self.call.bluetooth_poll()
                self.state = self.call.ACTIVE
                self.call.audio()
                self.assertEqual(self.starts, [None] if ok else [])
                self.assertEqual(self.props['BluetoothBlocked'].unpack(), not ok)

    def test_ordinary_local_call(self):
        self.controller(AssertionError())
        self.call.bt_attempted = False
        self.call.bt_request = None
        self.call.voice = None
        self.call.audio()
        self.assertEqual(self.operations, ['new'])
        self.assertEqual(self.pending, [])

    def test_end_clears_user_interface_state(self):
        self.controller('42 blocked')
        self.hold()
        self.call.bluetooth_poll()
        self.assertTrue(self.props['BluetoothBlocked'].unpack())
        self.previous_inhibitor = self.call.awake
        self.call.calls.clear()
        self.call.audio()
        self.assertFalse(self.props['BluetoothBlocked'].unpack())
        self.assertFalse(self.call.awake)
        self.assertEqual(self.starts, [])


if __name__ == '__main__':
    unittest.main()
