"""Synthetic faults, cross-generation receipts and restart barriers on a private D-Bus."""
import json
import struct
import dbus

from operations import (CALL, CORE, EXT, M1, M2, MM, MROOT, MSG, NUMBER, OF, PROGRAM, SMS,
                        SYSROOT, USSD, VOICE, Deferred, draft, own, pair, refused, secondary,
                        sha, snapshot, wait)


def closed(f, p, count=1):
    p.quiet()
    markers = sorted(p.markers())
    assert len(markers) == count
    prefixes = [path.read_bytes() for path in markers]
    for path, prefix in zip(markers, prefixes):
        magic, slot, part, op, gen, tag, serial = struct.unpack("<6sBBB7xQQQ", prefix)
        assert magic == b"MMIO02" and slot in (1, 2) and op and gen and serial
        assert path.name == f"pending.{tag:016x}" and tag in [row[-1] for row in p.log]
        assert path.stat().st_mode & 0o777 == 0o600
    f.shutdown()
    wait(lambda: not f.bus.name_has_owner(MM))
    refused(f)
    assert sorted(p.markers()) == markers
    assert [path.read_bytes() for path in markers] == prefixes
    p.quiet()


def submit(f,p,mode):
    if mode == "voice":
        path = f.mm(M2, VOICE, "CreateCall", "a{sv}", {"number":NUMBER})
        request = Deferred(f, path, CALL, "Start")
        assert p.read(1,2) == NUMBER.encode()
    elif mode == "sms":
        path = draft(f, M2)
        request = Deferred(f, path, SMS, "Send")
        p.lookup(2)
        p.read(5,2,part=1,total=1)
    else:
        path = M2
        request = Deferred(f, M2, USSD, "Initiate", "s", "*123#")
        assert p.read(6,2)[0] == 1
    request.waiting()
    return path, request


def unknown(mode):
    with pair() as (f,p,_):
        path, req = submit(f,p,mode)
        p.ack(3)
        req.end(CORE+{"voice":"Timeout","sms":"Aborted","ussd":"Failed"}[mode])
        if mode == "voice":
            assert f.get(path,CALL,"State") == 0
            assert snapshot(f)[1][path] == (2,1,True)
            own(f,path,CALL,"Start",CORE+"InProgress")
            own(f,path,CALL,"Hangup",CORE+"InProgress")
        if mode == "sms":
            assert f.get(path,SMS,"State") == 0
            assert f.get(path,SMS,"DeliveryState") == 0x100
            assert snapshot(f)[0][M2][3] == 0x47|32
            own(f,path,SMS,"Send",CORE+"InProgress")
        if mode == "ussd":
            own(f,M2,USSD,"Initiate",CORE+"InProgress","s","*123#")
        # A late ordinary success is not independent reconciliation.
        p.sms() if mode == "sms" else p.ack()
        own(f,M1,VOICE,"CreateCall",CORE+"InProgress","a{sv}",{"number":NUMBER})
        assert len(p.log) == (2 if mode == "sms" else 1)
        closed(f,p)


def change_sim(mode):
    with pair() as (f,p,root):
        path, req = submit(f,p,mode)
        # The receipt is queued immediately after the swap, without waiting
        # for the next periodic scan or asking the manager for a refresh.
        secondary(root,epoch=8,boundary=21)
        p.sms() if mode == "sms" else p.ack()
        req.end(CORE+"WrongState")
        lines, children = snapshot(f)
        assert lines[M2][2] > 1 and lines[M1][2] == 1 and path not in children
        assert not f.mm(M2,VOICE,"ListCalls") and not f.mm(M2,MSG,"List")
        own(f,M2,VOICE,"CreateCall",CORE+"InProgress","a{sv}",{"number":NUMBER})
        closed(f,p)


def active_crash(mode):
    with pair() as (f,p,_):
        path, req = submit(f,p,mode)
        p.ack()
        if mode == "voice":
            req.end()
            assert f.get(path,CALL,"State") == 1
        else:
            wait(lambda:f.get(path,USSD,"State")==2)
            p.ussd()
            req.end(("Menu",))
            assert f.get(path,USSD,"State") == 3
        closed(f,p)


def reject_and_release():
    with pair() as (f,p,_):
        path, req = submit(f,p,"voice")
        p.ack(2)
        req.end(CORE+"Failed")
        assert f.get(path,CALL,"State")==7 and f.get(path,CALL,"StateReason")==6
        assert not p.markers()
        other = f.mm(M1,VOICE,"CreateCall","a{sv}",{"number":NUMBER})
        first = Deferred(f,other,CALL,"Start")
        assert p.read(1,1) == NUMBER.encode()
        p.ack()
        first.end()
        own(f,M2,VOICE,"CreateCall",CORE+"InProgress","a{sv}",{"number":NUMBER})
        assert len(p.markers()) == 1
        end = Deferred(f,M1,VOICE,"DeleteCall","o",other)
        p.read(3,1)
        assert len(p.markers()) == 2
        p.ack()
        end.end()
        assert other not in snapshot(f)[1] and not p.markers()
        f.shutdown()
        f.start()
        assert not snapshot(f)[1]
        p.quiet()


def incoming(slot,modem):
    with pair() as (f,p,_):
        p.event(3,0x0202,seq=1,slot=slot,tag=0)
        assert p.read(7,slot)==b""
        row = bytes([1,0,0,1,0,5,0,len(NUMBER),0])+NUMBER.encode()
        p.event(2,0x0206,row,seq=2,slot=slot,tag=0)
        wait(lambda:f.mm(modem,VOICE,"ListCalls"))
        path, = f.mm(modem,VOICE,"ListCalls")
        wait(lambda:f.get(path,CALL,"Number")==NUMBER)
        assert f.get(path,CALL,"State")==3 and not p.markers()
        a=Deferred(f,path,CALL,"Accept")
        assert p.read(2,slot)==b""
        p.ack()
        a.end()
        assert f.get(path,CALL,"State")==3 and snapshot(f)[1][path]==(slot,1,True)
        own(f,path,CALL,"Accept",CORE+"InProgress")
        p.quiet()
        p.event(3,0x0205,b"\0\0\1\3",seq=3,tag=0)
        wait(lambda:f.get(path,CALL,"State")==4)
        assert snapshot(f)[1][path]==(slot,1,False) and p.markers()
        own(f,path,CALL,"Accept",CORE+"WrongState")
        end=Deferred(f,modem,VOICE,"DeleteCall","o",path)
        assert p.read(3,slot)==b""
        p.ack()
        end.end()
        assert not p.markers() and not f.mm(modem,VOICE,"ListCalls")
        assert [row[0] for row in p.log] == [7,2,3]


def authorization():
    with pair() as (f,p,root):
        path=draft(f,M1)
        def denied(name,modem,generation,target,method,args=()):
            own(f,MROOT,EXT,"Invoke",CORE+name,"otosav",modem,generation,target,method,args)
        denied("Unauthorized",M1,1,path,"Send")
        assert f.bus.request_name(OF,dbus.bus.NAME_FLAG_DO_NOT_QUEUE)==1
        denied("WrongState",M1,0,path,"Send")
        denied("WrongState",M1,2,path,"Send")
        denied("WrongState",M2,1,path,"Send")
        denied("InvalidArgs",M1,1,M2,"Cancel")
        denied("InvalidArgs",M1,1,path,"Send",[dbus.Boolean(True)])
        denied("InvalidArgs",M1,1,M1,"Create",[dbus.String(NUMBER)])
        denied("Unsupported",M1,1,M1,"Delete",[path])
        assert f.bus.release_name(OF)==1
        denied("Unauthorized",M1,1,path,"Send")
        secondary(root,epoch=8,boundary=21,cs=-1,ps=6,event=23)
        own(f,M2,VOICE,"CreateCall",CORE+"WrongState","a{sv}",{"number":NUMBER})
        assert snapshot(f)[0][M2][2] == 2
        assert not p.log and not p.markers()
        p.quiet()


if __name__=="__main__":
    if not __debug__: raise SystemExit(2)
    for mode in ("voice","sms","ussd"):
        unknown(mode)
        change_sim(mode)
    for mode in ("voice","ussd"):
        active_crash(mode)
    reject_and_release()
    for slot, modem in [(1,M1),(2,M2)]:
        incoming(slot,modem)
    authorization()
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), result="OFFLINE_PASS",
        physical="NOT_RUN", stale_generation=3, unknown=3, active_restart=2, incoming=2,
        refused_restarts=8, restart_submissions=0, clean_restart=1, authorization=1),
        sort_keys=True))
