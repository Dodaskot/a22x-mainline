import os, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ims import Ims
ims = Ims(); ims.register(); print('registered'); time.sleep(25); print('deregistered' if ims.deregister() else 'NOT deregistered')
