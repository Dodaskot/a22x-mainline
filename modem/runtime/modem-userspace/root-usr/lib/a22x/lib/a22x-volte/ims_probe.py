#!/usr/bin/env python3
"""Step 1 of IMS registration on the A22x: read the IMSI through the modem, send the first REGISTER to the P-CSCF over
the IMS session (a22x1) and show what the network answers. Prints status lines and header names only (no identities)."""
import os, random, re, socket, subprocess, sys, time
S = '/sys/kernel/debug/a22x_sms/'
RSIM_IMSI = open('/usr/local/lib/a22x-volte/rsim-imsi.hex').read().strip()

def sec_reply(prefix, after, timeout=5):
    t = time.time()
    while time.time() - t < timeout:
        for l in open(S + 'sec'):
            f = l.split()
            if int(f[0]) > after and f[3].startswith(prefix):
                return bytes.fromhex(f[4]) if len(f) > 4 else b''
        time.sleep(0.1)

def last_seq():
    n = 0
    for l in open(S + 'sec'):
        n = max(n, int(l.split()[0]))
    return n

def command(text):
    for _ in range(50):
        try:
            open(S + 'calls', 'w').write(text); return
        except OSError:
            time.sleep(0.1)
    raise RuntimeError('modem busy')

def imsi():
    n = last_seq(); command('raw ' + RSIM_IMSI); d = sec_reply('0505', n)
    assert d and d[0] == 0x90 and d[2] == 9, 'IMSI read failed'
    return ''.join('%x%x' % (b & 15, b >> 4) for b in d[3:12])[3:].rstrip('f')

def addresses():
    ll, p1, p2 = open('/sys/class/net/a22x1/ifalias').read().split()
    out = subprocess.run(['ip', '-6', '-o', 'addr', 'show', 'dev', 'a22x1', 'scope', 'global'], capture_output=True, text=True).stdout
    return re.search(r'inet6 ([0-9a-f:]+)/', out).group(1), p1, p2

def main():
    me, pcscf, _ = addresses(); i = imsi()
    dom = 'ims.mnc%03d.mcc%s.3gppnetwork.org' % (int(i[3:5]), i[:3])
    impi = '%s@%s' % (i, dom); impu = 'sip:%s' % impi
    port = 5060; spi_c, spi_s = random.randint(10000, 2**31), random.randint(10000, 2**31)
    call, tag, branch = '%x@a22x' % random.getrandbits(64), '%x' % random.getrandbits(32), 'z9hG4bK%x' % random.getrandbits(48)
    msg = ('REGISTER sip:%s SIP/2.0\r\n' % dom +
           'Via: SIP/2.0/UDP [%s]:%d;branch=%s;rport\r\n' % (me, port, branch) +
           'Max-Forwards: 70\r\nFrom: <%s>;tag=%s\r\nTo: <%s>\r\nCall-ID: %s\r\nCSeq: 1 REGISTER\r\n' % (impu, tag, impu, call) +
           'Contact: <sip:%s@[%s]:%d>;+sip.instance="<urn:gsma:imei:00000000-000000-0>";+g.3gpp.icsi-ref="urn%%3Aurn-7%%3A3gpp-service.ims.icsi.mmtel";+g.3gpp.smsip\r\n' % (i, me, port) +
           'Expires: 600000\r\nSupported: path,gruu,sec-agree\r\nRequire: sec-agree\r\nProxy-Require: sec-agree\r\n' +
           'Security-Client: ipsec-3gpp;alg=hmac-sha-1-96;ealg=null;spi-c=%d;spi-s=%d;port-c=%d;port-s=%d\r\n' % (spi_c, spi_s, port + 1, port + 2) +
           'Authorization: Digest username="%s",realm="%s",uri="sip:%s",nonce="",response=""\r\n' % (impi, dom, dom) +
           'User-Agent: A22x Debian\r\nAllow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,MESSAGE,OPTIONS,NOTIFY,REFER\r\nContent-Length: 0\r\n\r\n')
    s = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM); s.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, b'a22x1')
    s.bind((me, port)); s.settimeout(4)
    for attempt in range(3):
        s.sendto(msg.encode(), (pcscf, 5060))
        try:
            data, src = s.recvfrom(65535); break
        except socket.timeout:
            print('no answer', attempt + 1)
    else:
        return
    text = data.decode(errors='replace'); head = text.split('\r\n')
    print('answer:', head[0])
    for h in head[1:]:
        if not h: break
        name = h.split(':', 1)[0]
        if name.lower() in ('www-authenticate', 'security-server'):
            v = h.split(':', 1)[1]
            print(' ', name + ':', re.sub(r'nonce="[^"]*"', 'nonce=<%d chars>' % len(re.search(r'nonce="([^"]*)"', v).group(1)) if 'nonce' in v else '', v)[:200])
        else:
            print(' ', name)

main()
