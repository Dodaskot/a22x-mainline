#!/usr/bin/env python3
"""IMS registration of the A22x (VoLTE, step V2), as stock Android's IMS service does it:
REGISTER → 401 with an AKA challenge → the SIM answers it through the modem (IPC 0509) → IPsec (3GPP TS 33.203: ESP
transport, HMAC-SHA1-96, no encryption, which the P-CSCF offers) → REGISTER over the protected ports → 200 OK.
The kernel has no ESP, so the four security associations are done here on raw sockets.
Prints status lines only: SIP messages carry the subscriber's identities."""
import base64, hashlib, hmac, os, random, re, select, socket, struct, subprocess, sys, time
S = '/sys/kernel/debug/a22x_sms/'
HERE = os.path.dirname(os.path.abspath(__file__))

# -- modem
def command(text):
    for _ in range(50):
        try:
            open(S + 'calls', 'w').write(text); return
        except OSError:
            time.sleep(0.1)
    raise RuntimeError('modem busy')

def last_seq():
    return max([int(l.split()[0]) for l in open(S + 'sec')] or [0])

def request(cmd_hex, prefix, timeout=8):
    n = last_seq(); command('raw ' + cmd_hex); t = time.time()
    while time.time() - t < timeout:
        for l in open(S + 'sec'):
            f = l.split()
            if int(f[0]) > n and f[3].startswith(prefix):
                return bytes.fromhex(f[4]) if len(f) > 4 else b''
        time.sleep(0.1)
    raise RuntimeError('no answer to ' + prefix)

def imsi():
    d = request(open(HERE + '/rsim-imsi.hex').read().strip(), '0505')
    assert d[0] == 0x90 and d[2] == 9, 'IMSI read failed'
    return ''.join('%x%x' % (b & 15, b >> 4) for b in d[3:12])[3:].rstrip('f')

def aka(rand, autn):
    """IPC_SEC_IMS_AUTH (0509), as stock: 02 10 RAND 10 AUTN → 02 00 len RES 10 CK 10 IK."""
    d = request('050902' + (b'\x02\x10' + rand + b'\x10' + autn).hex(), '0509')
    if len(d) < 3 or d[1] != 0:
        raise RuntimeError('SIM refused the challenge: %s' % d[:4].hex())
    n = d[2]; res = d[3:3 + n]; o = 3 + n
    assert d[o] == 16 and d[o + 17] == 16, 'unexpected AKA answer layout'
    return res, d[o + 1:o + 17], d[o + 18:o + 34]

# -- IPsec ESP (transport, HMAC-SHA1-96, null encryption) over raw IPv6 sockets
def csum(data):
    if len(data) % 2: data += b'\0'
    s = sum(struct.unpack('!%dH' % (len(data) // 2), data))
    while s >> 16: s = (s & 0xffff) + (s >> 16)
    return (~s) & 0xffff

def udp(src, dst, sport, dport, payload):
    ln = 8 + len(payload)
    pseudo = socket.inet_pton(socket.AF_INET6, src) + socket.inet_pton(socket.AF_INET6, dst) + struct.pack('!I3xB', ln, 17)
    c = csum(pseudo + struct.pack('!HHHH', sport, dport, ln, 0) + payload) or 0xffff
    return struct.pack('!HHHH', sport, dport, ln, c) + payload

class Esp:
    def __init__(self, me, peer, ik):
        self.me, self.peer, self.key = me, peer, ik + b'\0' * 4      # IK_ESP = IK || 32 zero bits (TS 33.203)
        self.seq = {}
        self.out = socket.socket(socket.AF_INET6, socket.SOCK_RAW, 50)
        self.out.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, b'a22x1'); self.out.bind((me, 0))

    def send(self, spi, sport, dport, payload):
        inner = udp(self.me, self.peer, sport, dport, payload)
        pad = (-(len(inner) + 2)) % 4
        self.seq[spi] = self.seq.get(spi, 0) + 1
        body = struct.pack('!II', spi, self.seq[spi]) + inner + bytes(range(1, pad + 1)) + bytes([pad, 17])
        self.out.sendto(body + hmac.new(self.key, body, hashlib.sha1).digest()[:12], (self.peer, 0))

    def recv(self, spis, timeout):
        t = time.time()
        while time.time() - t < timeout:
            r, _, _ = select.select([self.out], [], [], 0.5)
            if not r: continue
            pkt, src = self.out.recvfrom(65535)
            if len(pkt) < 8 + 12 + 10: continue
            spi = struct.unpack('!I', pkt[:4])[0]
            if spi not in spis: continue
            body, icv = pkt[:-12], pkt[-12:]
            if not hmac.compare_digest(hmac.new(self.key, body, hashlib.sha1).digest()[:12], icv):
                print('ESP: bad integrity check'); continue
            pad, nh = body[-2], body[-1]
            inner = body[8:-2 - pad]
            if nh == 17: return spi, inner[8:].decode(errors='replace')

# -- SIP
def addresses():
    ll, p1, p2 = open('/sys/class/net/a22x1/ifalias').read().split()
    out = subprocess.run(['ip', '-6', '-o', 'addr', 'show', 'dev', 'a22x1', 'scope', 'global'], capture_output=True, text=True).stdout
    return re.search(r'inet6 ([0-9a-f:]+)/', out).group(1), p1

def header(text, name):
    m = re.search(r'^%s:\s*(.*)$' % name, text, re.M | re.I)
    return m.group(1).strip() if m else ''

def main():
    me, pcscf = addresses(); i = imsi()
    dom = 'ims.mnc%03d.mcc%s.3gppnetwork.org' % (int(i[3:5]), i[:3])
    impi, impu = '%s@%s' % (i, dom), 'sip:%s@%s' % (i, dom)
    pc, ps = 5061, 5062                                             # our protected client and server ports
    spi_c, spi_s = random.randint(0x10000, 2**31), random.randint(0x10000, 2**31)
    call, tag = '%x@a22x' % random.getrandbits(64), '%x' % random.getrandbits(32)
    client = 'ipsec-3gpp;alg=hmac-sha-1-96;ealg=null;spi-c=%d;spi-s=%d;port-c=%d;port-s=%d' % (spi_c, spi_s, pc, ps)

    def register(cseq, port, auth, extra):
        return ('REGISTER sip:%s SIP/2.0\r\n' % dom +
                'Via: SIP/2.0/UDP [%s]:%d;branch=z9hG4bK%x;rport\r\n' % (me, port, random.getrandbits(48)) +
                'Max-Forwards: 70\r\nFrom: <%s>;tag=%s\r\nTo: <%s>\r\nCall-ID: %s\r\nCSeq: %d REGISTER\r\n' % (impu, tag, impu, call, cseq) +
                'Contact: <sip:%s@[%s]:%d>;+g.3gpp.icsi-ref="urn%%3Aurn-7%%3A3gpp-service.ims.icsi.mmtel";+g.3gpp.smsip\r\n' % (i, me, ps) +
                'Expires: %d\r\n' % (0 if '--deregister' in sys.argv and cseq > 1 else 600000) +
                'Supported: path,gruu,sec-agree\r\nRequire: sec-agree\r\nProxy-Require: sec-agree\r\n' +
                extra + 'Authorization: %s\r\nUser-Agent: A22x Debian\r\n' % auth +
                'Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,MESSAGE,OPTIONS,NOTIFY,REFER\r\nContent-Length: 0\r\n\r\n')

    s = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM); s.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, b'a22x1')
    s.bind((me, 5060)); s.settimeout(4)
    first = register(1, 5060, 'Digest username="%s",realm="%s",uri="sip:%s",nonce="",response=""' % (impi, dom, dom),
                     'Security-Client: %s\r\n' % client)
    for _ in range(3):
        s.sendto(first.encode(), (pcscf, 5060))
        try:
            text = s.recvfrom(65535)[0].decode(errors='replace'); break
        except socket.timeout:
            pass
    else:
        sys.exit('no answer from the P-CSCF')
    print('1:', text.split('\r\n')[0][:40])
    www, server = header(text, 'WWW-Authenticate'), header(text, 'Security-Server')
    realm = re.search(r'realm="([^"]+)"', www).group(1); nonce = re.search(r'nonce="([^"]+)"', www).group(1)
    raw = base64.b64decode(nonce)
    res, ck, ik = aka(raw[:16], raw[16:32])
    print('SIM answered the challenge (RES %d bytes)' % len(res))
    sv = dict(kv.split('=') for kv in server.split(';')[1:] if '=' in kv)
    p_spi_c, p_spi_s, p_pc, p_ps = int(sv['spi-c']), int(sv['spi-s']), int(sv['port-c']), int(sv['port-s'])
    esp = Esp(me, pcscf, ik)
    uri = 'sip:%s' % dom; cnonce = '%x' % random.getrandbits(64)
    ha1 = hashlib.md5(('%s:%s:' % (impi, realm)).encode() + res).hexdigest()
    ha2 = hashlib.md5(('REGISTER:%s' % uri).encode()).hexdigest()
    resp = hashlib.md5(('%s:%s:00000001:%s:auth:%s' % (ha1, nonce, cnonce, ha2)).encode()).hexdigest()
    auth = ('Digest username="%s",realm="%s",nonce="%s",uri="%s",response="%s",algorithm=AKAv1-MD5,qop=auth,nc=00000001,cnonce="%s"'
            % (impi, realm, nonce, uri, resp, cnonce))
    second = register(2, pc, auth, 'Security-Client: %s\r\nSecurity-Verify: %s\r\n' % (client, server))
    # requests from our client port go to the P-CSCF's server port with its server SPI; its answers come back
    # to our client port under our client SPI
    for _ in range(3):
        esp.send(p_spi_s, pc, p_ps, second.encode())
        got = esp.recv({spi_c, spi_s}, 5)
        if got:
            print('2:', got[1].split('\r\n')[0][:40])
            if ' 200 ' in got[1].split('\r\n')[0]:
                m = re.search(r'expires=(\d+)', got[1], re.I) or re.search(r'^Expires:\s*(\d+)', got[1], re.M | re.I)
                print('deregistered' if '--deregister' in sys.argv else 'registered', '; expires', m.group(1) if m else '?')
            return
    print('2: no answer over IPsec')

main()
