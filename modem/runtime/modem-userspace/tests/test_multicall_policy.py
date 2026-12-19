"""Call-management policy belongs to the service on both graphical and headless rootfs."""
from pathlib import Path
import importlib.util
import os
import sys
import unittest
from unittest.mock import patch, Mock

LIB = Path(__file__).resolve().parents[1] / 'root-usr/lib/a22x/lib'
AUTO = LIB / 'a22x-d17-auto-v1'


class Policy(unittest.TestCase):
    def setUp(self):
        spec = importlib.util.spec_from_file_location('d18_voice', AUTO / 'a22x-modemd.py')
        self.m = importlib.util.module_from_spec(spec)
        with patch.object(sys, 'path', [str(LIB/'a22x-modem'), str(AUTO/'lib'), *sys.path]):
            spec.loader.exec_module(self.m)
        self.m._read_text = lambda p: ''
        self.m._new_events = lambda *a, **k: []
        self.m.open = lambda *args: self.fail('unexpected file access')

    def service(self, cs, ims):
        env = {k: v for k, v in [('A22X_CS_MULTI', cs), ('A22X_IMS_MULTI', ims)] if v is not None}
        with patch.dict(os.environ, env, clear=True), patch.object(Path, 'is_file', return_value=False), \
                patch.object(Path, 'read_bytes', side_effect=AssertionError('unexpected UI or file dependency')):
            d = self.m.Modemd()
            d.ims_send = Mock(return_value=True)
            d.multi_bind(object())
            return d

    def test_explicit_and_independent(self):
        for cs in (None, '0', '1', 'true'):
            for ims in (None, '0', '1', 'yes'):
                with self.subTest(cs=cs, ims=ims):
                    d = self.service(cs, ims)
                    self.assertIs(d.cs_admit(), cs == '1')
                    self.assertIs(d.multi_live, ims == '1')
                    self.assertFalse(d.multi_ready)
                    if ims == '1':
                        d.ims_send.assert_called_once_with('multi enable')
                    else:
                        d.ims_send.assert_not_called()
                    voice = self.m.PROPS[self.m.MODEM][self.m.I + '.Modem.Voice']
                    self.assertEqual(voice['A22xCallManagement'].unpack(), '1' in (cs, ims))

    def test_policy_is_fixed_on_service_start(self):
        d = self.service(None, None)
        with patch.dict(os.environ, {'A22X_CS_MULTI': '1', 'A22X_IMS_MULTI': '1'}):
            d.multi_bind(object())
            self.assertFalse(d.cs_admit() or d.multi_live)
            d.ims_send.assert_not_called()

    def test_child_rejection_does_not_make_ims_live(self):
        d = self.service('1', '1')
        d.ims_send = Mock(return_value=False)
        d.multi_bind(object())
        self.assertFalse(d.multi_live or d.multi_ready)
        d.ims_send.assert_called_once_with('multi enable')
        d.ims_send.reset_mock()
        d.multi_bind(None)
        d.ims_send.assert_not_called()

    def test_call_waiting_prevents_implicit_answer_on_hold(self):
        d = self.service('1', None)
        d.present = True
        d.command = Mock()
        d.call_live = lambda: ['active', 'waiting']
        d.call_value = lambda p: d.ACTIVE if p == 'active' else d.WAITING
        d.update = Mock()
        d.cs_hold_capabilities()
        self.assertEqual(d.update.call_count, 2)
        for args in d.update.call_args_list:
            self.assertFalse(args.kwargs['A22xCanHold'].unpack())
        d.command.assert_not_called()

    def test_cs_capability_cannot_override_pending_action_or_missing_radio(self):
        d = self.service('1', None)
        d.call_live = lambda: ['active']
        d.call_value = lambda p: d.ACTIVE
        d.update = Mock()
        for present, busy, expected in ((False, None, False), (True, object(), False), (True, None, True)):
            d.present, d.cs_action = present, busy
            d.cs_hold_capabilities()
            self.assertIs(d.update.call_args.kwargs['A22xCanHold'].unpack(), expected)


if __name__ == '__main__':
    unittest.main()
