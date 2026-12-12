"""Verify local build invariants without running a disassembler or accessing a handset."""
from hashlib import sha256
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import assemble
from carrier_codes import by_network, QUALIFIERS
from make_profile import build, write_new
from media import media


class OfflineBuild(unittest.TestCase):
    def setUp(self):
        self.temp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.profile = json.dumps(media(), sort_keys=True).encode()

    def test_unsupported_input_never_invokes_extractor(self):
        apk = self.temp / 'fake.apk'
        apk.write_bytes(b'wrong input')
        with patch('make_profile.extract') as extractor:
            with self.assertRaises(ValueError):
                build(apk)
            extractor.assert_not_called()

    def test_missing_input(self):
        with self.assertRaises(FileNotFoundError):
            build(self.temp / 'missing')

    def test_write_once(self):
        dest = self.temp / 'file'
        write_new(dest, b'first')
        with self.assertRaises(FileExistsError):
            write_new(dest, b'second')
        self.assertEqual(dest.read_bytes(), b'first')
        self.assertEqual(list(self.temp.iterdir()), [dest])

    def test_dangling_link(self):
        dest = self.temp / 'file'
        other = self.temp / 'missing'
        dest.symlink_to(other)
        with self.assertRaises(FileExistsError):
            write_new(dest, b'ignore')
        self.assertFalse(other.exists())
        self.assertTrue(dest.is_symlink())

    def test_existing_tree_unchanged(self):
        original = self.temp / 'a22x_ims.py'
        original.write_bytes(b'keep')
        with self.assertRaises(FileExistsError):
            assemble.assemble(self.temp, self.profile)
        self.assertEqual(original.read_bytes(), b'keep')
        self.assertEqual(list(self.temp.iterdir()), [original])

    def test_no_partial_output(self):
        dest = self.temp / 'unfinished'
        def fail_on_manifest(path, data):
            if path.name == 'SHA256SUMS':
                raise OSError('fixture')
            write_new(path, data)
        with patch.object(assemble, 'write_new', side_effect=fail_on_manifest):
            with self.assertRaises(OSError):
                assemble.assemble(dest, self.profile)
        self.assertFalse(dest.exists())

    def test_rebuild_and_manifest(self):
        def files(directory):
            return {f.name: f.read_bytes() for f in directory.iterdir()}
        left, right = self.temp / 'a', self.temp / 'b'
        self.assertEqual(assemble.assemble(left, self.profile), assemble.assemble(right, self.profile))
        a, b = files(left), files(right)
        self.assertEqual(a, b)
        summary = a.pop('SHA256SUMS').decode().splitlines()
        self.assertEqual(set(a), {name + '.py' for name in assemble.MODULES} | {'media-stock.json'})
        self.assertEqual(summary, [sha256(a[name]).hexdigest() + '  ' + name for name in sorted(a)])

    def test_incomplete_profiles_cannot_supply_a_live_carrier(self):
        raw = media()
        self.assertNotIn('voice_by_plmn', raw)
        self.assertNotIn('mno_by_plmn', raw)
        self.assertIn('<local>', raw['call_info'])
        for key in ('media_reset', 'media_end', 'media_tail'):
            self.assertTrue(raw[key].endswith('<mno>'))

    def test_sizes_and_empty_media_key(self):
        raw = media()
        for name, length in [('codec', 58), ('codec_nb', 58), ('rtcp', 71), ('rtcp_mt', 71), ('dtmf', 6)]:
            data = bytes.fromhex(raw[name])
            self.assertEqual(len(data), length)
            if name in ('rtcp', 'rtcp_mt'):
                self.assertEqual(data[16:47], bytes(31))
        for name in ('media_reset', 'media_end'):
            self.assertEqual(len(bytes.fromhex(raw[name].removesuffix('<mno>'))), 45)


class CarrierSelection(unittest.TestCase):
    def setUp(self):
        self.row = dict.fromkeys(QUALIFIERS, '')
        self.row.update(mccmnc='00101', mnoname='Example')
        self.names = {'example': 1, 'other': 2}

    def choose(self, *rows):
        return by_network(rows, self.names)[0]

    def test_consistent_variants(self):
        variant = dict(self.row, spname='tag', mnoname='EXAMPLE@region')
        self.assertEqual(self.choose(self.row, variant), {'00101': 1})
        self.assertEqual(self.choose(variant, self.row), self.choose(self.row, variant))

    def test_unresolved_variants(self):
        for key in QUALIFIERS:
            other = dict(self.row, mnoname='Other', **{key: 'x'})
            self.assertEqual(self.choose(other), {})
            self.assertEqual(self.choose(self.row, other), {})

    def test_keep_mnc_width(self):
        extra = dict(self.row, mccmnc='001010', mnoname='Other')
        self.assertEqual(self.choose(self.row, extra), {'00101': 1, '001010': 2})

    def test_missing_operator(self):
        self.assertEqual(self.choose(dict(self.row, mnoname='Absent')), {})

    def test_reject_invalid_home(self):
        for value in ('00101f', '0010', '0010100', ' 00101', '00x01'):
            with self.assertRaises(ValueError):
                self.choose(dict(self.row, mccmnc=value))
