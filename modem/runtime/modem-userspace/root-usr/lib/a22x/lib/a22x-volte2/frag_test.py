import os, random, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ims import Ims, header, status
t = open('/run/a22x-volte-invite.txt', newline='').read(); h, _, b = t.partition('\r\n\r\n')
L = h.split('\r\n'); via = [l for l in L if l.lower().startswith(('via:', 'v:'))]; rr = [l for l in L if l.lower().startswith('record-route')]
print('invite', len(t), 'body', len(b), 'via', len(via), sum(map(len, via)), 'record-route', len(rr), sum(map(len, rr)), 'top via', via[0].split()[1].split('/')[2] if via else '?')
ims = Ims(); ims.register()
def options(pad):
    return ('OPTIONS sip:%s SIP/2.0\r\nVia: SIP/2.0/UDP [%s]:%d;branch=z9hG4bK%x;rport\r\nMax-Forwards: 70\r\n' % (ims.dom, ims.me, ims.pc, random.getrandbits(48)) +
            'From: <%s>;tag=%x\r\nTo: <sip:%s>\r\nCall-ID: %x@a22x\r\nCSeq: 1 OPTIONS\r\n' % (ims.impu, random.getrandbits(32), ims.dom, random.getrandbits(64)) +
            'Security-Verify: %s\r\nProxy-Require: sec-agree\r\nRequire: sec-agree\r\n' % ims.server + ('X-Pad: %s\r\n' % ('a' * pad) if pad else '') + 'Content-Length: 0\r\n\r\n')
for pad in (0, 600, 1100, 1700):
    m = options(pad); ims.send(m); r = None; t0 = time.time()
    while time.time() - t0 < 4 and not r:
        x = ims.receive(1)
        if x and x.startswith('SIP/2.0'): r = x
    print('OPTIONS %d bytes:' % len(m), r.split('\r\n')[0][:40] if r else 'no answer')
print('deregistered' if ims.deregister() else 'NOT deregistered')
