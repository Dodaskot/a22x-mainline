"""NM and MM family selection, using a synthetic attached PDN on each SIM."""
from itertools import product
import unittest

import test_data_policy as fixture

V6 = '2001:db8::17'
V4 = {'address': '192.0.2.17', 'dns': ['192.0.2.53']}
SESSIONS = {1: (None, V4), 2: (V6, None), 4: (V6, V4)}


class AddressFamily(unittest.TestCase):
    def setUp(self):
        self.base = q = fixture.SelectionTest('test_proto5_cold_start')
        q.setUp()
        self.m, self.d, self.plane = q.m, q.d, q.plane
        self.v = self.m.V
        self.m.dns64_resolvers = lambda: ('2001:db8::53',)

    def pdn(self, lane, actual):
        m, q = self.m, self.base
        self.lane = lane
        q.t += 60
        q.lane(lane)
        q.select(str(lane + 1))
        q.reg()
        self.source = SESSIONS[actual]
        m.session_addresses = lambda: self.source
        self.handler = self.plane if lane else self.d
        self.modem = (m.MODEM, m.MODEM2)[lane]
        self.path = (m.BEARER, m.BEARER2)[lane]
        self.props = m.PROPS[self.path][m.I + '.Bearer']

    def release(self):
        if self.lane:
            self.plane.withdraw()
        else:
            self.d._withdraw_internet(keep_session=True)

    def request(self, family):
        m = self.m
        inv = fixture.Invocation()
        arg = family if isinstance(family, m.GLib.Variant) else self.v('u', family)
        args = arg if arg.get_type_string() == '(a{sv})' else self.v('(a{sv})', ({'ip-type': arg},))
        self.handler.call(self.d.bus, ':1.30', self.modem, m.MM_MODEM + '.Simple', 'Connect', args, inv)
        return inv

    def published(self, expected):
        self.assertTrue(self.handler.connected())
        self.assertEqual(self.props['Properties'].unpack(), {'ip-type': expected})
        for family in (4, 6):
            cfg = self.props['Ip%dConfig' % family].unpack()
            if expected == 4 or family == (4 if expected == 1 else 6):
                self.assertEqual(cfg['method'], 2)
                self.assertEqual(cfg['address'], V4['address'] if family == 4 else V6)
            else:
                self.assertEqual(cfg, {'method': 0})
        # Loss tracking must watch the physical session, even on a single-family publication.
        self.assertEqual(self.plane.addresses if self.lane else self.d.bearer_addresses, self.source)

    def test_mobile_data_ports_advertise_all_implemented_families(self):
        m = self.m
        self.pdn(1, 1)
        second = m.slot2_objects(self.base.sample.sample)
        self.assertEqual(second[m.MODEM2][m.MM_MODEM]['SupportedIpFamilies'].unpack(), 0)
        self.plane.overlay(second)
        for obj in [m.PROPS[m.MODEM], second[m.MODEM2]]:
            self.assertEqual(obj[m.MM_MODEM]['SupportedIpFamilies'].unpack(), 7)

    def test_family_matrix_on_both_modems(self):
        for lane, actual, requested in product((0, 1), SESSIONS, (0, 1, 2, 4, 0xffffffff)):
            with self.subTest(lane=lane, available=actual, requested=requested):
                self.pdn(lane, actual)
                before = len(self.base.setup)
                try:
                    inv = self.request(requested)
                    if actual != 4 and requested not in (0, 0xffffffff, actual):
                        self.assertEqual(inv.error, self.m.I + '.Error.Core.WrongState')
                        self.assertEqual(len(self.base.setup), before)
                        self.assertFalse(self.handler.connected())
                    else:
                        self.assertIsNone(inv.error)
                        self.assertEqual(inv.value.unpack(), (self.path,))
                        self.published(actual if requested in (0, 0xffffffff) else requested)
                finally:
                    self.release()

    def test_invalid_families_and_duplicate_are_side_effect_free(self):
        for lane in (0, 1):
            self.pdn(lane, 4)
            for value in (3, 5, 6, 7, 8, 16, self.v('s', 'v4'), self.v('i', 1), self.v('b', True),
                          self.m.GLib.Variant.parse(None, "({'ip-type': <uint32 1>, 'ip-type': <uint32 2>},)", None, None)):
                with self.subTest(lane=lane, value=str(value)):
                    inv = self.request(value)
                    code = 'Unsupported' if value == 8 else 'InvalidArgs'
                    self.assertEqual(inv.error, self.m.I + '.Error.Core.' + code)
                    self.assertFalse(self.handler.connected())
                    self.assertFalse(self.base.setup or self.base.writes or self.base.commands)

    def test_an_existing_family_is_not_replaced_by_another_client(self):
        for lane in (0, 1):
            self.pdn(lane, 4)
            self.assertIsNone(self.request(1).error)
            self.published(1)
            saved = list(self.base.signals)
            self.assertIsNone(self.base.connect(lane, bearer=True).error)
            self.assertIsNone(self.request(0xffffffff).error)
            for requested in (2, 4):
                self.assertEqual(self.request(requested).error, self.m.I + '.Error.Core.WrongState')
                self.published(1)
            self.assertEqual(self.base.signals, saved)
            self.release()
            self.assertEqual(self.props['Properties'].unpack(), {})
            self.assertIsNone(self.request(2).error)
            self.published(2)
            self.release()

    def test_changed_session_during_setup_cannot_publish_stale_addresses(self):
        for lane in (0, 1):
            self.pdn(lane, 4)
            def switch(argv, **kwargs):
                self.source = SESSIONS[1]
                return self.base.fake_run(argv, **kwargs)
            self.m.subprocess.run = switch
            self.assertEqual(self.request(2).error, self.m.I + '.Error.Core.WrongState')
            self.assertFalse(self.handler.connected())
            self.assertFalse(self.props['Properties'].unpack())

    def test_dns64_is_used_only_on_an_ipv6_only_session(self):
        for actual, lane in product((2, 4), (0, 1)):
            self.pdn(lane, actual)
            self.assertIsNone(self.request(2).error)
            self.published(2)
            self.assertEqual('dns1' in self.props['Ip6Config'].unpack(), actual == 2)
            self.release()
