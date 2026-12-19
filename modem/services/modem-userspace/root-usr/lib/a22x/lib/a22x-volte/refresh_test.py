import os, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ims import Ims, status, header
ims = Ims(); ims.register(); print('registered'); time.sleep(20)
for n in (1, 2):
    try:
        r = ims.refresh(); print('refresh %d:' % n, r.split('\r\n')[0][:30], 'ports', ims.pc, ims.ps)
    except Exception as e:
        print('refresh %d failed:' % n, e); break
    time.sleep(15)
