"""Reproduce the catalogue rules using only generated labels and temporary files."""
from hashlib import sha256
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / 'build_data.py'
tool = SimpleNamespace(**runpy.run_path(str(SCRIPT)))
MCC = '0' * 3
MNC = '0' * 2
HOME = MCC + MNC
ALT = HOME + '0'
FIRST, SECOND = 'fixture-a', 'fixture-b'
SECRET = 'discard-this-marker'
BASE = dict(mno_by_plmn={}, voice_by_plmn={}, ussi_by_plmn={})


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':')).encode('utf-8')


def xml(*rows, label='a'):
    root = ET.Element('apns', {'version':label})
    for row in rows:
        attrs = dict(mcc=MCC, mnc=MNC, apn=FIRST, type='default')
        ET.SubElement(root, 'apn', attrs | row)
    return ET.tostring(root, encoding='utf-8')


LEFT = xml({})
RIGHT = xml({}, label='b')
CONFLICT = xml({}, {'apn':SECOND})
PREVIOUS = xml({}, label='c')
PICK = encode({HOME:['ipv4v6', FIRST]})


def table(left=LEFT, right=RIGHT, **kwargs):
    return tool.build_index(left, right, **kwargs)[0]


class Automatic(unittest.TestCase):
    def test_equal_unique_pair(self):
        rows, stats = tool.build_index(LEFT, RIGHT)
        self.assertEqual(rows, {HOME:['ipv4v6', FIRST]})
        self.assertEqual(stats['automatic_both'], 1)
        self.assertEqual(stats['inferred_automatic'], 1)

    def test_distinct_mnc_width_and_one_source(self):
        rows, stats = tool.build_index(LEFT, xml({'mnc':MNC + '0', 'apn':SECOND}))
        self.assertEqual(rows, {HOME:['ipv4v6', FIRST], ALT:['ipv4v6', SECOND]})
        self.assertEqual((stats['automatic_current'], stats['automatic_providers']), (1, 1))

    def test_conflict_never_uses_order(self):
        for left in (CONFLICT, xml({'apn':SECOND}, {})):
            self.assertEqual(table(left), {HOME:None})
            self.assertEqual(table(RIGHT, left), {HOME:None})
        self.assertEqual(table(xml({'protocol':'ip'}), xml({'protocol':'ipv6'})), {HOME:None})

    def test_disabled_and_non_data_do_not_pollute(self):
        for record in ({'type':'mms'}, {'type':'ims'}, {'carrier_enabled':'false'}, {'carrier_enabled':'0'}):
            self.assertEqual(table(xml({}, record | {'apn':SECOND})), {HOME:['ipv4v6', FIRST]})

    def test_repeated_values_and_case(self):
        left = xml({'type':'DEFAULT, mms', 'apn':FIRST.upper()}, {'type':'*'}, {'type':''})
        self.assertEqual(table(left), {HOME:['ipv4v6', FIRST]})

    def test_protocol_names(self):
        for text, expected in (('IP', 'ip'), ('IPv4', 'ip'), ('IPv6', 'ipv6'), ('IPv4v6', 'ipv4v6')):
            row = {'protocol':text, 'roaming_protocol':text.lower()}
            self.assertEqual(table(xml(row), xml(row, label='b')), {HOME:[expected, FIRST]})

    def test_restrictions_and_unrecognized_attributes_block(self):
        for key in ('mvno_type', 'mvno_match_data', 'proxy', 'port', 'roaming', 'databearer',
                    'bearer', 'bearer_bitmask', 'network_type_bitmask', 'profile_id', 'carrier_id',
                    'apn_set_id', 'unknown_qualifier', 'auth', 'user', 'password', 'authtype',
                    'protocol', 'roaming_protocol', 'carrier_enabled'):
            with self.subTest(field=key):
                self.assertEqual(table(xml({}, {key:SECRET})), {HOME:None})

    def test_roaming_protocol_mismatch(self):
        self.assertEqual(table(xml({'protocol':'ip', 'roaming_protocol':'ipv6'})), {HOME:None})

    def test_no_account_or_display_name_forwarded(self):
        for key in ('carrier', 'user', 'password', 'server', 'mmsc', 'auth'):
            data, report = tool.enrich(encode(BASE), xml({key:SECRET}), RIGHT)
            self.assertNotIn(SECRET.encode(), data + encode(report))

    def test_apn_bounds(self):
        for name in ('', ' ', '.', '.bad', 'bad.', 'bad..name', '-bad', 'bad-', 'a_b',
                     'x' * 64, 'x' * 36 + '.' + 'y' * 63, '\u212a', 'x\ny'):
            with self.subTest(size=len(name)):
                self.assertEqual(table(xml({'apn':name})), {HOME:None})
        self.assertTrue(tool.valid_apn('x' * 35 + '.' + 'y' * 63))

    def test_invalid_home_rows_counted_separately(self):
        left = xml({}, {'mcc':'x'}, {'mnc':' '}, {'mnc':'0'}, {'mnc':'0' * 4})
        rows, stats = tool.build_index(left, RIGHT)
        self.assertEqual(rows, {HOME:['ipv4v6', FIRST]})
        self.assertEqual(stats['ignored_invalid_network_rows'], 4)

    def test_xml_schema_and_size(self):
        for value in (b'', b'<', b'<other/>', b'<apns/>', b'<apns><row/></apns>',
                      b'<apns><apn><nested/></apn></apns>', b'\xff', LEFT.decode().encode('utf-16'),
                      b'<!DOCTYPE apns>' + LEFT, b'<!ENTITY item "unused">' + LEFT,
                      xml({'mcc':'?'}), xml({'type':'mms'}), b' ' * (tool.LIMIT + 1)):
            with self.subTest(length=len(value)), self.assertRaises((ValueError, ET.ParseError)):
                tool.catalogue(value)

    def test_duplicate_catalogues(self):
        with self.assertRaises(ValueError):
            table(LEFT, LEFT)

    def test_profile_shape_and_roundtrip(self):
        for base in (BASE, {k:v for k,v in BASE.items() if k != 'ussi_by_plmn'}):
            original = encode(base)
            payload, _ = tool.enrich(original, LEFT, RIGHT)
            decoded = json.loads(payload)
            self.assertEqual(decoded.pop(tool.FIELD), table())
            self.assertEqual(encode(decoded), original)
            self.assertEqual(payload, tool.enrich(original, RIGHT, LEFT)[0])
            with self.assertRaises(ValueError):
                tool.enrich(payload, LEFT, RIGHT)

    def test_profile_rejections(self):
        for base in (b'[]', b'{}', b'{"a":1,"a":2}', b'{"a":NaN}', b'{"a":Infinity}',
                     encode(BASE | {'unexpected':SECRET}), encode(BASE | {'voice_by_plmn':None}),
                     encode(BASE | {'codec':{}}), b'{' + b'"mno_by_plmn":{},' + encode(BASE)[1:]):
            with self.assertRaises(ValueError):
                tool.enrich(base, LEFT, RIGHT)

    def test_output_bound(self):
        seed = encode(BASE | {'codec':''})
        full = encode(BASE | {'codec':'x' * (tool.LIMIT - len(seed))})
        self.assertEqual(len(full), tool.LIMIT)
        with self.assertRaises(ValueError):
            tool.enrich(full, LEFT, RIGHT)


class Selections(unittest.TestCase):
    def test_explicit_and_independently_corroborated(self):
        current = xml({'apn':SECOND, 'user':SECRET})
        self.assertEqual(table(CONFLICT, current), {HOME:None})
        index, report = tool.build_index(CONFLICT, current, previous=PREVIOUS, selection=PICK)
        self.assertEqual(index, {HOME:['ipv4v6', FIRST]})
        self.assertEqual(report['resolved_by_owner'], 1)
        self.assertEqual(report['owner_differs_from_current'], 1)
        self.assertNotIn(SECRET.encode(), encode(index) + encode(report))

    def test_auth_may_corroborate_only_name(self):
        old = xml({'user':SECRET}, label='old')
        self.assertEqual(table(CONFLICT, previous=old, selection=PICK), {HOME:['ipv4v6', FIRST]})
        with self.assertRaises(ValueError):
            table(xml({'user':SECRET}, {'apn':SECOND}), previous=old, selection=PICK)

    def test_missing_pair_member(self):
        for kwargs in (dict(selection=PICK), dict(previous=PREVIOUS)):
            with self.assertRaises(ValueError):
                table(CONFLICT, **kwargs)

    def test_ambiguous_intersection_or_wrong_protocol(self):
        for previous in (xml({'apn':SECOND}), xml({'protocol':'ip'}),
                         xml({}, {'apn':SECOND}, label='c'), CONFLICT, RIGHT):
            with self.assertRaises(ValueError):
                table(CONFLICT, previous=previous, selection=PICK)

    def test_invalid_choices_never_enter_table(self):
        for decision in ({}, {ALT:['ip', FIRST]}, {HOME:['other', FIRST]},
                         {HOME:['ip', FIRST, SECRET]}, {HOME:['ip', '']},
                         {HOME:['ipv4v6', SECOND]}, {HOME:None}, {HOME+'x':['ip', FIRST]}):
            with self.assertRaises(ValueError):
                table(CONFLICT, previous=PREVIOUS, selection=encode(decision))
        with self.assertRaises(ValueError):
            table(CONFLICT, previous=PREVIOUS, selection=PICK[:-1] + b',' + PICK[1:])

    def test_duplicate_preference_does_not_inflate_counts(self):
        rows, stats = tool.build_index(LEFT, RIGHT, selection=PICK, previous=PREVIOUS)
        self.assertEqual(rows, table())
        self.assertEqual((stats['automatic'], stats['resolved_by_owner'], stats['selected']), (1, 0, 1))

    def test_no_override_of_clear_choice(self):
        with self.assertRaises(ValueError):
            table(selection=encode({HOME:['ip', FIRST]}), previous=PREVIOUS)


class Command(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(dir=HERE)))
        self.paths = [self.root / name for name in ('base', 'providers', 'current', 'output')]
        self.base, self.providers, self.current, self.output = self.paths
        for path, data in zip(self.paths, (encode(BASE), CONFLICT, RIGHT)):
            path.write_bytes(data)
        self.selection = self.root / 'selection'
        self.selection.write_bytes(PICK)
        self.previous = self.root / 'previous'
        self.previous.write_bytes(PREVIOUS)

    def cli(self, *extra, code=0):
        result = subprocess.run([sys.executable, '-IB', SCRIPT, *self.paths, *extra], cwd=self.root,
                                capture_output=True, timeout=15, env={'TMPDIR':str(self.root), 'LC_ALL':'C'})
        self.assertEqual(result.returncode, code)
        for hidden in (HOME, FIRST, SECOND, SECRET, str(self.root)):
            if hidden == HOME and code == 0:
                continue  # SHA hex digits are opaque. The JSON keys are checked below.
            self.assertNotIn(hidden.encode(), result.stdout + result.stderr)
        if code:
            self.assertFalse(result.stdout)
            self.assertNotIn(b'Traceback', result.stderr)
            return
        self.assertFalse(result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report.pop('output_sha256'), sha256(self.output.read_bytes()).hexdigest())
        self.assertTrue(all(type(v) is int for v in report.values()))
        return report

    def test_explicit_and_automatic(self):
        self.assertEqual(self.cli()['blocked'], 1)
        self.assertEqual(self.output.stat().st_mode & 0o077, 0)
        self.output.unlink()
        self.assertEqual(self.cli('--selection', self.selection, '--previous', self.previous)['selected'], 1)

    def test_partial_options_and_corrupt_input(self):
        self.cli('--selection', self.selection, code=2)
        self.cli('--previous', self.previous, code=2)
        self.providers.write_bytes(SECRET.encode())
        self.cli(code=2)
        self.assertFalse(self.output.exists())

    def test_existing_file_and_dangling_link(self):
        self.output.write_bytes(b'old')
        self.cli(code=2)
        self.assertEqual(self.output.read_bytes(), b'old')
        self.output.unlink()
        self.output.symlink_to(self.root / 'missing')
        self.cli(code=2)
        self.assertTrue(self.output.is_symlink())
        self.assertFalse((self.root / 'missing').exists())

    def test_no_following_input_link(self):
        self.current.unlink()
        self.current.symlink_to(self.previous)
        self.cli(code=2)
        self.assertFalse(self.output.exists())

    def test_failed_publication_leaves_no_partial_file(self):
        before = sorted(self.root.iterdir())
        for fn in ('link', 'fsync'):
            with patch.object(os, fn, side_effect=OSError), self.assertRaises(OSError):
                tool.publish_new(self.output, b'test')
            self.assertEqual(before, sorted(self.root.iterdir()))

    def test_concurrent_file_never_replaced(self):
        self.output.write_bytes(b'other')
        with self.assertRaises(FileExistsError):
            tool.publish_new(self.output, b'test')
        self.assertEqual(self.output.read_bytes(), b'other')

    def test_discard_build_preserves_all_input_bytes(self):
        before = {p:p.read_bytes() for p in self.root.iterdir()}
        self.cli('--selection', self.selection, '--previous', self.previous)
        self.output.unlink()
        self.assertEqual(before, {p:p.read_bytes() for p in self.root.iterdir()})


if __name__ == '__main__':
    unittest.main(verbosity=2)
