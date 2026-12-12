"""The local data catalogue must be unable to override the voice and service tables."""
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import carrier_codes as codes
import data_index as data
import ussi


class MergeIndex(unittest.TestCase):
    def setUp(self):
        self.src = Path(self.enterContext(tempfile.TemporaryDirectory())) / 'catalogue'
        self.voice = dict(mno_by_plmn={'00101': 5}, voice_by_plmn={'00101': {}})
        self.main = dict(self.voice, ussi_by_plmn={'00101': 'online'})
        self.original = json.dumps(self.main).encode()
        self.rows = {'00101': ['ipv4v6', 'net.example'], '001002': None}
        self.reference = dict(self.main, data_profiles_v1=self.rows)

    def merged(self, index):
        self.src.write_text(json.dumps(index))
        return json.loads(data.merge_index(self.original, self.src))

    def test_exact_data_only(self):
        for base in (self.voice, self.main):
            self.assertEqual(self.merged(dict(base, data_profiles_v1=self.rows)), self.reference)
        self.assertEqual(json.loads(self.original), self.main)

    def test_mismatch_and_unknown_field(self):
        for wrong in (dict(voice_by_plmn={}), dict(mno_by_plmn={}), dict(ussi_by_plmn={}),
                      dict(extra={}), dict(mno_by_plmn={'00101': 5.0})):
            with self.assertRaises(ValueError):
                self.merged(self.reference | wrong)

    def test_blocked_profiles_and_protocols(self):
        for value in (None, ['ip', 'a.example'], ['ipv6', 'b.example'], ['ipv4v6', 'c.example']):
            merged = self.merged(dict(self.voice, data_profiles_v1={'00101': value}))
            self.assertEqual(merged['data_profiles_v1'], {'00101': value})

    def test_no_malformed_substitutes(self):
        for invalid in (False, [True], 'net', {}, ['ip', ''], ['ipv4', 'a'], ['ip', 'a-'],
                        ['ip', 'x..y'], ['ipv6', 'a' * 64], ['ip', 'a', 'b'],
                        ['ip', 'a' * 55 + '.' + 'b' * 44], ['ip', []], [[], 'a']):
            with self.assertRaises(ValueError):
                self.merged(dict(self.voice, data_profiles_v1={'00101': invalid}))

    def test_missing_or_unusable_index(self):
        for bad in (self.voice, None, [], {}, dict(self.voice, data_profiles_v1={}),
                    dict(self.voice, data_profiles_v1={'001': None}),
                    dict(self.voice, data_profiles_v1={'00101x': None}),
                    dict(self.voice, data_profiles_v1={'00101٠': None})):
            with self.assertRaises(ValueError):
                self.merged(bad)

    def test_duplicate_keys(self):
        self.src.write_text(json.dumps(self.reference).replace('"001002": null', '"00101": null'))
        with self.assertRaisesRegex(ValueError, 'Duplicate'):
            data.merge_index(self.original, self.src)

    def test_input_and_output_caps(self):
        self.src.write_bytes(b'{' * 101)
        with patch.object(data, 'LIMIT', 100), self.assertRaisesRegex(ValueError, 'too large'):
            data.merge_index(self.original, self.src)
        raw = data.encode(dict(self.voice, data_profiles_v1=self.rows)).encode()
        self.src.write_bytes(raw)
        with patch.object(data, 'LIMIT', len(raw)), self.assertRaisesRegex(ValueError, 'Merged'):
            data.merge_index(self.original, self.src)

    def test_already_merged(self):
        self.src.write_text(json.dumps(self.reference))
        with self.assertRaises(ValueError):
            data.merge_index(self.src.read_bytes(), self.src)


class PolicyLookup(unittest.TestCase):
    def setUp(self):
        self.ops = ['fixture'] * 51
        self.ops[27] = 'sget-object v1, %s.SAMPLE:%s' % (codes.MNO, codes.MNO)
        self.ops[42] = 'call.getVopsIndication:'
        self.ops[44] = 'flag.NOT_SUPPORTED:'
        self.digest = hashlib.sha256('\n'.join(self.ops).encode()).hexdigest()

    def test_unqualified_instructions(self):
        with self.assertRaises(ValueError):
            codes.runtime_policy(self.ops, {'SAMPLE':'example'})
        with patch.object(codes, 'POLICY_DIGEST', self.digest):
            with self.assertRaises(ValueError):
                codes.runtime_policy(self.ops[:-1], {'SAMPLE':'example'})
            with self.assertRaises(ValueError):
                codes.runtime_policy(self.ops, {})

    def test_only_the_encoded_mapping(self):
        with patch.object(codes, 'POLICY_DIGEST', self.digest):
            selected = codes.runtime_policy(self.ops, {'FIRST':'first', 'SAMPLE':'example'})
            self.assertEqual(selected, 'example')
            self.ops[44] = 'changed'
            with self.assertRaises(ValueError):
                codes.runtime_policy(self.ops, {'SAMPLE':'example'})

    def test_missing_runtime_exclusion(self):
        for missing in ('', None, False):
            with self.assertRaises(ValueError):
                ussi.eligible({}, [], [], {}, missing)


if __name__ == '__main__':
    unittest.main()
