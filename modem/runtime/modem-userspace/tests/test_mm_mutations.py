"""Static bearers cannot be created or destroyed by a client. No modem I/O."""
import unittest

import test_data_policy as fixture


class StaticModem(unittest.TestCase):
    def setUp(self):
        self.base = q = fixture.SelectionTest('test_proto5_cold_start')
        q.setUp()
        self.m, self.d, self.plane = q.m, q.d, q.plane
        self.v = self.m.V
        self.slots = (self.m.MODEM, self.m.MODEM2)
        self.bearers = (self.m.BEARER, self.m.BEARER2)

    def invoke(self, lane, method, signature='()', *values, simple=False):
        m, d = self.m, self.d
        iface = m.I if lane is None else m.MM_MODEM + ('.Simple' if simple else '')
        path = m.ROOT if lane is None else self.slots[lane]
        inv = fixture.Invocation()
        (self.plane if lane else d).call(d.bus, ':1.30', path, iface, method, self.v(signature, values), inv)
        return inv

    def rejected(self, inv, code='Unsupported'):
        self.assertEqual(inv.error, self.m.I + '.Error.Core.' + code)
        self.assertIsNone(inv.value)

    def activate(self, lane):
        self.base.select(str(lane + 1))
        self.base.lane(lane)
        self.base.reg()
        self.assertEqual(self.base.connect(lane).value.unpack(), (self.bearers[lane],))
        self.assertEqual(self.invoke(lane, 'ListBearers').value.unpack(), ([self.bearers[lane]],))

    def test_create_cannot_return_nonexistent_or_reuse_an_active_bearer(self):
        for lane in (0, 1):
            with self.subTest(lane=lane):
                self.rejected(self.invoke(lane, 'CreateBearer', '(a{sv})', {}))
                self.assertEqual(self.invoke(lane, 'ListBearers').value.unpack(), ([],))
                self.activate(lane)
                self.rejected(self.invoke(lane, 'CreateBearer', '(a{sv})', {'apn': self.v('s', 'example')}))
            self.setUp()

    def test_delete_does_not_disconnect_a_modem_owned_bearer(self):
        for lane in (0, 1):
            self.activate(lane)
            self.d._data_reconnect = [27., 3]
            before = list(self.base.signals)
            for path, error in [(self.bearers[lane], 'Unsupported'), ('/', 'InvalidArgs'),
                                (self.bearers[1-lane], 'InvalidArgs'), ('/absent', 'InvalidArgs')]:
                with self.subTest(lane=lane, path=path):
                    self.rejected(self.invoke(lane, 'DeleteBearer', '(o)', path), error)
                    self.assertTrue((self.plane if lane else self.d).connected())
                    self.assertEqual(self.d._data_reconnect, [27., 3])
                    self.assertEqual(self.base.signals, before)
            self.setUp()

    def test_simple_disconnect_own_and_all_never_foreign(self):
        for lane in (0, 1):
            for target in (self.bearers[lane], '/'):
                with self.subTest(lane=lane, target=target):
                    self.activate(lane)
                    self.rejected(self.invoke(lane, 'Disconnect', '(o)', self.bearers[1-lane], simple=True),
                                  'InvalidArgs')
                    self.assertTrue((self.plane if lane else self.d).connected())
                    self.assertIsNone(self.invoke(lane, 'Disconnect', '(o)', target, simple=True).error)
                    self.assertEqual(self.invoke(lane, 'ListBearers').value.unpack(), ([],))
                self.setUp()

    def test_single_slot_cannot_disconnect_for_an_unknown_target(self):
        self.d.data2 = self.d.sim2 = None
        self.base.select('1')
        self.assertEqual(self.base.connect(0).value.unpack(), (self.m.BEARER,))
        for method in ('Disconnect', 'DeleteBearer'):
            with self.subTest(method=method):
                self.rejected(self.invoke(0, method, '(o)', '/absent', simple=method == 'Disconnect'), 'InvalidArgs')
                self.assertTrue(self.d.connected())

    def test_modes_must_match_an_advertised_pair(self):
        sent = []
        self.d.set_modes = sent.append
        modes = self.m.PROPS[self.m.MODEM][self.m.MM_MODEM]['SupportedModes'].unpack()
        for pair in modes:
            self.assertIsNone(self.invoke(0, 'SetCurrentModes', '((uu))', pair).error)
        expected = [allowed for allowed, _ in modes]
        self.assertEqual(sent, expected)
        for pair in ((0, 0), (0x1e, 8), (0xe, 2), (0x80, 0)):
            with self.subTest(pair=pair):
                self.rejected(self.invoke(0, 'SetCurrentModes', '((uu))', pair))
                self.assertEqual(sent, expected)

    def test_unimplemented_requests_return_standard_errors(self):
        for method, signature, args in [('ScanDevices', '()', ()), ('SetLogging', '(s)', ('DEBUG',)),
                                        ('SetPowerState', '(u)', (2,))]:
            with self.subTest(method=method):
                self.rejected(self.invoke(0 if method == 'SetPowerState' else None, method, signature, *args))
        self.assertFalse(self.base.writes or self.base.setup or self.base.signals)
