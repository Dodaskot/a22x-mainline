"""AutomaticProfile oracle. Compile only the class, with inert owner and marker operations."""
import ast
from itertools import product
from pathlib import Path, PurePosixPath
import re
import stat
import struct
from types import SimpleNamespace as NS

REF = (Path(__file__).resolve().parents[3] /
       "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/lib/sim2_profile.py")
source = ast.parse(REF.read_text(encoding="utf-8"))
cls = next(n for n in source.body if isinstance(n, ast.ClassDef) and n.name == "AutomaticProfile")
# Stubbed os has no write, device, timer or bus operations. The two actual
# writers are never called. Only the original decision passes a synthetic body.
fake = NS(path=NS(lexists=lambda _: False), O_RDONLY=0, O_NOFOLLOW=0, O_NONBLOCK=0, O_CLOEXEC=0,
          open=lambda *_: 1, close=lambda fd: None,
          fstat=lambda fd: NS(st_uid=0, st_mode=stat.S_IFREG | 0o600, st_nlink=1))
env = dict(Records=None, HomeRead=None, ReadSettings=None, matched_home=None, Path=PurePosixPath,
           os=fake, re=re, stat=stat, struct=struct)
exec(compile(ast.Module(body=[cls], type_ignores=[]), str(REF), 'exec'), env)
Auto = env['AutomaticProfile']
SEC = 1_000_000_000
KEY = (SEC, 1, 3)


def fixture(cs=2, ps=2, ca=3, pa=3, ce=4, pe=5):
    event = NS(run_ns=SEC, card_event=3, boundary=1, cs_event=ce, ps_event=pe,
               sample=NS(status='READY', epoch=1, cs=cs, ps=ps, cs_act=ca, ps_act=pa))
    bus = object()
    line = NS(bus=bus, last=event, witness=lambda _: KEY, active_query=False, objects=True,
              generation=1000, note=lambda *_: None, refresh_mode=lambda: None)
    state = dict(d17q_reg1=1, d17d_lost=0, d17d_flags=0, d17d_run=SEC, d17e_run=SEC)
    p = NS(line=line, now=3*SEC, quiet=SEC, quiet_ns=SEC//2, wake=0, awake=lambda: True, flight=None,
           idle=lambda: True, port=lambda _: True, status=lambda: state,
           owner=NS(owns_bus_name=True, bus=bus, ims_registered=False),
           probe=NS(generation_of=lambda _: 1000, crosscheck=lambda _: event))
    p.clock = p.elapsed = lambda: p.now
    api = NS(APN_FILE='apn', SWITCH='switch', PROPS={0:{1:{'CurrentModes':NS(unpack=lambda:(8, 0))}}},
             MODEM=0, MM_MODEM=1)
    prof = Auto(p, api, True)
    prof.line, prof.card = line, KEY
    return prof, p, event


def registration():
    code = {None:0, 'ps':1, 'cs':2}
    for cs,ps,ca,pa,(ce,pe) in product((0,1,2,3,6), (0,1,2,3,6),
                                       (0,1,2,3,4,33,255), (0,1,2,3,4,33,255),
                                       ((4,5),(2,5),(4,2))):
        prof,p,event = fixture(cs,ps,ca,pa,ce,pe)
        now = code[prof.registered(event)]
        p.now += 20*SEC
        later = code[prof.registered(event)]
        valid = int(prof.valid(KEY))
        legacy = int(prof.valid(KEY, legacy=True))
        print('R',cs,ps,ca,pa,ce,pe,now,later,valid,legacy)


def guards():
    for mask, mode in product(range(-1,64), (0,1,2,8,30)):
        prof,p,event = fixture()
        p.status()['d17d_flags'] = mask
        prof.api.PROPS[0][1]['CurrentModes'].unpack = lambda: (mode,0)
        print('G',mask,mode,int(prof.valid(KEY,legacy=True)))
    for offset in (-100000001,-100000000,-99999999,0,99999999,100000000,100000001):
        prof,p,event = fixture()
        p.wake = offset
        print('C',offset,int(prof.valid(KEY)))
    for name in ('line','flight','bus','owner','awake','query','objects','idle','primary',
                 'port','generation','reg1','lost','witness','mms','run','apn','switch','ims','initial'):
        prof,p,event = fixture()
        if name == 'line': p.line = None
        if name == 'flight': p.flight = True
        if name == 'bus': p.owner.bus = None
        if name == 'owner': p.owner.owns_bus_name = False
        if name == 'awake': p.awake = lambda:False
        if name == 'query': p.line.active_query = True
        if name == 'objects': p.line.objects = False
        if name == 'idle': p.idle = lambda:False
        if name == 'primary': p.owner.imsi_seq = 1
        if name == 'port': p.port = lambda _:False
        if name == 'generation': p.line.generation = 1001
        if name == 'reg1': p.status()['d17q_reg1'] = 0
        if name == 'lost': p.status()['d17d_lost'] = 1
        if name == 'witness': p.probe.crosscheck = lambda _:None
        if name == 'mms': p.owner.mms = NS(request=True)
        if name == 'run': p.status()['d17d_run'] += 1
        if name == 'ims': p.owner.ims_registered = True
        if name == 'initial': p.owner.initial_pending = True
        fake.path.lexists = lambda path: name == path
        print('B',name,int(prof.valid(KEY)),int(prof.valid(KEY,legacy=True)))
    fake.path.lexists = lambda path:False


def restore():
    for phase, age, changed in product((3,4),range(10),range(5)):
        prof,p,event = fixture()
        first = NS(run=SEC,cards=((),(1,1,3,SEC,2)),ps=2,ps_event=5,source=SEC,control=1,
                   receipts=((),(1,phase,9 if phase == 3 else 0)),head=9+age)
        pair = [1,9,SEC,1]
        if changed: pair[changed-1]+=1
        fake.read = lambda fd,n:struct.pack('<4Q',*pair)
        req = NS(inspect=lambda:first,resolve=lambda *_:True)
        try:
            ok = int(prof.restore(req,first,KEY))
        except ValueError:
            ok = 0
        print('M',phase,age,changed,ok)


def decision():
    for granted, stale, kind, success in product(range(2), range(2), range(6), range(2)):
        prof,p,event = fixture()
        prof.home,prof.work = '00101','resolved'
        prof.waiting = object()
        prof.selected = None if stale else event
        body = bytearray(320)
        body[:2] = bytes([1,1])
        body[4:8] = b'test'
        body[105:111] = bytes([21,0,0,0,6,2])
        if kind == 2: body[0] = 0
        if kind == 3: body[110] = 0
        if kind == 4: body[319] = 1
        if kind == 5: body.pop()
        prof.api.apn_auto = lambda _: ()
        prof.api.initial_profile = lambda *_: None if kind == 1 else bytes(body)
        claims = []
        prof.claim = lambda name, key: claims.append(name)
        prof.submit = lambda _,check: check() and success
        prof.decision(prof.waiting, bool(granted))
        print('D',granted,stale,kind,success,prof.work,len(claims),
              (prof.next-p.elapsed())//SEC if prof.next else 0)


if __name__ == "__main__":
    registration()
    guards()
    restore()
    decision()
