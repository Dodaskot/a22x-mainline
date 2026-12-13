"""Synthetic tests for the optional serviceproviders.xml check in build_data.py."""
from hashlib import sha256
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
import xml.etree.ElementTree as ET


HERE = Path(__file__).resolve().parent
SCRIPT = HERE / 'build_data.py'
tool = SimpleNamespace(**runpy.run_path(str(SCRIPT)))
BASE = b'{"voice_by_plmn":{},"mno_by_plmn":{},"ussi_by_plmn":{}}'
A, B, C = '0' * 5, '0' * 6, '0' * 4 + '1'
FIRST, SECOND = 'alpha.invalid', 'beta.invalid'
EXPORT = {None: 'default', 'wap': 'default', 'internet': 'default,supl', 'mms': 'default,mms',
          'mms-internet-hipri': 'default,mms,supl,hipri',
          'mms-internet-hipri-fota': 'default,mms,supl,hipri,fota'}


def pair(home=A, name=FIRST, kind='default', **attrs):
    return dict(mcc=home[:3], mnc=home[3:], apn=name, type=kind, **attrs)


def android(*rows, revision='current'):
    root = ET.Element('apns', version=revision)
    for row in rows:
        ET.SubElement(root, 'apn', row)
    return ET.tostring(root, encoding='utf-8')


def catalogues(*entries):
    root = ET.Element('serviceproviders', format='2.0')
    country = ET.SubElement(root, 'country')
    rows = []
    for home, name, usage in entries:
        gsm = ET.SubElement(ET.SubElement(country, 'provider'), 'gsm')
        ET.SubElement(gsm, 'network-id', mcc=home[:3], mnc=home[3:])
        node = ET.SubElement(gsm, 'apn', value=name)
        if usage:
            ET.SubElement(node, 'usage', type=usage)
        rows.append(pair(home, name, EXPORT[usage]))
    return android(*rows, revision='provider'), ET.tostring(root, encoding='utf-8')


CURRENT = android(pair(C, SECOND))
LEFT, SERVICES = catalogues((A, FIRST, None))
PREVIOUS = android(pair(A, FIRST), revision='previous')
PICK = json.dumps({A: ['ipv4v6', FIRST]}).encode()


class Usage(unittest.TestCase):
    def build(self, provider=LEFT, current=CURRENT, services=SERVICES, **options):
        return tool.build_index(provider, current, provider_services=services, **options)

    def test_opt_in_and_null(self):
        old, before = tool.build_index(LEFT, CURRENT)
        direct, after = self.build(services=None)
        self.assertEqual((direct, after), (old, before))
        self.assertNotIn('provider_usage_withheld', after)
        new, stats = self.build()
        self.assertEqual(old[A], ['ipv4v6', FIRST])
        self.assertEqual(new, {A: None, C: old[C]})
        self.assertEqual((stats['provider_usage_withheld'], stats['selected'], stats['blocked']), (1, 1, 1))
        self.assertEqual(stats['inferred_automatic'], before['inferred_automatic'] - 1)

    def test_keep_current_data_and_internet(self):
        left, native = catalogues((A, FIRST, None), (B, SECOND, 'internet'))
        rows, stats = self.build(left, android(pair(A, FIRST)), native)
        self.assertEqual(rows, {A: ['ipv4v6', FIRST], B: ['ipv4v6', SECOND]})
        self.assertEqual((stats['automatic_both'], stats['automatic_providers']), (1, 1))

    def test_roles(self):
        for usage in EXPORT:
            with self.subTest(role=usage):
                left, native = catalogues((A, FIRST, usage))
                rows, _ = self.build(left, services=native)
                self.assertEqual(rows[A], ['ipv4v6', FIRST] if 'internet' in (usage or '').split('-') else None)

    def test_mixed_use_can_confirm_same_name(self):
        left, native = catalogues((A, FIRST, 'internet'), (A, FIRST, 'mms'))
        self.assertEqual(self.build(left, services=native)[0][A], ['ipv4v6', FIRST])

    def test_requirements_missing_from_export(self):
        left, original = catalogues((A, FIRST, 'internet'))
        for before, after in (
                (b'<provider>', b'<provider primary="false">'),
                (b'<apn ', b'<gid1/><apn '),
                (b'</apn>', b'<authentication method="pap"/></apn>'),
                (b'<usage ', b'<plan type="postpaid"/><usage '),
                (b'<usage ', b'<plan type="prepaid"/><usage ')):
            self.assertIn(before, original)
            services = original.replace(before, after)
            self.assertIsNone(self.build(left, services=services)[0][A])
            self.assertEqual(self.build(left, android(pair(A, FIRST)), services)[0][A],
                             ['ipv4v6', FIRST])

    def test_both_plans_are_supported(self):
        row = (A, FIRST, 'internet')
        left, original = catalogues(row)
        services = original.replace(b'<usage ', b'<plan type="prepaid"/><plan type="postpaid"/><usage ')
        self.assertEqual(self.build(left, services=services)[0][A], ['ipv4v6', FIRST])
        left, original = catalogues(row, row)
        services = original.replace(b'<usage ', b'<plan type="prepaid"/><usage ', 1)
        root = ET.fromstring(services)
        ET.SubElement(root.findall('.//apn')[1], 'plan', type='postpaid')
        self.assertEqual(self.build(left, services=ET.tostring(root))[0][A], ['ipv4v6', FIRST])

    def test_restricted_variants_cannot_fill_in_a_missing_plan(self):
        for column in ('gid1', 'authentication', 'secondary'):
            row = (A, FIRST, 'internet')
            left, original = catalogues(row, row)
            root = ET.fromstring(original)
            a, b = root.findall('.//apn')
            ET.SubElement(a, 'plan', type='prepaid')
            ET.SubElement(b, 'plan', type='postpaid')
            if column == 'gid1':
                ET.SubElement(root.findall('.//gsm')[1], 'gid1')
            elif column == 'authentication':
                ET.SubElement(b, 'authentication', method='chap')
            else:
                root.findall('.//provider')[1].set('primary', 'false')
            self.assertIsNone(self.build(left, services=ET.tostring(root))[0][A])

    def test_do_not_join_plans_across_codes_or_names(self):
        for match in ((B, FIRST, 'internet'), (A, SECOND, 'internet')):
            left, original = catalogues((A, FIRST, 'internet'), match)
            root = ET.fromstring(original)
            first, second = root.findall('.//apn')
            ET.SubElement(first, 'plan', type='prepaid')
            ET.SubElement(second, 'plan', type='postpaid')
            self.assertIsNone(self.build(left, services=ET.tostring(root))[0][A])

    def test_invalid_qualifiers_are_refused(self):
        for bad in (SERVICES.replace(b'<provider>', b'<provider primary="other">'),
                    SERVICES.replace(b' />' + b'</gsm>', b'><plan type="other"/></apn></gsm>')):
            with self.assertRaises((ValueError, ET.ParseError)):
                self.build(services=bad)

    def test_filter_never_removes_an_alternative_to_break_a_tie(self):
        left, native = catalogues((A, FIRST, 'mms'), (A, SECOND, 'internet'))
        self.assertIsNone(self.build(left, services=native)[0][A])
        self.assertIsNone(self.build(current=android(pair(A, SECOND)))[0][A])
        self.assertIsNone(self.build(current=android(pair(A, FIRST, protocol='ipv6')))[0][A])

    def test_preserve_width_and_do_not_claim_secondary_home(self):
        left, native = catalogues((A, FIRST, 'internet'), (B, FIRST, None))
        native = native.replace(b'<apn ', b'<network-id mcc="000" mnc="000" /><apn ', 1)
        self.assertEqual(self.build(left, services=native)[0], {A: ['ipv4v6', FIRST], B: None, C: ['ipv4v6', SECOND]})

    def test_restrictions_remain_blocking(self):
        left, native = catalogues((A, FIRST, 'internet'))
        for key in ('mvno_type', 'auth', 'carrier_id', 'unknown_flag', 'network_type_bitmask'):
            changed = left.replace(b'<apn ', ('<apn ' + key + '="restricted" ').encode(), 1)
            self.assertIsNone(self.build(changed, services=native)[0][A])

    def test_preserve_only_already_allowed_local_decisions(self):
        rows, stats = self.build(previous=PREVIOUS, selection=PICK)
        self.assertEqual(rows[A], ['ipv4v6', FIRST])
        self.assertEqual(stats['resolved_by_owner'], 1)
        previous = android(pair(A, FIRST, protocol='ipv6'), revision='previous')
        change = json.dumps({A: ['ipv6', FIRST]}).encode()
        with self.assertRaises(ValueError):
            self.build(previous=previous, selection=change)
        with self.assertRaises(ValueError):
            self.build(previous=android(pair(A, SECOND)), selection=PICK)

    def test_order_and_duplicates(self):
        items = [(A, FIRST, None), (A, FIRST, None), (B, SECOND, 'internet')]
        left, native = catalogues(*items)
        flipped, other = catalogues(*reversed(items))
        self.assertEqual(self.build(left, services=other), self.build(flipped, services=native))
        short, _ = catalogues(*items[1:])
        with self.assertRaises(ValueError):
            self.build(short, services=native)

    def test_reject_mismatch(self):
        for changed in (LEFT.replace(b'alpha', b'beta'), LEFT.replace(b'default', b'default,mms'),
                        LEFT.replace(b'mnc="00"', b'mnc="000"'), LEFT.replace(b'<apn ', b'<apn user="label" ')):
            with self.assertRaises(ValueError):
                self.build(changed)
        for native in (SERVICES.replace(b'2.0', b'3.0'), SERVICES.replace(b'<apn ', b'<apn-bad '),
                       SERVICES.replace(b' />' + b'</gsm>', b'><usage type="other"/></apn></gsm>'),
                       b'<serviceproviders format="2.0"/>', b'<apns/>', b'', b'x'*(tool.LIMIT+1)):
            with self.assertRaises((ValueError, ET.ParseError)):
                self.build(services=native)

    def test_existing_dtd_without_external_reads(self):
        native = b'<!DOCTYPE serviceproviders SYSTEM "serviceproviders.2.dtd">\n' + SERVICES
        self.assertEqual(self.build(), self.build(services=native))
        with self.assertRaises(ValueError):
            self.build(services=native.replace(b'serviceproviders.2.dtd', b'unknown.dtd'))

    def test_cli_writes_new_output_and_rollback_preserves_inputs(self):
        with tempfile.TemporaryDirectory(dir=HERE) as name:
            folder = Path(name)
            sources = [folder / x for x in ('base', 'providers', 'current', 'native')]
            for path, data in zip(sources, (BASE, LEFT, CURRENT, SERVICES)):
                path.write_bytes(data)
            before = {p.name: p.read_bytes() for p in sources}
            output = folder / 'output'
            argv = [sys.executable, '-IBS', SCRIPT, *sources[:3], output, '--provider-services', sources[3]]
            p = subprocess.run(argv, capture_output=True, timeout=5)
            self.assertEqual((p.returncode, p.stderr), (0, b''))
            metadata = json.loads(p.stdout)
            self.assertEqual(metadata.pop('output_sha256'), sha256(output.read_bytes()).hexdigest())
            self.assertTrue(all(type(v) is int for v in metadata.values()))
            self.assertIsNone(json.loads(output.read_bytes())[tool.FIELD][A])
            self.assertEqual(subprocess.run(argv, capture_output=True, timeout=5).returncode, 2)
            output.unlink()
            self.assertEqual({p.name: p.read_bytes() for p in folder.iterdir()}, before)


if __name__ == '__main__':
    unittest.main()
