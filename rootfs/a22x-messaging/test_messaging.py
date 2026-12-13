"""Pure in-memory tests. No inbox, subscriber, network, messaging service or bus is required."""
from dataclasses import replace
from pathlib import Path
import sys
import unittest
from unittest.mock import patch
from urllib.parse import urlunsplit
import xml.etree.ElementTree as ET

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import a22x_sms as sms
import a22x_mms as mms


def frame(body, tags=b'', dcs=4, pid=0, septet_count=None):
    """Build an incoming unit with an arbitrary one-digit address and zeroed clock."""
    data = (bytes([len(tags)]) + tags if tags else b'') + body
    sender = bytes([1, 0x81, 0xf0])
    size = len(data) if septet_count is None else septet_count
    pdu = bytes([0, 0x44 if tags else 4]) + sender + bytes([pid, dcs]) + bytes(7) + bytes([size]) + data
    return bytes(5) + bytes([len(pdu)]) + pdu


def concat(n, wide=False):
    return bytes([8, 4, 0, 1, 2, n] if wide else [0, 3, 1, 2, n])


def ports(src=1):
    return bytes([5, 4]) + mms.WAP_PUSH.to_bytes(2, 'big') + src.to_bytes(2, 'big')


def push():
    # Minimal WSP dispatch header. A transport service must still decode the body.
    return bytes((1, 6, 1, 0xbe, 0x8c, 0x82, 0x98, 1, 0))


class Text(unittest.TestCase):
    def roundtrip(self, text):
        units = sms.encode(str(len(text) % 10), text, 7)
        parts = []
        for u in units:
            start = 4 + (u[2] + 1) // 2
            pid, dcs, length = u[start:start + 3]
            user_data = u[start + 3:]
            self.assertLessEqual(len(user_data), 140)
            head = user_data[0] + 1 if u[0] & 0x40 else 0
            raw = frame(user_data[head:], user_data[1:head], dcs, pid, length)
            decoded = sms.decode(raw)
            if len(units) > 1:
                self.assertEqual(decoded['group'], (7, len(units), len(parts) + 1))
            parts.append(decoded['text'])
        self.assertEqual(''.join(parts), text)
        return len(parts)

    def test_unicode_lengths(self):
        for size, count in ((70, 1), (71, 2), (134, 2), (135, 3)):
            self.assertEqual(self.roundtrip('Ї' * size), count)

    def test_gsm_lengths(self):
        self.assertEqual(self.roundtrip('x' * 160), 1)
        self.assertEqual(self.roundtrip('x' * 161), 2)

    def test_escape_pair_never_split(self):
        self.assertEqual(self.roundtrip('x' * 152 + '€' + 'x' * 8), 2)
        self.assertEqual(self.roundtrip('[]{}^' * 8), 1)

    def test_pid_dcs_and_ports_are_separate(self):
        def key(pid=0, dcs=4, src=1):
            unit = frame(b'xx', concat(1) + ports(src), dcs, pid)
            return sms.decode(unit)['part_format']
        self.assertEqual(len({key(), key(pid=1), key(dcs=8), key(src=2)}), 4)

    def test_header_order_does_not_change_group(self):
        a = sms.decode(frame(b'x', concat(1) + ports()))
        b = sms.decode(frame(b'y', ports() + concat(2)))
        self.assertEqual(a['group'][:2], b['group'][:2])
        self.assertEqual(a['part_format'], b['part_format'])

    def test_narrow_and_wide_references_never_mix(self):
        keys = {sms.decode(frame(b'x', concat(1, wide)))['group'][0] for wide in (False, True)}
        self.assertEqual(len(keys), 2)

    def test_extra_element_reduces_payload(self):
        for wide in (False, True):
            hdr = bytes([0x24, 1, 0]) + concat(1, wide)
            text = 'Є' * ((140 - 1 - len(hdr)) // 2)
            self.assertEqual(len(text), 65)
            self.assertEqual(sms.decode(frame(text.encode('utf-16-be'), hdr, dcs=8))['text'], text)

    def test_empty_recipient_rejected(self):
        with self.assertRaises(ValueError):
            sms.encode('', 'x', 0)


class Binary(unittest.TestCase):
    def test_room_includes_udh_length(self):
        for hdr, cap in ((ports(), 133), (ports() + concat(1), 128), (ports() + concat(1, True), 127)):
            self.assertEqual(1 + len(hdr) + cap, 140)
            self.assertEqual(mms.push_part(frame(bytes(cap), hdr)).content, bytes(cap))
            self.assertIsNone(mms.push_part(frame(bytes(cap + 1), hdr)))

    def test_truncation(self):
        full = frame(push(), ports())
        self.assertTrue(mms.is_mms_push(mms.push_part(full).content))
        for end in range(len(full)):
            self.assertIsNone(mms.push_part(full[:end]))

    def test_no_port_or_duplicate_port(self):
        for hdr in (b'', concat(1), ports() + ports(), ports()[:-1], ports() + concat(1) * 2):
            self.assertIsNone(mms.push_part(frame(push(), hdr)))

    def test_binary_only(self):
        for dcs in (0, 8, 0x24):
            self.assertIsNone(mms.push_part(frame(push(), ports(), dcs=dcs)))

    def test_dispatch_envelope(self):
        self.assertTrue(mms.is_mms_push(push()))
        self.assertFalse(mms.is_mms_push(push()[4:]))
        self.assertFalse(mms.is_mms_push(push()[:6]))

    @staticmethod
    def rows():
        return [(n, {}, mms.push_part(frame(data, ports() + concat(n))), n)
                for n, data in enumerate((push()[:2], push()[2:]), 1)]

    def test_reassemble_in_reverse(self):
        self.assertEqual(list(mms.messages(reversed(self.rows()))), [([1, 2], {}, push())])

    def test_duplicates(self):
        first, second = self.rows()
        duplicate = (3, {}, first[2], 3)
        files, _, body = next(mms.messages([second, duplicate, first]))
        self.assertCountEqual(files, [1, 2, 3])
        self.assertEqual(body, push())
        conflict = (3, {}, replace(first[2], content=b'other'), 3)
        self.assertEqual(list(mms.messages([first, second, conflict])), [])

    def test_missing_different_or_stale(self):
        first, second = self.rows()
        self.assertEqual(list(mms.messages([second])), [])
        other = (2, {}, replace(second[2], source_port=2), 2)
        delayed = (*second[:3], mms.MAX_GROUP_SPAN_NS + 2)
        for row in (other, delayed):
            self.assertEqual(list(mms.messages([first, row])), [])


class Profiles(unittest.TestCase):
    def setUp(self):
        self.home = str(0).zfill(5)
        self.tree = ET.Element('apns')
        self.enterContext(patch.object(mms, '_xml', side_effect=lambda name: self.tree if name else None))

    def insert(self, **args):
        attrs = dict(mcc=self.home[:3], mnc=self.home[3:], type='mms', apn=self.__class__.__name__.lower(),
                     mmsc=urlunsplit(('https', self.__class__.__name__ + '.invalid', '', '', '')))
        ET.SubElement(self.tree, 'apn', attrs | args)

    def select(self, roaming=False):
        return mms.select_profile(self.home, apns=True, roaming=roaming)

    def test_missing_profile(self):
        with self.assertRaisesRegex(mms.Unavailable, 'no_profile'):
            self.select()

    def test_explicit_role_required(self):
        for role in ('default', 'ims', '', '*'):
            self.insert(type=role)
        with self.assertRaisesRegex(mms.Unavailable, 'no_profile'):
            self.select()

    def test_exact_width_and_roaming(self):
        self.insert(mnc=self.home[3:] + str(0))
        self.insert(protocol='IP', roaming_protocol='IPV6')
        self.assertEqual(self.select().protocol, 'IP')
        self.assertEqual(self.select(roaming=True).protocol, 'IPV6')
        self.assertFalse(self.select().combined)

    def test_combined_marked(self):
        self.insert(type='default,mms')
        self.assertTrue(self.select().combined)

    def test_ambiguity_stops_selection(self):
        self.insert()
        self.insert(apn=self.__class__.__name__ + 'X')
        with self.assertRaisesRegex(mms.Unavailable, 'ambiguous_profile'):
            self.select()

    def test_unresolved_qualifier(self):
        self.insert(mvno_type='gid')
        with self.assertRaisesRegex(mms.Unavailable, 'unresolved_qualifier'):
            self.select()

    def test_missing_context_cannot_publish(self):
        self.insert()
        req = mms.Request(self.select(), False)
        link = mms.Context(req, 4, 'test', req.profile.apn, 5, 0, 'mms', False, False)
        for delta, reason in (({}, 'not_ready'), ({'confirmed': True}, 'not_ready'),
                              ({'slot': 1}, 'wrong_role'), ({'role': 'ims'}, 'wrong_role'),
                              ({'confirmed': True, 'isolated_routes': True}, 'no_address')):
            with self.assertRaisesRegex(mms.Unavailable, reason):
                replace(link, **delta).validate(req, 0, 'primary', 'voice')


if __name__ == '__main__':
    unittest.main()
