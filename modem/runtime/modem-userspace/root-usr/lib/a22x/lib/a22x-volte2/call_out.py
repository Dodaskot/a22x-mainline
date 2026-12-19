"""IMS call control and modem media setup for the SM-A226B."""
import json
import os
import re
import socket
import sys
import time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ims import command, last_seq, pani, pani_header, S, PORT, LANE
HERE = os.path.dirname(os.path.abspath(__file__))
with open(HERE + '/media-stock.json') as _media_file:
    M = json.load(_media_file)
RTP = 1234                                      # our RTP port (RTCP + 1), as stock
# The modem's media session of the call: 00 for SIM1, 08 for SIM2 (stock incoming SIM2 VoLTE trace: 1601-1605 bodies
# start with 08, 1603 is 01080301 / 02080301). The first byte of 1601/1602/1604/1605 and the second of 1603.
SID = '08' if LANE else '00'

def sid(data):
    return SID + data[2:] if data[:2] == '00' else data

def v6(a): return socket.inet_pton(socket.AF_INET6, a).hex()

def modem(cmd, data_hex, typ=3, *, quick=False):
    """One IPC command to the modem; for SET commands its verdict (8001) is awaited and a refusal is printed."""
    n = last_seq(); command('raw %s%02x%s' % (cmd, typ, data_hex))
    if typ != 3 or not cmd.startswith('16'):
        time.sleep(0.05); return
    deadline = time.clock_gettime(time.CLOCK_BOOTTIME) + 1.5
    # These commands precede the provisional response on a terminating call.
    # A full 20 ms pause per acknowledgement can exceed the observed lifetime
    # of an incoming offer. Never publish before the real verdicts arrive.
    polls = 0
    while time.clock_gettime(time.CLOCK_BOOTTIME) < deadline:
        with open(S + 'sec') as records:
            entries = records.readlines()
        for l in entries:
            f = l.split()
            if (len(f) == 5 and int(f[0]) > n and f[2:4] == [PORT, '8001/2']
                    and len(f[4]) >= 10 and f[4].startswith(cmd + '03')):
                accepted = f[4][6:10] == '0080'
                print('modem %s %s' % ('accepted' if accepted else 'refused', cmd))
                return accepted
        polls += 1
        time.sleep(0.001 if quick and polls <= 16 else
                   0.004 if quick and polls <= 22 else 0.020)
    print('no verdict for', cmd)
    return False

def ims_state(registered):
    """What stock's IMS service tells the modem around a registration (capture-ready-5g-sim1)."""
    if not registered:
        modem('1609', '0100'); modem('160a', '02' + int(time.time() * 1000).to_bytes(6, 'little').hex() + '000000')
        modem('1612', '00'); modem('1611', '01', 5); modem('1619', '01ff04')
    else:
        modem('1619', '02ff04'); modem('1611', '02', 5)
        return modem('1608', '010300000600')

def call_list(number, state, incoming=False):
    """IPC 0206 SET: the IMS call as the modem's call list shows it (3 dialling, 4 alerting, 1 active); None: no call."""
    data = '00' if state is None else '01000100%02x%02x00%02x81' % (2 if incoming else 1, state, len(number)) + number.encode().hex()
    if incoming and state == 5:
        # 0206 has no 16xx verdict to await. After acceptance by the TX
        # queue, report the call immediately. command() serializes the next TX.
        command('raw 020603' + data)
        return
    modem('0206', data)

def audio_codec(body):
    """Return a supported AMR mapping from an SDP audio offer or answer."""
    media = re.search(r'^m=audio [0-9]+ RTP/AVP ([^\r\n]+)', body, re.M | re.I)
    if not media:
        raise ValueError('unsupported audio transport')
    pts = [s for s in media.group(1).split() if s.isascii() and s.isdigit() and len(s) <= 3 and int(s) <= 127]
    maps = dict(re.findall(r'^a=rtpmap:(\d+) (\S+)', body, re.M | re.I))
    for pt in pts:
        if re.fullmatch(r'AMR-WB/16000(?:/1)?|AMR/8000(?:/1)?', maps.get(pt, ''), re.I):
            return pts, maps, pt
    raise ValueError('unsupported audio codec')

def negotiated(body, incoming=False):
    """Codec, payload types and mode set of the SDP answer → the modem's 1602 (codec), 1604 (DTMF), 1605 (RTCP)."""
    pts, maps, pt = audio_codec(body)
    fmtp = dict(re.findall(r'^a=fmtp:(\d+) ([^\r\n]+)', body, re.M))
    wb = maps[pt].upper().startswith('AMR-WB'); rate = 16000 if wb else 8000
    ms = re.search(r'mode-set=([\d,]+)', fmtp.get(pt, ''))
    if ms and not re.fullmatch(r'[0-8](?:,[0-8])*' if wb else r'[0-7](?:,[0-7])*', ms.group(1)):
        raise ValueError('unsupported AMR mode')
    mask = sum(1 << int(x) for x in set(ms.group(1).split(','))) if ms else (0x1ff if wb else 0xff)
    c = bytearray.fromhex(M['codec'] if wb else M['codec_nb']); c[6] = c[28] = int(pt); c[26:28] = mask.to_bytes(2, 'little')
    ev = next((p for p in pts if maps.get(p, '').lower() == 'telephone-event/%d' % rate), None)
    d = bytes([0, int(ev), 0]) + rate.to_bytes(2, 'little') + bytes([int(ev)]) if ev else bytes.fromhex(M['dtmf'])
    r = bytearray.fromhex(M['rtcp']); at = r.index(bytes.fromhex('91050000db010000'))
    if incoming: r = bytearray.fromhex(M['rtcp_mt'])
    for k, name in ((0, 'RS'), (4, 'RR')):
        b = re.search(r'^b=%s:(\d+)' % name, body, re.M)
        if b and len(b.group(1)) <= 10 and int(b.group(1)) <= 0xffffffff:
            r[at + k:at + k + 4] = int(b.group(1)).to_bytes(4, 'little')
    print('speech codec:', 'AMR-WB' if wb else 'AMR')
    return c.hex(), d.hex(), r.hex()

def channel_profile(home):
    """Construct the three commands together. The modem uses a little-endian MNO."""
    # The stock translator returns UNDEFINED for absent carrier entries. Never
    # substitute the serving PLMN in roaming or select an unrelated carrier.
    code = M['mno_by_plmn'].get(home, 0)
    if type(code) is not int or not 0 <= code <= 65535:
        raise ValueError('invalid carrier media code')
    mno = code.to_bytes(2, 'little').hex()
    def body(name, prefix_bytes):
        template = M[name]
        if not re.fullmatch(r'[0-9a-f]{%d}<mno>' % (2 * prefix_bytes), template):
            raise ValueError('invalid channel template')
        return template.removesuffix('<mno>') + mno
    return body('media_reset', 45), body('media_tail', 1), body('media_end', 45)


# The IMS service controls one media channel. Its existing media_stop() API
# does not take a SIM argument. Retain only the address-free delete command.
_default_end = channel_profile(None)[2]
_channel_end = _default_end


class MediaRefused(RuntimeError):
    pass


def incoming_prepare(ims, *, strict=False):
    # Stock provides the local IMS PDN before declaring call activity, then
    # again with the negotiated media parameters when the call is answered.
    for cmd, data in [('1606', M['call_info'].replace('<local>', v6(ims.me))), ('1612', '01')]:
        verdict = modem(cmd, data, quick=True)
        if verdict is False or (strict and verdict is not True):
            raise MediaRefused(cmd)


def media_start(ims, remote, rport, body=None, incoming=False, *, strict=False):
    global _channel_end
    c, d, r = negotiated(body, incoming) if body else (M['codec'], M['dtmf'], M['rtcp'])
    local_hex, remote_hex = v6(ims.me), v6(remote)
    if not 1 <= rport <= 65534:
        raise ValueError('invalid audio port')
    reset, tail, _channel_end = channel_profile(ims.home_plmn)
    def apply(cmd, data):
        verdict = modem(cmd, data)
        if (strict and verdict is not True) or (incoming and verdict is False):
            raise MediaRefused(cmd)
    apply('1606', M['call_info'].replace('<local>', local_hex))
    apply('1601', sid(reset))
    p = lambda n: n.to_bytes(2, 'little').hex()
    apply('1601', sid('0003' + p(RTP + 1) + p(rport + 1) + p(RTP) + p(rport) + '02' + remote_hex + '02' + local_hex + tail))
    apply('1602', sid(c))
    apply('1604', sid(d))
    apply('1605', sid(r))
    apply('1603', '01' + SID + '0301')
    print('media on')

def media_stop(*, strict=False):
    global _channel_end
    verdicts = []
    for cmd, data in [('1603', '02' + SID + '0301'), ('1601', sid(_channel_end)), ('1612', '00')]:
        try:
            verdicts.append(modem(cmd, data))
        except (RuntimeError, ValueError, OSError):
            if not strict:
                raise
            verdicts.append(False)
    _channel_end = _default_end
    if strict and not all(item is True for item in verdicts):
        raise MediaRefused('stop')

def sdp_remote(text):
    body = text.split('\r\n\r\n', 1)[1] if '\r\n\r\n' in text else ''
    c = re.search(r'^c=IN IP6 (\S+)', body, re.M); m = re.search(r'^m=audio (\d+)', body, re.M)
    if not c or not m or len(m.group(1)) > 5 or not 1 <= int(m.group(1)) <= 65534:
        return None
    try:
        v6(c.group(1))
    except OSError:
        return None
    return c.group(1), int(m.group(1))
