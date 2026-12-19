"""Pure SMS-SUBMIT vectors, TS 23.040 sections 9.2.2.2 and 9.2.3.12.1."""
import importlib.util
from pathlib import Path
import unittest

LIB = Path(__file__).resolve().parents[1] / 'root-usr/lib/a22x/lib/a22x-modem'
spec = importlib.util.spec_from_file_location('smscodec', LIB / 'a22x_sms.py')
sms = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sms)
N = '+12345'


def body(pdu):
    return pdu[4 + (pdu[2] + 1)//2:]


class Submit(unittest.TestCase):
    def test_existing_short_gsm_and_utf16(self):
        self.assertEqual(sms.encode(N, 'hi', 7), [bytes.fromhex('01 00 05 91 21 43 f5 00 00 02 e8 34')])
        self.assertEqual(sms.encode('123', 'Ж', 8), [bytes.fromhex('01 00 03 81 21 f3 00 08 02 04 16')])

    def test_unicode_never_splits_surrogates(self):
        for text in ['є'*66 + '😀' + 'щ'*3, '🦊'*71, '😀'*33+'🎨'+'😃'*69]:
            units = sms.encode(N, text, 255)
            restored = []
            for n,pdu in enumerate(units):
                tp = body(pdu)
                self.assertEqual(tp[0:2], b'\x00\x08')
                self.assertEqual(tp[2],len(tp)-3)
                self.assertLessEqual(tp[2],140)
                self.assertEqual(tp[3:9],bytes((5,0,3,255,len(units),n+1)))
                restored.append(tp[9:].decode('utf-16-be'))
            self.assertEqual(''.join(restored),text)

    def test_gsm_escape_boundary(self):
        text = 'a'*152+'€'+'^'*76
        parts = []
        for pdu in sms.encode(N,text,70):
            tp = body(pdu)
            self.assertEqual(tp[:2],b'\0\0')
            self.assertLessEqual(len(tp)-3,140)
            codes = sms.septets(tp[9:], tp[2]-7, 1)
            self.assertNotEqual(codes[-1], 0x1b)
            parts.append(sms.gsm(codes))
        self.assertEqual(''.join(parts),text)

    def test_validity_boundaries(self):
        for minutes,value in [(1,0),(5,0),(6,1),(719,143),(720,143),(721,144),(750,144),
                              (1440,167),(1441,168),(2880,168),(43200,196),(43201,197),
                              (50400,197),(50401,198),(635040,255)]:
            pdu, = sms.encode(N, 'hi', 9, validity=minutes)
            self.assertEqual(pdu[0],0x11)
            self.assertEqual(body(pdu),bytes((0,0,value,2,0xe8,0x34)))

    def test_full_relative_table(self):
        for encoded in range(256):
            if encoded < 144:
                minutes = (encoded+1)*5
            elif encoded < 168:
                minutes = 720+(encoded-143)*30
            elif encoded < 197:
                minutes = (encoded-166)*1440
            else:
                minutes = (encoded-192)*10080
            self.assertEqual(sms.relative_validity(minutes),encoded)

    def test_request_is_not_a_delivery_receipt(self):
        for report in (True,False):
            first = (0x20 if report else 0)
            a, = sms.encode(N,'hi',3,report=report)
            self.assertEqual(a[0],1|first)
            for x in sms.encode(N,'є'*200,3,validity=635040,report=report):
                self.assertEqual(x[0],0x51|first)
                self.assertEqual(body(x)[:3],bytes((0,8,255)))
                self.assertEqual(body(x)[3],len(body(x))-4)

    def test_bad_address_and_options(self):
        for number in ['++123','99+99','۱۱۲','1x2','', '1'*21]:
            with self.assertRaises(ValueError):sms.encode(number,'hi',1)
        for minutes in [-1,0,True,635041]:
            with self.assertRaises(ValueError):sms.encode(N,'hi',1,validity=minutes)
        with self.assertRaises(ValueError):sms.encode(N,'hi',1,report=1)

    def test_maximum_concatenation(self):
        self.assertEqual(len(sms.encode(N,'x'*(255*153),4)),255)
        for text in ['x'*(255*153+1),'Ж'*(255*67+1),'^'*(255*76+1),'🌙'*(255*33+1)]:
            with self.assertRaises(ValueError):sms.encode(N,text,4)


if __name__ == '__main__':
    unittest.main(verbosity=2)
