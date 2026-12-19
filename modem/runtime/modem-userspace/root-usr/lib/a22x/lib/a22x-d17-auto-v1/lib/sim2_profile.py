# SPDX-License-Identifier: MIT
"""Fixed read-only input for the existing HOME provider. No request path."""
import os
import re
import stat
from threading import get_ident

_ROOT='/sys/kernel/debug/a22x_sms'
_BOUNDS={'home_head_v1':129,'dual_v1':1601,'home_v1':513}
_HEALTH=('t_first','blocked','error','stop','finished')

class Unavailable(RuntimeError):
    pass

def _check(ok):
    if not ok:raise Unavailable('metadata unavailable')

def _project(raw,kind):
    # Other numeric counters in state are deliberately opaque to this client.
    _check(type(raw) is bytes and 0<len(raw)<8193 and raw.endswith(b'\n') and
           not re.search(rb'[^\x20-\x7e\n]',raw))
    picked={}
    seen=set()
    for token in raw.split():
        name,sep,value=token.partition(b'=')
        k=name.decode('ascii')
        _check(sep and re.fullmatch(r'[a-z][a-z0-9_]{0,62}',k) and k not in seen and
               re.fullmatch(rb'(?:0|[1-9][0-9]{0,19}|-[1-9][0-9]{0,9}|0x[0-9a-f]{1,8})',value))
        seen.add(k)
        if k not in _HEALTH:continue
        _check(k not in picked and sep and re.fullmatch(rb'(?:0|[1-9][0-9]{0,9}|-[1-9][0-9]{0,9})',value))
        x=int(value)
        _check(-(1<<31)<=x<(1<<31) if k=='error' else 0<=x<1<<32)
        picked[k]=x
    _check(set(picked)==set(_HEALTH))
    return kind(*(picked[k] for k in _HEALTH))

def _identity(st,directory):
    _check(st.st_uid==0 and st.st_gid==0)
    if directory:
        _check(stat.S_ISDIR(st.st_mode) and not st.st_mode&0o022)
    else:
        _check(stat.S_ISREG(st.st_mode) and stat.S_IMODE(st.st_mode)==0o400 and st.st_nlink==1)
    return (st.st_dev,st.st_ino)

def _open_once(name,bound,expected_root,expected_file):
    root=os.open(_ROOT,os.O_RDONLY|os.O_CLOEXEC|os.O_NOFOLLOW|os.O_DIRECTORY)
    try:
        _check(_identity(os.fstat(root),True)==expected_root)
        def entry():
            return _identity(os.stat(name,dir_fd=root,follow_symlinks=False),False)
        _check(entry()==expected_file)
        fd=os.open(name,os.O_RDONLY|os.O_CLOEXEC|os.O_NOFOLLOW|os.O_NONBLOCK,dir_fd=root)
        try:
            _check(_identity(os.fstat(fd),False)==expected_file)
            value=os.read(fd,bound)
            _check(type(value) is bytes and 0<len(value)<bound and value.endswith(b'\n'))
            _check(not re.search(rb'[^a-zA-Z0-9_= \n-]',value))
            _check(os.read(fd,1)==b'' and _identity(os.fstat(fd),False)==expected_file)
        finally:
            os.close(fd)
        _check(entry()==expected_file and _identity(os.stat(_ROOT,follow_symlinks=False),True)==expected_root)
        return value
    finally:
        os.close(root)

class Records:
    """Same-thread, terminal on loss. No file handles survive a single read."""
    def __init__(self,module):
        self._kind=module._HomeHealth
        self._thread=get_ident()
        self.closed=True
        self._busy=False
        try:
            _check(os.geteuid()==os.getuid()==0 and os.path.realpath(_ROOT)==_ROOT)
            self._root=_identity(os.stat(_ROOT,follow_symlinks=False),True)
            self._files={key:_identity(os.stat(_ROOT+'/'+key,follow_symlinks=False),False)
                         for key in (*_BOUNDS,'state')}
            _check(len(set(self._files.values()))==4 and
                   all(x[0]==self._root[0] for x in self._files.values()) and
                   _identity(os.stat(_ROOT,follow_symlinks=False),True)==self._root)
            self.closed=False
        except Exception:
            raise Unavailable('metadata unavailable') from None
    def close(self):
        self.closed=True
    def _value(self,name,limit,health):
        try:
            _check(not self.closed and not self._busy and get_ident()==self._thread)
            _check(type(name) is str and type(limit) is int)
            _check((health is True and name=='state' and limit==8193) or
                   (health is False and name in _BOUNDS and limit==_BOUNDS[name]))
            self._busy=True
            try:
                value=_open_once(name,limit,self._root,self._files[name])
                if health:value=_project(value,self._kind)
                _check(not self.closed)
                return value
            finally:
                self._busy=False
        except Exception:
            self.close()
            raise Unavailable('metadata unavailable') from None
    def health(self):return self._value('state',8193,True)
    def read(self,name,limit):return self._value(name,limit,False)


"""One owner, one scoped home-network request per transaction.
A completion is released only to the same card and session. No logging."""
import os,stat,re,struct,time
from typing import NamedTuple
class HomeUnavailable(Exception):pass
def _hneed(ok):
    if not ok:raise HomeUnavailable()
def _hparse(line,labels):
    parts=line.split(' ')
    _hneed(len(parts)==len(labels))
    values={}
    for part,key in zip(parts,labels):
        k,sep,text=part.partition('=')
        _hneed(sep and k==key)
        if key=='status':
            _hneed(text in ('READY','CARD_NOT_PRESENT','PIN_REQUIRED'))
            values[key]=text
        else:
            _hneed(re.fullmatch(r'(?:0|[1-9][0-9]{0,19}|-1)',text) and int(text)<2**64-1)
            values[key]=int(text)
    _hneed(values['version']==1 and values['run_ns']>0)
    return values

class HomeCut(NamedTuple):
    run:int
    source:int
    control:int
    head:int
    cards:tuple
    receipts:tuple
    ps:int
    ps_event:int

def home_snapshot(reader,lane):
    _hneed(type(lane) is int and lane in (0,1))
    first=reader.health()
    def read(q,limit,n):
        s=reader.read(q,limit).decode('ascii')
        _hneed(len(s)<limit and s.endswith('\n') and s.count('\n')==n)
        return s[:-1].split('\n')
    h=read('home_head_v1',129,1)
    d=read('dual_v1',1601,2)
    a=read('home_v1',513,2)
    _hneed(a==read('home_v1',513,2) and d==read('dual_v1',1601,2) and h==read('home_head_v1',129,1))
    head=_hparse(h[0],'version run_ns control source head continuous'.split())
    run=head['run_ns']
    _hneed(0<head['source'] and head['continuous']==1 and 0<head['control']<2**32-1
           and 0<=head['head']<2**32-1 and first==reader.health() and
           (run//1000000 & 0xffffffff)>0 and first==(run//1000000 & 0xffffffff,0,0,0,0))
    cards=[];replies=[]
    for i in range(2):
        v=_hparse(d[i],'version run_ns channel boundary card_event cs_event ps_event epoch events status cs ps cs_act ps_act gaps card_ns cs_ns ps_ns'.split())
        y=_hparse(a[i],'version run_ns channel epoch card_event serial phase event'.split())
        epoch,bound,card,total=[v[k] for k in ('epoch','boundary','card_event','events')]
        _hneed(run==v['run_ns']==y['run_ns'] and v['channel']==y['channel']==193+2*i
               and 0<epoch<=bound<=card<=total and v['gaps']==0 and run<=v['card_ns'])
        _hneed((epoch,card)==(y['epoch'],y['card_event']) and y['phase'] in (0,2,3,4)
               and (y['serial']==0)==(y['phase']==0) and y['serial']>=0
               and (y['phase']==3)==(y['event']>0) and 0<=y['event']<=head['head'])
        _hneed(v['status']=='READY' or card==bound)
        for k in ('cs','ps'):
            idx=v[k+'_event'];stamp=v[k+'_ns']
            if not idx:
                _hneed(v[k]==v[k+'_act']==-1 and not stamp)
            else:
                _hneed(v['status']=='READY' and bound<idx<=total and idx!=card and 0<=v[k]<256
                       and 0<=v[k+'_act']<256 and stamp>=run)
        _hneed(not v['ps_event'] or v['ps_event']!=v['cs_event'])
        if i==lane:
            _hneed(v['status']=='READY' and v['ps'] in (2,6) and v['ps_act'] in (1,2,3,33)
                   and v['ps_event']>card and v['ps_ns']>=v['card_ns'] and
                   (v['cs'] not in (2,6) or v['cs']==v['ps']))
            ps,ps_event=v['ps'],v['ps_event']
        cards.append((epoch,bound,card,v['card_ns'],{'READY':2,'CARD_NOT_PRESENT':3,'PIN_REQUIRED':5}[v['status']]))
        replies.append((y['serial'],y['phase'],y['event']))
    return HomeCut(run,head['source'],head['control'],head['head'],tuple(cards),tuple(replies),ps,ps_event)

class HomeRead:
    clock=staticmethod(lambda:time.clock_gettime_ns(time.CLOCK_BOOTTIME))
    mono=staticmethod(time.monotonic_ns)
    def __init__(self,reader,lane,guard,resolve):
        self.reader,self.lane,self.guard,self.resolve=reader,lane,guard,resolve
        self.spent=False
        self.fd=None
        self.origin=None
        self.stage='new'
    def inspect(self):
        item=home_snapshot(self.reader,self.lane)
        _hneed(self.clock()>=item.source and self.mono()>=max(v[3] for v in item.cards))
        return item
    def _open(self):
        name='home_request_v1'
        def node(st):
            _hneed(stat.S_ISREG(st.st_mode) and not st.st_uid and not st.st_gid and
                   stat.S_IMODE(st.st_mode)==0o200 and st.st_nlink==1 and st.st_dev==self.reader._root[0])
            return st.st_dev,st.st_ino
        _hneed(os.path.realpath(_ROOT)==_ROOT and _identity(os.stat(_ROOT,follow_symlinks=False),True)==self.reader._root)
        root=os.open(_ROOT,os.O_RDONLY|os.O_DIRECTORY|os.O_CLOEXEC|os.O_NOFOLLOW)
        try:
            _hneed(_identity(os.fstat(root),True)==self.reader._root)
            key=node(os.stat(name,dir_fd=root,follow_symlinks=False))
            _hneed(key not in self.reader._files.values())
            self.fd=os.open(name,os.O_WRONLY|os.O_NONBLOCK|os.O_CLOEXEC|os.O_NOFOLLOW,dir_fd=root)
            _hneed(node(os.fstat(self.fd))==key==node(os.stat(name,dir_fd=root,follow_symlinks=False)))
        finally:os.close(root)
        self.node=key
    def _send(self,packet):
        st=os.fstat(self.fd)
        _hneed(self.node==(st.st_dev,st.st_ino) and not os.get_inheritable(self.fd))
        _hneed(len(packet)==168 and os.write(self.fd,packet)==len(packet))
    def close(self):
        fd,self.fd=self.fd,None
        if fd is not None:os.close(fd)
    def begin(self,first):
        _hneed(not self.spent)
        self.spent=True
        try:
            self.stage='admission'
            _hneed(first.head<2**32-2 and all(r[1]!=2 for r in first.receipts))
            self.mark=self.clock()-self.mono()
            self._open()
            _hneed(self.guard(first) and self.inspect()==first)
            now=self.clock()
            _hneed(max(first.run,first.source)<=now and abs(now-self.mono()-self.mark)<100000000)
            values=[1,193+2*self.lane,first.run,first.source,first.control,first.head,now,now+100000000,first.ps]
            for card,reply in zip(first.cards,first.receipts):
                _hneed(reply[0]<2**64-2)
                values.extend((*card,reply[0]))
            packet=struct.pack('<21Q',*values)
            self.stage='submission'
            self._send(packet)
            self.origin=first
            self.started=now
            self.stage='pending'
        except BaseException:
            self.close()
            raise
    def poll(self):
        try:
            v=self.origin
            _hneed(self.fd is not None and self.stage=='pending' and v is not None)
            cut=self.inspect()
            _hneed(0<=self.clock()-self.started<4500000000 and abs(self.clock()-self.mono()-self.mark)<100000000)
            i=self.lane
            _hneed((v.run,v.source,v.control,v.cards)==(cut.run,cut.source,cut.control,cut.cards)
                   and cut.ps==v.ps and cut.ps_event>=v.ps_event and cut.head>=v.head
                   and cut.head-v.head<=8 and cut.receipts[1-i][0]==v.receipts[1-i][0])
            serial,phase,event=cut.receipts[i]
            if serial==v.receipts[i][0]:
                _hneed(phase==v.receipts[i][1] and cut.head==v.head)
                return None
            _hneed(serial==v.receipts[i][0]+1 and phase in (2,3))
            if phase==2:return None
            self.stage='observed'
            _hneed(v.head<event<=cut.head)
            _hneed(self.guard(cut))
            result=self.resolve(i,v.head,cut.head,event)
            _hneed(result is not None and self.inspect()==cut and self.guard(cut) and
                   0<=self.clock()-self.started<4500000000 and abs(self.clock()-self.mono()-self.mark)<100000000)
            self.stage='verified'
            self.close()
            return result
        except BaseException:
            self.close()
            raise


"""On-device only. Consume a single matched service row, retain only the home network inside the controller."""
def parse_home_result(raw,lane,lower,upper,index,networks):
    _hneed(lane in (0,1) and 0<=lower<index<=upper<=lower+8)
    _hneed(type(raw) is bytes and 0<len(raw)<11000 and raw.endswith(b'\n'))
    last=lower
    match=None
    for line in raw[:-1].split(b'\n'):
        seq,sep,rest=line.partition(b' ')
        _hneed(sep and re.fullmatch(rb'[1-9][0-9]{0,9}',seq))
        k=int(seq)
        if k<=lower:continue
        _hneed(k==last+1 and k<=upper)
        last=k
        # Treat other operations as opaque. Never decode their payload.
        if k!=index:continue
        words=rest.split(b' ',3)
        _hneed(len(words)==4 and words[0].isdigit() and 0<=int(words[0])<2**32 and
            words[1]==(b'ipc0',b'ipc1')[lane] and words[2]==b'0a02/2' and len(words[3])<=1200
            and len(words[3])%2==0 and re.fullmatch(rb'[a-f0-9]+',words[3]))
        size=int(words[3][:2],16)
        _hneed(6<=size<=15 and len(words[3])>=2+size*2)
        _hneed(re.fullmatch(rb'(?:3[0-9]){6,15}',words[3][2:2+size*2]))
        prefix=bytes.fromhex(words[3][2:14].decode('ascii')).decode('ascii')
        found=set((prefix[:5],prefix))&networks
        _hneed(len(found)==1)
        match=next(iter(found))
    _hneed(last==upper and match is not None)
    return match

def matched_home(reader,lane,lower,upper,index,networks):
    root=os.open(_ROOT,os.O_RDONLY|os.O_NOFOLLOW|os.O_DIRECTORY|os.O_CLOEXEC)
    try:
        _hneed(_identity(os.fstat(root),True)==reader._root)
        target=_identity(os.stat('sec',dir_fd=root,follow_symlinks=False),False)
        _hneed(target[0]==reader._root[0] and target not in reader._files.values())
        fd=os.open('sec',os.O_RDONLY|os.O_NONBLOCK|os.O_NOFOLLOW|os.O_CLOEXEC,dir_fd=root)
        try:
            _hneed(_identity(os.fstat(fd),False)==target)
            buf=b''
            while len(buf)<11000:
                part=os.read(fd,11000-len(buf))
                if not part:break
                buf+=part
            _hneed(_identity(os.fstat(fd),False)==target and
                  _identity(os.stat('sec',dir_fd=root,follow_symlinks=False),False)==target)
        finally:os.close(fd)
        return parse_home_result(buf,lane,lower,upper,index,networks)
    finally:os.close(root)


# SPDX-License-Identifier: MIT
"""Profiles for automatic slot 2. Keep the APN and the SIM identifiers out of diagnostics."""
from functools import lru_cache
import os
from pathlib import Path
import re
import stat
import xml.etree.ElementTree as ET
from gi.repository import Gio, GLib

MARKER='org.a22x.slot-profile'
VALUE='auto-v1'

def accepted(rows, device, home, roaming):
    """Resolve the policy before building any packet. No activation of an NM connection."""
    if not isinstance(home, str) or not re.fullmatch('[0-9]{5,6}', home) or type(roaming) is not bool:
        return None
    if not isinstance(rows, dict) or not device or not rows or len(rows) > 128:
        return None
    for v in rows.values():
        g = v.get('gsm', {})
        if any(type(g[k]) is not bool for k in ('home-only','auto-config','initial-eps-bearer-configure') if k in g):
            return None
        if g.get('device-id', '') not in ('',device):
            continue
        if v.get('connection', {}).get('type') != 'gsm':
            continue
        # The companion has no ICCID reader. A profile keyed to a card in
        # this slot cannot be excluded purely by its order.
        if g.get('sim-id') and (g.get('device-id') == device or g.get('sim-operator-id') == home):
            return None
        if (g.get('sim-operator-id') == home or g.get('device-id') == device) and (
            g.get('network-id') or g.get('initial-eps-bearer-configure') or g.get('initial-eps-bearer-apn')):
            return None
    kind, path = prefer(rows, device, home=home, roaming=roaming)
    if kind not in ('operator', 'auto'):
        return None
    selected = rows[path]
    g = selected['gsm']
    c = selected['connection']
    if (g.get('auto-config') is not True or 'apn' in g or
            any(g.get(k) for k in ('username','password','number','device-uid','sim-id')) or
            any(selected.get(family,{}).get('method') != 'auto' or
                selected.get(family,{}).get('never-default') for family in ('ipv4','ipv6'))):
        return None
    if kind == 'operator' and (c.get('autoconnect',True) is False or g.get('sim-operator-id') != home):
        return None
    if kind == 'auto' and not auto(selected,device):
        return None
    return kind, path, bool(g.get('home-only', False))

def policy_read(device, home, roaming):
    """Two equal snapshots against one live NM owner. Only GetSettings, never GetSecrets."""
    db = 'org.freedesktop.DBus'
    nm = 'org.freedesktop.NetworkManager'
    p = '/org/freedesktop/NetworkManager/Settings'
    lookup = db, '/org/freedesktop/DBus', db, 'GetNameOwner', GLib.Variant('(s)', (nm,)), '(s)'
    owner = yield lookup
    if not isinstance(owner,str) or not owner.startswith(':'):
        return
    last = None
    for _ in range(2):
        paths = yield owner, p, nm+'.Settings', 'ListConnections', None, '(ao)'
        if not paths or len(paths)>128 or len(paths)!=len(set(paths)):
            return
        current = {}
        for path in sorted(paths):
            if not re.fullmatch(p+r'/[0-9]+',path):
                return
            raw = yield owner,path,nm+'.Settings.Connection','GetSettings',None,'(a{sa{sv}})'
            if 'connection' not in raw or 'type' not in raw['connection']:
                return
            if raw['connection']['type']=='gsm':
                current[path]=raw
        if (yield lookup) != owner:
            return
        choice = accepted(current, device, home, roaming)
        if not choice or last is not None and last != (current, choice):
            return
        last=current,choice
    return owner, choice

class ReadSettings:
    def __init__(self, bus, timer, clock, finished):
        self.bus, self.timer, self.clock = bus, timer, clock
        self.finished=finished
        self.closed=False

    def close(self):
        self.closed=True

    def start(self, device, home, roaming):
        self.request=policy_read(device,home,roaming)
        self.stop=self.clock()+3_000_000_000
        self.advance()

    def advance(self, bus=None, response=None, *unused):
        if self.closed:
            return
        result=None
        try:
            if self.clock() >= self.stop or bus is not None and bus is not self.bus:
                raise TimeoutError
            value=None
            if response is not None:
                value,=bus.call_finish(response).unpack()
            owner,path,iface,method,args,sig=self.request.send(value)
            self.bus.call(owner,path,iface,method,args,GLib.VariantType.new(sig),
                          Gio.DBusCallFlags.NO_AUTO_START,500,None,self.advance)
            return
        except StopIteration as done:
            result=done.value
        except (GLib.Error,ValueError,TypeError,KeyError,AttributeError,OSError,RuntimeError,IndexError):
            pass
        self.close()
        self.finished(self,result)

@lru_cache(maxsize=2)
def networks(mbpi, android, indexfile, read_index):
    entries=set()
    for file,name in ((mbpi,'network-id'),(android,'apn')):
        raw=Path(file).read_bytes()
        if not 0<len(raw)<=4<<20 or b'<!ENTITY' in raw.upper():
            raise ValueError()
        for item in ET.fromstring(raw).iter(name):
            operator=item.get('mcc','')+item.get('mnc','')
            if re.fullmatch('[0-9]{5,6}',operator):
                entries.add(operator)
    index=read_index(indexfile)
    if index is None:
        raise ValueError()
    return frozenset(entries | index.keys())


def marked(v):
    return v.get('user',{}).get('data',{}).get(MARKER)==VALUE
def auto(v,device):
    g=v.get('gsm',{});c=v.get('connection',{})
    return bool(device and marked(v) and c.get('type')=='gsm' and g.get('device-id')==device
        and g.get('auto-config',False) and not c.get('autoconnect',True) and 'apn' not in g
        and not any(g.get(k) for k in ('sim-id','sim-operator-id','device-uid','network-id','username','number','initial-eps-bearer-apn'))
        and not any(c.get(k) for k in ('interface-name','controller','master','secondaries'))
        and not g.get('initial-eps-bearer-configure',False))
"""Select a default Internet profile without relying on NM or MM enumeration order.

Keys are object handles valid for one observation. Never serialize the input rows.
The returned choice is a preference, not permission to connect or to use data.
"""
import re
def prefer(rows,device,sim='',home='',port='',network='',roaming=None,active=None):
    if (not device or home and not re.fullmatch('[0-9]{5,6}',home)
       or network and not re.fullmatch('[0-9]{5,6}',network)
       or sim and not re.fullmatch('[0-9]{10,24}',sim)
       or roaming is not None and type(roaming) is not bool):return 'invalid',None
    ranks=[]
    reserved=[]
    for p,v in rows.items():
        c=v.get('connection',{})
        g=v.get('gsm',{})
        tag=g.get('device-id','')
        if tag and tag!=device:continue
        if marked(v) and tag==device:
            if not auto(v,device):return 'malformed',None
            reserved.append(p)
            continue
        if c.get('type')!='gsm' or not g:continue
        if c.get('controller') or c.get('master') or c.get('secondaries') or g.get('device-uid'):continue
        if c.get('interface-name') and c['interface-name']!=port:continue
        card=g.get('sim-id','')
        carrier=g.get('sim-operator-id','')
        if ((card and card!=sim) or (carrier and carrier!=home)
            or (g.get('network-id') and g['network-id']!=network)):continue
        # Unbound APNs, serving networks and arbitrary port names never establish a card identity.
        if not (card or carrier):continue
        if not (g.get('auto-config') or g.get('apn')):continue
        if any(v.get(k,{}).get('never-default') for k in ('ipv4','ipv6')):continue
        if all(v.get(k,{}).get('method') in ('disabled','ignore') for k in ('ipv4','ipv6')):continue
        if v.get('user',{}).get('data',{}).get('org.a22x.role','internet')!='internet':continue
        if g.get('apn','').split('.')[0].lower() in ('ims','sos','mms','xcap','emergency'):continue
        # Do not silently force a user-disabled profile active.
        priority=int(c.get('autoconnect-priority',0))
        ranks.append(((int(bool(card)),int(bool(carrier)),int(bool(tag)),priority),p))
    if len(reserved)>1:return 'duplicate',None
    if active is not None:
        if active in [p for _,p in ranks]+reserved:
            selected=active;role='active'
        else:return 'unmatched-active',None
    elif ranks:
        top=max(score for score,p in ranks)
        equal=[p for score,p in ranks if score==top]
        if len(equal)!=1:return 'ambiguous',None
        selected=equal[0]
        role='sim' if top[0] else 'operator'
    elif reserved:
        selected=reserved[0];role='auto'
    else:return 'none',None
    if rows[selected]['gsm'].get('home-only',False) and roaming is not False:return 'home-only',None
    return role,selected


class AutomaticProfile:
    """One generation of secondary service. Attach never starts a user data bearer."""
    reader_type = Records
    transaction = HomeRead
    settings = ReadSettings
    resolve = staticmethod(matched_home)
    root = Path('/run')
    _HomeHealth = staticmethod(lambda *fields: tuple(fields))

    def __init__(self, parent, api, enabled):
        self.parent = parent
        self.api = api
        self.enabled = enabled
        self.card = self.line = self.home = self.work = None
        self.waiting = self.reader = self.pending = self.allowed = None
        self.selected = None
        self.next = 0
        self._cs_since = None

    def stop(self):
        for name in ('pending', 'reader', 'waiting'):
            old = getattr(self,name)
            setattr(self,name,None)
            if old:
                try:
                    old.close()
                except OSError:
                    pass

    def reset(self):
        self.stop()
        self.interrupt_registration()
        line,self.line = self.line,None
        self.card = self.home = self.work = self.allowed = None
        self.selected = None
        self.next = 0
        if line is not None and getattr(line,'profile_home',None):
            line.profile_home = line.profile_key = None
            if line.objects and self.parent.line is line:
                line.refresh_mode()

    def status(self, name):
        if self.work != name:
            self.work = name
            if self.line:
                self.line.note('profile-'+name, 0)

    CS_GRACE_NS = 20_000_000_000

    def interrupt_registration(self):
        self._cs_since = None

    def registered(self, current, *, observe=True):
        """Prefer PS. Allow initial attach after 20 s of uninterrupted CS on this card.

        A new card, home/roaming transition or failed observation breaks the
        interval. Repeated reports of the same network state preserve it.
        Diagnostics may inspect the evidence without starting a new interval.
        """
        r = current.sample
        if (r.status != 'READY' or r.ps in (2, 6) or r.cs not in (2, 6)
                or current.cs_event <= current.card_event or r.cs_act not in (1, 2, 3)):
            if observe:
                self.interrupt_registration()
            if (r.status == 'READY' and r.ps in (2, 6)
                    and current.ps_event > current.card_event and r.ps_act in (1, 2, 3, 33)):
                return 'ps'
            return None
        key = (current.run_ns, r.epoch, current.card_event, r.cs)
        now = self.parent.clock()
        seen = self._cs_since
        if seen is None or seen[0] != key or now < seen[2]:
            if observe:
                self._cs_since = key, now, now
            return None
        if observe:
            self._cs_since = key, seen[1], now
        return 'cs' if now - seen[1] >= self.CS_GRACE_NS else None

    def cut(self, fresh, current):
        # Eligible only on independently observed registration of this card.
        r = current.sample
        return (fresh.run == current.run_ns and fresh.cards[1][:3] ==
                (r.epoch, current.boundary, current.card_event) and fresh.cards[1][4] == 2 and
                fresh.ps == r.ps and fresh.ps_event == current.ps_event)

    def why(self, key, legacy=False):
        """Diagnostic only (15.12 SIM2 cold-start stall): the first failing valid() condition, no identifiers."""
        p,line = self.parent,self.line
        try:
            if key != self.card: return 'card'
            if line is None or line is not p.line: return 'line'
            if p.flight is not None: return 'flight'
            if not p.awake(): return 'awake'
            if line.active_query: return 'query'
            if not line.objects: return 'objects'
            if not p.idle(): return 'idle'
            if getattr(p.owner, 'imsi_seq',None) is not None and not getattr(p.owner, 'imsi_received', False): return 'imsi'
            if abs(p.elapsed()-p.clock()-p.wake) >= 100_000_000: return 'clock'
            state = p.status(); gen = p.probe.generation_of(state)
            if not p.port(state): return 'port'
            if gen is None or gen != line.generation: return 'generation'
            if state.get('d17q_reg1',0) < 1: return 'reg1'
            if state.get('d17d_lost') != 0: return 'lost'
            current = p.probe.crosscheck(gen)
            if not current or not line.last or line.witness(current) != key or current != line.last: return 'witness'
            r = current.sample
            if r.status != 'READY': return 'status-' + str(r.status)
            via = self.registered(current, observe=False)
            if via is None: return 'ps=%s cs=%s' % (r.ps, r.cs)
            if via == 'ps' and r.cs in (2,6) and r.cs != r.ps: return 'cs!=ps'
            if getattr(getattr(p.owner, 'mms',None),'request',None) is not None: return 'mms'
            return 'ok' if not legacy else 'legacy'
        except Exception as e:
            return 'exc-' + type(e).__name__

    def valid(self, key, legacy=False, cut=None):
        p,line = self.parent,self.line
        if (key != self.card or line is None or line is not p.line or p.flight is not None
                or p.owner.bus is not line.bus or not p.owner.owns_bus_name or not p.awake()
                or line.active_query or not line.objects or not p.idle()
                or getattr(p.owner, 'imsi_seq',None) is not None and not getattr(p.owner, 'imsi_received', False) or
                abs(p.elapsed()-p.clock()-p.wake) >= 100_000_000):
            return False
        state = p.status()
        gen = p.probe.generation_of(state)
        if (not p.port(state) or gen is None or gen != line.generation or
                state.get('d17q_reg1',0) < 1 or state.get('d17d_lost') != 0):
            self.interrupt_registration()
            return False
        current = p.probe.crosscheck(gen)
        if (not current or not line.last or line.witness(current) != key or
                current != line.last or current.sample.status != 'READY'):
            self.interrupt_registration()
            return False
        r = current.sample
        via = self.registered(current)
        if not (via == 'cs' or via == 'ps' and (r.cs not in (2,6) or r.cs==r.ps)):
            return False
        if cut is not None and not self.cut(cut, current):
            return False
        if getattr(getattr(p.owner, 'mms',None),'request',None) is not None:
            return False
        if not legacy:
            return True
        flags=state.get('d17d_flags',-1)
        same = (r.cs==r.ps and r.cs_act == r.ps_act and r.ps_act in (1,2,3)) if via == 'ps' else (r.cs_act in (1,2,3))
        return (same and current.cs_event > current.card_event and
                flags>=0 and not (flags & 30) and
                state.get('d17d_run')==state.get('d17e_run')==key[0] and
                not os.path.lexists(self.api.APN_FILE) and not os.path.lexists(self.api.SWITCH) and
                not getattr(p.owner, 'ims_registered',True) and
                not getattr(p.owner,'initial_pending',None) and
                bool(self.api.PROPS[self.api.MODEM][self.api.MM_MODEM]['CurrentModes'].unpack()[0] & 8))

    def file(self, kind, key):
        return self.root / ('a22x-secondary-%s-%d-%d-%d' % (kind,*key))

    def claim(self, kind, key, data=b''):
        fd=os.open(self.file(kind,key), os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW|os.O_CLOEXEC|os.O_WRONLY,0o600)
        try:
            if data and os.write(fd,data)!=len(data):
                raise OSError()
        finally:
            os.close(fd)

    def arm(self,current):
        # Resolve only nonconflicting HPLMN prefixes. No phone number, IMSI,
        # SIM identifier or account settings go into the marker or logs.
        p,key = self.parent,self.card
        api=self.api
        self.allowed = networks(api.PROVIDERS,api.APNS_CONF,api.DATA_PROFILE_FILE,api._data_profiles)
        self.reader=self.reader_type(self)
        req=self.transaction(self.reader,1,
            lambda cut:self.valid(key,cut=cut),
            lambda *v:self.resolve(self.reader,*v,self.allowed))
        self.pending=req
        first=req.inspect()
        if not self.cut(first,current) or any(row[1]==2 for row in first.receipts):
            self.stop()
            self.next=p.elapsed()+2_000_000_000
            return
        if os.path.lexists(self.file('lookup',key)):
            # After a service restart, recover a successfully paired ordinal
            # while the original row is still present in the same live ring.
            stored=self.restore(req,first,key)
            self.publish(stored)
            return
        self.claim('lookup',key)
        req.begin(first)
        self.status('reading')
        GLib.timeout_add(200,self.poll,req,key)

    def restore(self,req,first,key):
        fd=os.open(self.file('pair',key),os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC)
        try:
            st=os.fstat(fd)
            if st.st_uid or not stat.S_ISREG(st.st_mode) or st.st_nlink!=1 or stat.S_IMODE(st.st_mode)!=0o600:
                raise ValueError()
            serial,event,source,control=struct.unpack('<4Q',os.read(fd,33))
        finally:
            os.close(fd)
        if not (serial==first.receipts[1][0] and first.receipts[1][1:] in ((3,event),(4,0))
                and source==first.source and control==first.control
                and 0<event<=first.head<event+8 and self.valid(key,cut=first)):
            raise ValueError()
        result=req.resolve(1,event-1,first.head,event)
        if req.inspect()!=first or not self.valid(key,cut=first):
            raise ValueError()
        return result

    def poll(self,req,key):
        if req is not self.pending or key!=self.card:
            return False
        try:
            result=req.poll()
            if result is None:
                GLib.timeout_add(80,self.poll,req,key)
                return False
            cut=req.inspect()
            serial,phase,event=cut.receipts[1]
            if not (phase==3 and serial==req.origin.receipts[1][0]+1 and
                    event>req.origin.head and self.valid(key,cut=cut)):
                raise ValueError()
            self.claim('pair',key,struct.pack('<4Q',serial,event,cut.source,cut.control))
            self.publish(result)
        except Exception:
            self.hold()
        return False

    def hold(self):
        self.stop()
        self.status('held')

    def publish(self,operator):
        self.stop()
        if not operator or operator not in self.allowed or not re.fullmatch('[0-9]{5,6}',operator):
            raise ValueError()
        self.line.profile_key=self.card
        self.line.profile_home=self.home=operator
        self.line.refresh_mode()
        # This is the home operator only. Never feed it into 3GPP.OperatorCode.
        self.status('resolved')
        self.next=self.parent.elapsed()+1_000_000_000

    def track(self,line,current):
        try:
            p,key=self.parent,line.witness(current)
            if self.line is not line or key!=self.card:
                self.reset()
                self.line,self.card=line,key
            # Pending work may postpone an attach, but must never hide loss
            # of registration from the clock that qualifies the next one.
            via = self.registered(current)
            gate = ('pending' if self.pending else 'waiting' if self.waiting else
                    'work-' + str(self.work) if self.work in ('held','submitted','uncertain') else
                    'status' if current.sample.status!='READY' else
                    'ps=%s cs=%s' % (current.sample.ps, current.sample.cs) if via is None else
                    'quiet' if p.clock()-p.quiet < p.quiet_ns else 'next' if p.elapsed()<self.next else None)
            if gate is None and not self.valid(key,legacy=self.home is not None):
                gate = 'valid:' + self.why(key, legacy=self.home is not None)
            if gate != getattr(self, '_diag_gate', None):
                self._diag_gate = gate
                print('SIM2 profile gate', gate or 'open', flush=True)
            if gate is not None:
                return
            if self.home and (not self.enabled or current.sample.ps_act==33):
                return
            # One quiet observation before any action. D6, IMS and traffic
            # activation keep priority. Recheck all witnesses at submission.
            if not self.valid(key,legacy=self.home is not None):
                return
            if self.home is None:
                self.arm(current)
            else:
                self.schedule(current)
        except Exception:
            self.hold()

    def schedule(self,current):
        p,api=self.parent,self.api
        if os.path.lexists(self.file('attach',self.card)):
            self.status('held')
            return
        device=self.line.objects[api.MODEM2][api.MM_MODEM]['DeviceIdentifier'].unpack()
        if not device:
            return
        self.selected=current
        self.waiting=self.settings(p.owner.bus,GLib,p.elapsed,self.decision)
        self.waiting.start(device,self.home,current.sample.ps==6 or current.sample.ps not in (2,6) and current.sample.cs==6)

    def policy_changed(self):
        if self.waiting:
            self.waiting.close()
            self.waiting=None
        self.next=self.parent.elapsed()+2_000_000_000

    def decision(self,source,choice):
        if source is not self.waiting:
            return
        self.waiting=None
        try:
            if not choice or not self.valid(self.card,legacy=True) or self.selected!=self.line.last:
                self.status('policy')
                self.next=self.parent.elapsed()+30_000_000_000
                return
            api=self.api
            wanted=api.apn_auto(self.home)
            body=api.initial_profile(self.home,wanted)
            if body is None:
                self.status('unavailable')
                self.next=self.parent.elapsed()+120_000_000_000
                return
            if not (type(body) is bytes and len(body)==320 and body[:4]==b'\x01\x01\0\0'
                    and body[105:111]==b'\x15\0\0\0\x06\x02' and not any(body[111:])):
                raise ValueError()
            self.claim('attach',self.card)
            result=self.submit(body,lambda: self.valid(self.card,legacy=True)
                and self.line.last==self.selected and api.apn_auto(self.home)==wanted
                and api.initial_profile(self.home,wanted)==body)
            self.status('submitted' if result else 'uncertain')
        except Exception:
            self.hold()

    def submit(self,body,check):
        message=b'raw1 0d2503'+body.hex().encode('ascii')
        f=self.api.CALLS
        fd=os.open(f,os.O_WRONLY|os.O_CLOEXEC|os.O_NOFOLLOW)
        try:
            st=os.fstat(fd)
            if (len(message)!=651 or st.st_uid or st.st_gid or not stat.S_ISREG(st.st_mode)
                    or st.st_nlink!=1 or stat.S_IMODE(st.st_mode)!=0o600
                    or not os.path.samestat(st,os.stat(f,follow_symlinks=False)) or not check()):
                return False
            return os.write(fd,message)==len(message)
        finally:
            os.close(fd)
