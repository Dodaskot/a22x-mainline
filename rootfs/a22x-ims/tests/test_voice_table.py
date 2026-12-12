"""Selection tests with synthetic operators, no SIMs."""
from copy import deepcopy
import unittest
from rules import select, FEATURES, QUALIFIERS

ROW = dict.fromkeys(QUALIFIERS,'')
ROW.update(mccmnc='00101',mnoname='Example@locale')
DEFAULT = dict.fromkeys(FEATURES,False)
DEFAULT.update(name='default',mnoname='DEFAULT',subscribe_for_reg=True,transport='udp-preferred',
               secure_client_port=5000,secure_server_port=6000,ringing_timer=30,ringback_timer=32,
               subscriber_timer=600000)
VOICE = dict(mnoname='Example',pdn='ims',support_ipsec=True,ipver='ipv4v6',
             network=[dict(type='lte,wifi',enabled=True,services=['mmtel','smsip'])],
             ringing_timer=130,ringback_timer=130)


class TestVoice(unittest.TestCase):
    def get(self, rows=(ROW,), profiles=(DEFAULT,VOICE)):
        return select(rows, profiles)[0]

    def test_select(self):
        one=self.get()
        self.assertEqual(list(one),['00101'])
        self.assertEqual(one['00101'],dict(secure_client_port=5000,secure_server_port=6000,
                                         ringing_timer=130,ringback_timer=130,subscriber_timer=600000))
        self.assertNotIn('services',repr(one))

    def test_different_virtual_operator(self):
        for key in QUALIFIERS:
            special={**ROW,key:'x','mnoname':'Example2'}
            self.assertEqual(self.get([special]),{})
            self.assertEqual(self.get([special, ROW]),{})

    def test_equivalent(self):
        self.assertEqual(self.get([ROW,{**ROW,'mnoname':'example@B'}]),self.get())

    def test_secondary(self):
        self.assertEqual(self.get(profiles=(DEFAULT,VOICE,{**VOICE,'pdn':'default'})),self.get())
        self.assertFalse(self.get(profiles=(DEFAULT,VOICE,VOICE)))

    def test_no_downgrade(self):
        for row in [dict(pdn='default'), dict(support_ipsec=False),dict(ipver='ipv4'),
                    dict(transport='tcp'),dict(need_transport_in_contact=True),
                    dict(subscribe_for_reg=False),dict(secure_client_port=5060),
                    dict(ringing_timer='x'),dict(ringing_timer=0),dict(subscriber_timer=20),
                    dict(secure_server_port=5010),dict(use_precondition='ambiguous')]:
            self.assertFalse(self.get(profiles=(DEFAULT,{**VOICE,**row})))

    def test_required_service(self):
        for value in [dict(enabled=False),dict(services=['smsip']),dict(type='wifi')]:
            row=deepcopy(VOICE)
            row['network'][0].update(value)
            self.assertFalse(self.get(profiles=(DEFAULT,row)))

    def test_unassigned(self):
        self.assertEqual(self.get([{**ROW,'mccmnc':'00101f'}]),{})
        with self.assertRaises(ValueError):
            self.get([{**ROW,'mccmnc':'bad'}])

if __name__=='__main__':
    unittest.main()
