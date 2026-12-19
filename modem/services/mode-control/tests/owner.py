#!/usr/bin/env python3
"""Exercise the actual mode-control executable with an isolated synthetic modem owner."""
import json
import socket
import subprocess
import sys
import time

def boot():
    return time.clock_gettime_ns(time.CLOCK_BOOTTIME)

def row(i, stamp=0, seq=0, k=0, arg=0, value=-1, ident=0, **extra):
    r=dict(version=1,slot=i+1,channel=193+2*i,run_ns=100,card_epoch=i+1,card_event=3+2*i,
           id=ident,seq=seq,phase=2 if k else 0,type=k,requested=arg,value=value,
           sent_ns=stamp,active_ns=stamp+1 if stamp else 0,received_ns=stamp+2 if stamp else 0,faults=0)
    r.update(extra)
    return ' '.join(f'{key}={num}' for key,num in r.items())+'\n'

DUAL=''.join(f'version=1 run_ns=100 channel={193+2*i} boundary={2+2*i} card_event={3+2*i} cs_event=0 ps_event=0 epoch={1+i} events={3+2*i} status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns=200 cs_ns=0 ps_ns=0\n' for i in [0,1])

def scenario(exe, target=1, fault=None, hit=0, prefs='30 apply', assigned=None):
    primary=1-target
    modes=[75,75]
    modes[target]=11
    if assigned is not None:modes=list(assigned)
    before=list(modes)
    lines=[row(i) for i in range(2)]
    ids=[0,0]
    requests=[]
    seq=0
    transient=False
    main,other=socket.socketpair(socket.AF_UNIX,socket.SOCK_DGRAM)
    main.settimeout(4)
    command=subprocess.Popen(exe,stdin=other,stdout=subprocess.PIPE,stderr=subprocess.PIPE,close_fds=True)
    other.close()
    finish=''
    try:
        for tick in range(192):
            raw=main.recv(2048).decode('ascii')
            if raw=='cut\n':
                if fault=='later' and not transient and len(requests)==hit:
                    transient=True
                    main.send(b'later\n')
                    continue
                context=f'mode1 6 101 100 {target+1} {prefs} 4 9 peer-down\nlane={target} phase=5 step=0 want=0 fail=0 switches=1\n'
                data=context+DUAL+''.join(lines)
                if len(requests)==hit:
                    if fault=='hotplug':data=data.replace(' 4 9 peer-down',' 4 10 peer-down')
                    elif fault=='gap':data=data.replace('gaps=0','gaps=1',1)
                    elif fault=='oversize':data+='x'*4096
                    elif fault=='call':data='stop\n'
                main.send(data.encode('ascii'))
                continue
            if raw.startswith(('verified ','stop ')):
                finish=raw.strip()
                break
            kind,serial,idx,slot,verb,left,right,deadline=raw.strip().split()
            assert kind=='tx' and int(serial)==101 and int(idx)==len(requests)+1
            assert ids==list(map(int,(left,right))) and int(deadline)>boot()
            line=int(slot)-1
            assert verb in ('get','lte','nr') and line in [0,1]
            if fault and fault.startswith('advance-') and int(idx)==hit:
                # The owner has not written the pending command. A deferred
                # registration change must never cause a second tx datagram.
                new=data.replace('ps_event=0','ps_event=4',1).replace('events=3','events=4',1)
                new=new.replace('ps=-1','ps=6',1).replace('ps_act=-1','ps_act=33',1).replace('ps_ns=0','ps_ns=203',1)
                if fault=='advance-card':new=new.replace('card_ns=200','card_ns=201',1)
                if fault=='advance-lane':new=new.replace('switches=1','switches=2',1)
                if fault=='advance-owner':new=new.replace(' 4 9 peer-down',' 4 10 peer-down')
                if fault=='advance-cp':new=new.replace('value=32768','value=7',1)
                if fault=='advance-clock':new=new.replace('ps_ns=203','ps_ns=199',1)
                if fault=='advance-same':new=data
                main.send(new.encode('ascii'))
                response=main.recv(2048).decode('ascii')
                if fault not in ('advance-valid','advance-twice'):
                    if verb in ('lte','nr') and response=='cut\n':
                        # The planner may ask for passive evidence after an
                        # unknown SET response. This owner terminates the grant.
                        main.send(b'stop\n')
                        response=main.recv(2048).decode('ascii')
                    assert response.startswith('stop '),(fault,hit,response)
                    finish=response.strip()
                    break
                assert response==f'release 101 {hit}\n'
                if fault=='advance-twice':
                    main.send(new.encode('ascii'))
                    continue
            requests.append((line,verb))
            seq+=1
            ids[line]+=1
            arg={'get':0,'lte':11,'nr':75}[verb]
            if arg:
                assert prefs=='30 apply'
                if verb=='lte':assert line==primary and modes[line]==75
                else:assert line==target and modes==[11,11]
                if not (fault=='ignored-set' and len(requests)==hit):
                    modes[line]=arg
                assert modes!=[75,75]
            seen=boot()
            value=32768 if arg else modes[line]
            if fault=='refused' and len(requests)==hit:value=7
            lines[line]=row(line,seen,seq,3 if arg else 2,arg,value,ids[line])
            if len(requests)==hit and fault=='uncertain':
                main.send(b'later\n')
            else:
                main.send(b'submitted\n')
        assert finish, (fault,hit,requests)
        out,err=command.communicate(timeout=3)
        assert not out and not err
        assert command.returncode==(0 if finish.startswith('verified ') else 1)
    finally:
        main.close()
        if command.poll() is None:
            command.terminate()
            command.wait(timeout=2)
    if fault and fault.startswith('advance-') and fault!='advance-valid':
        assert finish.startswith('stop ') and len(requests)==hit-1
    elif fault in ('uncertain','call','gap','refused','hotplug','oversize','ignored-set'):
        assert finish.startswith('stop '),(fault,hit,requests,finish)
        assert len(requests)==(hit+(1 if hit==3 else 2) if fault=='ignored-set' else hit)
    elif assigned is not None:
        assert finish==('verified same 14 30' if assigned==(11,75) else 'verified both-lte 14 14')
        assert modes==before and len(requests)==2
    elif prefs=='30 read':
        assert finish=='verified policy 30 14' and modes==before and len(requests)==2
    else:
        expected=[(primary,'get'),(target,'get'),(primary,'lte'),(primary,'get'),(target,'get'),
                  (target,'nr'),(primary,'get'),(target,'get')]
        assert requests==expected and modes[target]==75 and modes[primary]==11,(requests,finish)
        assert finish==('verified changed 14 30' if target else 'verified changed 30 14')
    assert sum(v=='lte' for _,v in requests)<=1 and sum(v=='nr' for _,v in requests)<=1
    return len(requests)

def main(exe):
    assert __debug__ and exe
    cases=[{},dict(target=0),dict(prefs='30 read'),dict(assigned=(11,75)),dict(assigned=(11,11))]
    for method in ('uncertain','gap','hotplug','later','call','oversize','refused'):
        cases.extend(dict(fault=method,hit=i) for i in range(1,9))
    cases.extend(dict(fault='ignored-set',hit=i) for i in (3,6))
    for k in (0,1):
        for variant in ('valid','twice','lane','owner','card','clock','same','cp'):
            cases.extend(dict(target=k,fault='advance-'+variant,hit=i) for i in (4,7))
        cases.extend(dict(target=k,fault='advance-prohibited',hit=i) for i in (1,2,3,5,6,8))
    actions=[scenario(exe,**case) for case in cases]
    print(json.dumps(dict(cases=len(cases),intents=sum(actions),duplicate_sets=0,hardware=False)))
if __name__=='__main__':main(sys.argv[1:])
