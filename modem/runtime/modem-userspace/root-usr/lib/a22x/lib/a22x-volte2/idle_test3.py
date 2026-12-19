import os, subprocess, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ims import Ims
def c(): 
    st = lambda n: open('/sys/class/net/a22x1/statistics/' + n).read().strip()
    ch = [l for l in open('/sys/kernel/debug/a22x_sms/reports') if l.startswith('ims')][0].split('rx_by_ch=')[1].split(',')[2]
    return 'tx %s rx %s ch2 %s' % (st('tx_packets'), st('rx_packets'), ch)
ims = Ims(); ims.register(); print('registered', c())
for i in range(4):
    time.sleep(10); ims.send('\r\n\r\n')        # keep-alive over the security association
print('after 40 s with keep-alives', c())
print(subprocess.run(['ping', '-6', '-c', '2', '-W', '3', '-I', 'a22x1', ims.pcscf], capture_output=True, text=True).stdout.strip().splitlines()[-2])
print('after ping', c())
try:
    print('re-REGISTER:', ims.request(ims._register(ims.pc, ims.auth, 'Security-Verify: %s\r\n' % ims.server, 0), timeout=4).split('\r\n')[0][:30])
except Exception as e:
    print('re-REGISTER failed:', e)
print('end', c()); print(subprocess.run(['ip', '-6', 'route', 'get', ims.pcscf], capture_output=True, text=True).stdout.strip())
