"""Check the voice owner's acknowledgement with no sound card, system bus or radio."""
from pathlib import Path
from types import MethodType, SimpleNamespace
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_status import load


class Release(unittest.TestCase):
    def setUp(self):
        self.make_host()

    def make_host(self):
        self.now = 12.0
        self.status = ''
        self.process_exit = None
        self.publish_at_exit = None
        self.writes = []
        self.can_write = True

        def value(signature, raw):
            self.assertEqual(signature, 'b')
            return SimpleNamespace(unpack=lambda: raw)

        self.props = {name: value('b', name == 'BluetoothRequested')
                      for name in ('BluetoothRequested', 'BluetoothActive', 'BluetoothBlocked')}
        clock = SimpleNamespace(monotonic=lambda: self.now)
        fn = load({'bluetooth_clear', 'bluetooth_poll', 'require_local_audio'},
                  Path=lambda key: self, time=clock, BT_STATUS=object(),
                  PROPS={'root': {'audio': self.props}}, ROOT='root', CA='audio', V=value)
        self.host = SimpleNamespace(bt_request='42', bt_releasing=None, bt_confirming=None,
                                    voice=SimpleNamespace(poll=self.poll), voice_ctl=self.control,
                                    bt_since=1.0, update=self.update)
        for key, method in fn.items():
            setattr(self.host, key, MethodType(method, self.host))

    def read_text(self):
        if isinstance(self.status, Exception):
            raise self.status
        return self.status

    def poll(self):
        # The owner replaces the receipt just before its process exits.
        if self.publish_at_exit is not None:
            self.status = self.publish_at_exit
            self.process_exit = 0
        return self.process_exit

    def control(self):
        self.writes.append(self.host.bt_confirming)
        return self.can_write

    def update(self, root, interface, **values):
        self.assertEqual((root, interface), ('root', 'audio'))
        self.props.update(values)

    def flags(self):
        return tuple(self.props[k].unpack() for k in
                     ('BluetoothRequested', 'BluetoothActive', 'BluetoothBlocked'))

    def test_dead_owner_needs_current_release(self):
        for status in ('', '42 active', '42 blocked', '41 reverted', '41 blocked',
                       '42 reverting', OSError(), UnicodeError()):
            for release in (False, True):
                with self.subTest(status=status, release=release):
                    self.make_host()
                    self.status = status
                    if release:
                        self.host.bluetooth_clear(wait=True)
                    self.process_exit = 0
                    with self.assertRaises(RuntimeError):
                        self.host.require_local_audio()
                    self.assertEqual(self.flags(), (False, False, True))
                    self.assertEqual(self.writes, [None])

    def test_final_receipt_is_read_after_poll(self):
        self.status = '42 active'
        self.publish_at_exit = '42 reverted'
        self.host.bluetooth_clear(wait=True)
        try:
            self.host.require_local_audio()
        except RuntimeError as err:
            self.fail(str(err))
        self.assertEqual(self.flags(), (False, False, False))
        self.assertEqual(self.writes, [None])

    def test_stale_success_does_not_cover_shutdown_failure(self):
        self.status = '42 reverted'
        self.publish_at_exit = '42 blocked'
        with self.assertRaises(RuntimeError):
            self.host.require_local_audio()
        self.assertEqual(self.flags(), (False, False, True))

    def test_normal_exit_and_collected_owner(self):
        self.process_exit = 0
        self.status = '42 reverted' + '\n'
        self.host.require_local_audio()
        self.assertEqual(self.flags(), (False, False, False))
        self.assertIsNone(self.host.bt_request)
        self.assertEqual(self.writes, [None])
        self.host.voice = None
        self.host.bt_request = '43'
        with self.assertRaises(RuntimeError):
            self.host.require_local_audio()
        self.assertEqual(self.flags(), (False, False, True))

    def test_request_timeout_needs_release(self):
        self.status = '41 active'
        with self.assertRaises(RuntimeError):
            self.host.require_local_audio()
        self.assertEqual(self.writes, [])
        self.now += .001
        with self.assertRaises(RuntimeError):
            self.host.require_local_audio()
        self.assertEqual(self.flags(), (False, False, False))
        self.assertEqual((self.host.bt_releasing, self.host.bt_confirming), ('42', '42'))
        self.assertEqual(self.writes, ['42'])
        for state in ('42 active', '41 reverted', 'unreadable', OSError()):
            self.status = state
            with self.assertRaises(RuntimeError):
                self.host.require_local_audio()
        self.assertEqual(self.writes, ['42'])
        self.status = '42 reverted'
        self.host.require_local_audio()
        self.assertIsNone(self.host.bt_releasing)
        self.assertEqual(self.writes, ['42', None])

    def test_release_deadline_blocks_without_positive_reply(self):
        self.now = 30.0
        with self.assertRaises(RuntimeError):
            self.host.require_local_audio()
        self.now += 11.0
        with self.assertRaises(RuntimeError):
            self.host.require_local_audio()
        self.assertEqual(self.flags(), (False, False, False))
        self.now += .002
        with self.assertRaises(RuntimeError):
            self.host.require_local_audio()
        self.assertEqual(self.flags(), (False, False, True))
        self.assertEqual(self.writes, ['42', None])

    def test_failed_release_write_does_not_advance_the_deadline(self):
        self.now = 20.0
        self.can_write = False
        for delay in (0, 1, 10.999):
            self.now = 20.0 + delay
            with self.assertRaises(RuntimeError):
                self.host.require_local_audio()
            self.assertEqual(self.host.bt_since, 20.0)
            self.assertIsNone(self.host.bt_confirming)
        self.assertEqual(self.writes, ['42'] * 3)
        self.can_write = True
        self.now = 31.001
        with self.assertRaises(RuntimeError):
            self.host.require_local_audio()
        self.assertEqual(self.flags(), (False, False, True))

    def test_active_headset_stays_active(self):
        self.now = 60.0
        self.status = '42 active'
        with self.assertRaises(RuntimeError):
            self.host.require_local_audio()
        self.assertEqual(self.flags(), (True, True, False))
        self.assertEqual(self.writes, [])
        self.host.bluetooth_clear(wait=True)
        self.status = '42 reverted'
        self.host.require_local_audio()
        self.assertEqual(self.flags(), (False, False, False))

    def test_no_request_does_not_consult_owner(self):
        self.host.bt_request = None
        self.host.voice = object()
        self.status = AssertionError()
        self.host.require_local_audio()
        self.assertEqual(self.writes, [])


if __name__ == '__main__':
    unittest.main()
