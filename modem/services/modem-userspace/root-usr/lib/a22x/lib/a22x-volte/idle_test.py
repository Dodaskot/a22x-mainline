import os, select, socket, struct, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ims import Ims, status, header
ims = Ims(); ims.register(); print('registered; P-CSCF ports c/s', ims.p_pc, ims.p_ps)
# watch everything that arrives (ESP with any SPI, ICMPv6) while idle
icmp = socket.socket(socket.AF_INET6, socket.SOCK_RAW, socket.IPPROTO_ICMPV6); icmp.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, b'a22x1')
t0 = time.time()
for wait in (40,):
    while time.time() - t0 < wait:
        r, _, _ = select.select([ims.esp.out, icmp], [], [], 0.5)
        for s in r:
            pkt, src = s.recvfrom(65535)
            if s is icmp:
                if pkt[0] not in (128, 129, 133, 134, 135, 136): print('%.0f s ICMPv6 type %d code %d' % (time.time() - t0, pkt[0], pkt[1]))
            else:
                spi = struct.unpack('!I', pkt[:4])[0]; print('%.0f s ESP spi %s len %d' % (time.time() - t0, 'ours' if spi in (ims.spi_c, ims.spi_s) else 'OTHER %d' % spi, len(pkt)))
    t = ims._register(ims.pc, ims.auth, 'Security-Verify: %s\r\n' % ims.server, 0)
    try:
        print('%.0f s re-REGISTER:' % (time.time() - t0), ims.request(t, timeout=4).split('\r\n')[0][:30])
    except Exception as e:
        print('%.0f s re-REGISTER failed:' % (time.time() - t0), e)
