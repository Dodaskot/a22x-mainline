"""GSM and Unicode SMS codecs for the A22x controller. No transport or storage."""
from string import digits

GSM = ('@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞ\x1bÆæßÉ !"#¤%&\'()*+,-./' + digits +
       ':;<=>?¡ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§'
       '¿abcdefghijklmnopqrstuvwxyzäöñüà')
EXT = {0x0a: '\f', 0x14: '^', 0x28: '{', 0x29: '}', 0x2f: '\\', 0x3c: '[', 0x3d: '~', 0x3e: ']', 0x40: '|', 0x65: '€'}

def septets(b, n, skip=0):
    bits = int.from_bytes(b, 'little') >> skip
    return [(bits >> (7 * i)) & 127 for i in range(n)]

def gsm(v):
    out, i = '', 0
    while i < len(v):
        if v[i] == 0x1b and i + 1 < len(v):
            i += 1
            out += EXT.get(v[i], '?')
        else:
            out += GSM[v[i]]
        i += 1
    return out

def number(digits, toa, b):
    if toa & 0x70 == 0x50:
        return gsm(septets(b, digits * 4 // 7))
    return ('+' if toa & 0x70 == 0x10 else '') + ''.join('%x' % (x & 15) + '%x' % (x >> 4) for x in b)[:digits]

def bcd(number):
    d = number.lstrip('+')
    if len(d) % 2:
        d += 'f'
    return bytes(int(d[i + 1] + d[i], 16) for i in range(0, len(d), 2))


def pack7(v, fill=0):
    n = 0
    for i, x in enumerate(v):
        n |= x << (7 * i + fill)
    return n.to_bytes((7 * len(v) + fill + 7) // 8, 'little')


def to7(text):
    """GSM 7-bit codes, or None when the text needs UCS-2."""
    back = {c: k for k, c in EXT.items()}
    out = []
    for c in text:
        if c in GSM and c != '\x1b':
            out.append(GSM.index(c))
        elif c in back:
            out += [0x1b, back[c]]
        else:
            return None
    return out


def relative_validity(minutes):
    """TP-VP per TS 23.040 9.2.3.12.1, rounded up to the next representable interval."""
    if type(minutes) is not int or not 1 <= minutes <= 635040:
        raise ValueError('invalid relative validity')
    if minutes <= 720:
        return (minutes - 1) // 5
    if minutes <= 1440:
        return 144 + (minutes - 721) // 30
    if minutes <= 43200:
        return 167 + (minutes - 1) // 1440
    return 193 + (minutes - 1) // 10080


def encode(number, text, ref, *, validity=None, report=False):
    """SMS-SUBMIT units without service centre. Keep the existing default wire format."""
    address = number.removeprefix('+')
    if not address.isascii() or not address.isdigit() or not 1 <= len(address) <= 20:
        raise ValueError('not a phone number')
    if type(report) is not bool or not text or len(text) > 255 * 153:
        raise ValueError('invalid SMS submission')
    vp = bytes([relative_validity(validity)]) if validity is not None else b''
    flags = 0x01 | (0x10 if vp else 0) | (0x20 if report else 0)
    da = bytes([len(address), 0x91 if number[0] == '+' else 0x81]) + bcd(number)
    v = to7(text)
    if v is not None:
        parts = [v] if len(v) <= 160 else []
        at = len(v) if parts else 0
        while at < len(v):
            n = 152 if len(v) > at + 153 and v[at + 152] == 0x1b else 153
            parts.append(v[at:at + n])
            at += n
    else:
        u = text.encode('utf-16-be')
        parts = [u] if len(u) <= 140 else []
        at = len(u) if parts else 0
        while at < len(u):
            end = min(at + 134, len(u))
            # A receiver may decode each part separately. Never leave a high
            # surrogate at the end of one part and the low one in the next.
            if 0xd8 <= u[end - 2] <= 0xdb:
                end -= 2
            parts.append(u[at:end])
            at = end
    if len(parts) > 255:
        raise ValueError('too many SMS parts')
    out = []
    for i, part in enumerate(parts):
        udh = bytes([5, 0, 3, ref & 255, len(parts), i + 1]) if len(parts) > 1 else b''
        if v is not None:
            ud, udl, dcs = udh + pack7(part, 1 if udh else 0), len(part) + (7 if udh else 0), 0
        else:
            ud, udl, dcs = udh + part, len(udh) + len(part), 8
        out.append(bytes([flags | (0x40 if udh else 0), 0]) + da + bytes([0, dcs]) + vp + bytes([udl]) + ud)
    return out


def decode(data):
    p = data[6:6 + data[5]]
    p = p[p[0] + 1:]                                  # skip the service centre
    udh, n, group = p[0] & 0x40, p[1], None
    if p[0] & 3 != 0:
        return dict(kind='status report or other', sender='', time='', part='', text='')
    sender = number(n, p[2], p[3:3 + (n + 1) // 2])
    i = 3 + (n + 1) // 2
    dcs, t, l = p[i + 1], p[i + 2:i + 9], p[i + 9]
    ud, part, head, ports = p[i + 10:], '', 0, []
    if udh:
        head = ud[0] + 1
        h, k = ud[1:head], 0
        # information elements one after another; concatenation with an 8-bit (00) or a 16-bit (08) reference
        while k + 2 <= len(h) and k + 2 + h[k + 1] <= len(h):
            iei, ie = h[k], h[k + 2:k + 2 + h[k + 1]]
            if iei == 0 and len(ie) == 3 and ie[1] and 1 <= ie[2] <= ie[1]:
                group = (ie[0], ie[1], ie[2])
            elif iei == 8 and len(ie) == 4 and ie[2] and 1 <= ie[3] <= ie[2]:
                group = (0x10000 | ie[0] << 8 | ie[1], ie[2], ie[3])     # kept apart from the 8-bit references
            elif iei in (4, 5):  # 8-bit and 16-bit application port addressing
                ports.append((iei, ie))
            k += 2 + h[k + 1]
        if group:
            part = '%d/%d (#%d)' % (group[2], group[1], group[0] & 0xffff)
    ts = ['%x%x' % (x & 15, x >> 4) for x in t[:6]]
    if dcs & 0xec == 8 or dcs & 0xf0 == 0xe0:
        text = ud[head:l].decode('utf-16-be', 'replace')
    elif dcs & 0xec == 4 or dcs & 0xf4 == 0xf4:
        text = '[%d bytes of binary data]' % (l - head)
    else:
        fill = (head * 8 + 6) // 7
        text = gsm(septets(ud, l)[fill:])
    # the time zone: quarters of an hour as two swapped BCD digits, the sign in bit 3 (3GPP TS 23.040)
    tz = ((t[6] & 7) * 10 + (t[6] >> 4)) * 15 * (-1 if t[6] & 8 else 1) if len(t) > 6 else None
    return dict(kind='SMS', sender=sender, time='20%s-%s-%s %s:%s:%s' % tuple(ts), part=part, text=text, group=group, tz=tz,
                part_format=(p[i], dcs, tuple(ports)))
