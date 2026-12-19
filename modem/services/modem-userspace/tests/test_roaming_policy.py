"""Per-line Simple.Connect roaming policy on a synthetic, already attached PDN."""
import types
import unittest

import test_data_policy as fixture


class RoamingPolicy(unittest.TestCase):
    def setUp(self):
        self.base = q = fixture.SelectionTest('test_proto5_cold_start')
        q.setUp()
        self.m, self.d, self.plane = q.m, q.d, q.plane
        self.v = self.m.V

    def choose(self, lane, home=False):
        self.lane = lane
        self.base.lane(lane)
        self.base.select(str(lane + 1))
        self.base.files[self.m.SIM_STATUS] = 'SIM1 READY events=3\n'
        self.location(home)

    def location(self, home, *, published=True):
        m, d = self.m, self.d
        self.base.files[m.STATE] = 'registered=12 state=%d pdn=5 stop=0 blocked=0 error=0 finished=0' % (2 if home else 6)
        raw = fixture.SAMPLE
        if home:
            raw = raw.replace('cs=6', 'cs=2').replace('ps=6', 'ps=2')
        self.base.reg(raw)
        if published:
            m.PROPS[m.MODEM][m.MM_3GPP]['RegistrationState'] = self.v('u', 1 if home else 5)
            d.sim2.candidate = m.LocalSlot2.witness(self.base.sample)
            d.sim2.line = types.SimpleNamespace(objects=m.slot2_objects(self.base.sample.sample), services=d.persim)

    def request(self, fields=None):
        d, m = self.d, self.m
        path = (m.MODEM, m.MODEM2)[self.lane]
        args = fields if isinstance(fields, m.GLib.Variant) else self.v('(a{sv})', (fields or {},))
        inv = fixture.Invocation()
        (self.plane if self.lane else d).call(d.bus, ':1.30', path, m.MM_MODEM + '.Simple', 'Connect', args, inv)
        return inv

    def forbidden(self, props, code='WrongState'):
        old = len(self.base.setup)
        inv = self.request(props)
        self.assertEqual(inv.error, self.m.I + '.Error.Core.' + code)
        self.assertIsNone(inv.value)
        self.assertEqual(len(self.base.setup), old)

    def drop(self):
        if self.lane:
            self.plane.withdraw()
        else:
            self.d._withdraw_internet(keep_session=True)
        self.base.t += 60

    def test_explicit_home_only_both_lines(self):
        for lane in (0, 1):
            with self.subTest(lane=lane):
                self.choose(lane)
                self.forbidden({'allow-roaming': self.v('b', False)})
                self.assertFalse(self.d.connected() or self.plane.connected())
                self.assertIsNone(self.request({'allow-roaming': self.v('b', True)}).error)
                self.drop()
                self.location(True)
                self.assertIsNone(self.request({'allow-roaming': self.v('b', False)}).error)
                self.drop()

    def test_allowed_operator_classes(self):
        for lane in (0, 1):
            for home in (False, True):
                self.choose(lane, home)
                for mask in (0, 1, 6, 7):
                    props = {'roaming-allowance': self.v('u', mask)}
                    with self.subTest(lane=lane, home=home, mask=mask):
                        if mask in (0, 7, 1 if home else 6):
                            self.assertIsNone(self.request(props).error)
                            self.drop()
                        else:
                            self.forbidden(props)
                for mask in (2, 3, 4, 5):
                    self.forbidden({'roaming-allowance': self.v('u', mask)}, 'Unsupported')

    def test_all_wire_types_and_ambiguous_values(self):
        for lane in (0, 1):
            self.choose(lane)
            for props in ({'allow-roaming': self.v('u', 0)}, {'roaming-allowance': self.v('i', 1)},
                          {'roaming-allowance': self.v('u', 8)},
                          {'roaming-allowance': self.v('u', 1), 'allow-roaming': self.v('b', True)},
                          self.m.GLib.Variant.parse(None, "({'allow-roaming': <false>, 'allow-roaming': <true>},)", None, None)):
                with self.subTest(lane=lane, props=props):
                    self.forbidden(props, 'InvalidArgs')

    def test_old_home_evidence_does_not_cover_current_roaming(self):
        for lane in (0, 1):
            self.choose(lane, True)
            self.location(False, published=False)
            self.forbidden({'allow-roaming': self.v('b', False)})
            self.location(False)
            self.location(True, published=False)
            self.forbidden({'roaming-allowance': self.v('u', 1)})

    def test_no_registration_or_sms_only(self):
        for lane in (0, 1):
            self.choose(lane, True)
            obj = self.d.sim2.objects[self.m.MODEM2] if lane else self.m.PROPS[self.m.MODEM]
            for state in (0, 2, 3, 4, 6, 7, 8, 11):
                obj[self.m.MM_3GPP]['RegistrationState'] = self.v('u', state)
                self.forbidden({'allow-roaming': self.v('b', False)})

    def test_no_proof_for_card_change(self):
        for lane in (0, 1):
            self.choose(lane, True)
            if lane:
                self.d.sim2.candidate = None
            else:
                self.base.files[self.m.SIM_STATUS] = 'SIM1 CARD_NOT_PRESENT events=4\n'
            self.forbidden({'allow-roaming': self.v('b', False)})

    def test_move_during_setup(self):
        orig = self.m.session_addresses
        for lane in (0, 1):
            self.choose(lane, True)
            def move():
                self.location(False, published=False)
                return orig()
            self.m.session_addresses = move
            self.assertEqual(self.request({'allow-roaming': self.v('b', False)}).error,
                             self.m.I + '.Error.Core.WrongState')
            self.assertFalse(self.d.connected() or self.plane.connected())
        self.assertFalse(self.base.writes or self.base.commands)

    def test_stricter_active_policy_and_withdrawal(self):
        for lane in (0, 1):
            self.choose(lane, True)
            self.assertIsNone(self.request({'allow-roaming': self.v('b', False)}).error)
            self.assertIsNone(self.request().error)
            self.assertIsNone(self.base.connect(lane, bearer=True).error)
            self.location(False)
            self.d.check_data_policy()
            self.assertFalse(self.d.connected() or self.plane.connected())
            self.assertFalse(self.base.writes or self.base.commands)
            self.assertIsNone(self.request().error)
            self.drop()

    def test_hot_swap_with_same_network(self):
        for lane in (0, 1):
            self.choose(lane, True)
            self.assertIsNone(self.request({'roaming-allowance': self.v('u', 1)}).error)
            if lane:
                self.d.sim2.line = types.SimpleNamespace(objects=self.d.sim2.objects, services=self.d.persim)
            else:
                self.base.files[self.m.SIM_STATUS] = 'SIM1 READY events=5\n'
            self.d.check_data_policy()
            self.assertFalse(self.d.connected() or self.plane.connected())
            self.drop()


if __name__ == '__main__':
    unittest.main()
