"""Client parity on one isolated bus and the actual Rust owner pair."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import dbus

from staged import (M1, M2, MROOT, MM, OF, EXT, PROGRAM, SYSROOT, adapter, client, script_output,
                    secondary, sha, snapshot, wait, refused)
from io_fixture import NUMBER, CENTRE, USSD, VOICE, CALL, MSG, SMS, Deferred, pair, pump
from qualify import own, signals
from ofono_client import clients
from bridge_ussd import interactive, finish

CORE = MM+".Error.Core."


def draft(f, modem, text="synthetic"):
    return f.mm(modem,MSG,"Create","a{sv}",{
        "number":NUMBER,"text":text,"data":dbus.ByteArray(b""),
        "delivery-report-request":True,
        "validity":dbus.Struct((dbus.UInt32(1),dbus.UInt32(635040, variant_level=1)),signature="uv")})


def calls(f,p,slot,modem,peer):
    path=f.mm(modem,VOICE,"CreateCall","a{sv}",{"number":NUMBER})
    assert f.mm(modem,VOICE,"ListCalls")==[path] and not f.mm(peer,VOICE,"ListCalls")
    assert snapshot(f)[1][path]==(slot,1,False) and f.get(path,CALL,"State")==0
    own(f,peer,VOICE,"DeleteCall",CORE+"InvalidArgs","o",path)
    p.quiet()
    start=Deferred(f,path,CALL,"Start")
    assert p.read(1,slot)==NUMBER.encode()
    assert snapshot(f)[1][path]==(slot,1,True)
    own(f,path,CALL,"Start",CORE+"InProgress")
    start.waiting()
    p.event(1,gen=99)
    p.event(1,slot=3-slot)
    p.event(1,tag=p.tag+1)
    p.quiet()
    start.waiting()
    p.ack()
    start.end()
    assert f.get(path,CALL,"State")==1 and snapshot(f)[1][path]==(slot,1,True)
    f.mm(path,CALL,"Start")
    p.quiet()
    p.event(3,0x0205,b"\0\0\1\3",seq=1,tag=0)
    wait(lambda:f.get(path,CALL,"State")==4)
    assert snapshot(f)[1][path]==(slot,1,False)
    assert p.markers()
    own(f,path,CALL,"Start",CORE+"WrongState")
    p.quiet()
    end=Deferred(f,path,CALL,"Hangup")
    p.read(3,slot)
    assert snapshot(f)[1][path]==(slot,1,True)
    p.ack()
    end.end()
    assert f.get(path,CALL,"State")==7
    f.mm(path,CALL,"Hangup")
    f.mm(modem,VOICE,"DeleteCall","o",path)
    assert not f.mm(modem,VOICE,"ListCalls")
    assert not p.markers()


def sms(f,p):
    first=draft(f,M1,"a"*161)
    second=draft(f,M2)
    for modem,message in ((M1,first),(M2,second)):
        assert f.get(message,SMS,"Storage")==0
        assert f.get(modem,MSG,"DefaultStorage")==0
        assert not f.get(modem,MSG,"SupportedStorages")
    assert f.get(second,SMS,"State")==0
    assert f.get(second,SMS,"Validity")== (1,635040)
    assert f.get(second,SMS,"DeliveryReportRequest")
    assert f.get(second,SMS,"DeliveryState")==0x100
    p.quiet()
    a=Deferred(f,first,SMS,"Send")
    p.lookup(1)
    data=p.read(5,1,part=1,total=2)
    assert data.startswith(CENTRE[:4]) and data[4]&0x60==0x60
    b=Deferred(f,second,SMS,"Send")
    wait(lambda:f.get(second,SMS,"State")==4)
    for slot,m,s in [(1,M1,first),(2,M2,second)]:
        lines,children=snapshot(f)
        assert lines[m][3]==87 and children[s]==(slot,1,True)
        own(f,s,SMS,"Send",CORE+"InProgress")
        own(f,m,MSG,"Delete",CORE+"InProgress","o",s)
    p.quiet()
    a.waiting()
    b.waiting()
    p.sms()
    p.read(5,1,part=2,total=2)
    a.waiting()
    p.sms()
    a.end()
    p.lookup(2)
    p.read(5,2,part=1,total=1)
    b.waiting()
    p.sms(reject=True)
    b.end(CORE+"Failed")
    p.quiet()
    assert not p.markers()
    for m,s,state,reference in [(M1,first,5,45),(M2,second,0,0)]:
        assert f.get(s,SMS,"State")==state and f.get(s,SMS,"MessageReference")==reference
        assert f.get(s,SMS,"DeliveryState")==0x100
        assert snapshot(f)[0][m][3]==71
        own(f,s,SMS,"Send",CORE+"WrongState")
        f.mm(m,MSG,"Delete","o",s)


def ussd(f,p,slot,modem):
    assert f.get(modem,USSD,"State")==1
    a=Deferred(f,modem,USSD,"Initiate","s","*123#")
    frame=p.read(6,slot)
    assert len(frame)==185 and frame[0]==1
    a.waiting()
    p.ack()
    wait(lambda:f.get(modem,USSD,"State")==2)
    assert snapshot(f)[0][modem][3]==79
    a.waiting()
    p.ussd()
    a.end(("Menu",))
    assert f.get(modem,USSD,"State")==3
    r=Deferred(f,modem,USSD,"Respond","s","1")
    assert p.read(6,slot)[0]==2
    p.ack()
    wait(lambda:f.get(modem,USSD,"State")==2)
    p.ussd(False)
    r.end(("Done",))
    assert f.get(modem,USSD,"State")==1 and snapshot(f)[0][modem][3]==71
    assert not p.markers()


def direct():
    with pair() as (f,p,_):
        assert [snapshot(f)[0][m][3] for m in (M1,M2)]==[71,71]
        for slot,m,other in [(1,M1,M2),(2,M2,M1)]:
            calls(f,p,slot,m,other)
            ussd(f,p,slot,m)
        sms(f,p)
        frames=signals(f)
        for iface,member,signature in [(VOICE,"CallAdded","o"),(VOICE,"CallDeleted","o"),
                                        (CALL,"StateChanged","iiu"),(MSG,"Added","ob"),(MSG,"Deleted","o")]:
            assert any(row[1:]==(iface,member,signature) for row in frames)
        assert not snapshot(f)[1]
        return len(p.log)


def process(f,scripts,name,*argv):
    assert f.environment["DBUS_SESSION_BUS_ADDRESS"]==f.environment["DBUS_SYSTEM_BUS_ADDRESS"]==f.address
    assert f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    return subprocess.Popen([sys.executable,"-IB","-c",scripts[name].decode(),*argv],
                            env=f.environment,stdin=subprocess.PIPE,stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE,text=True)


def via_owner(options):
    scripts=clients(options.ofono,ussd=True)
    with pair() as (f,p,_), adapter(f,options.owner_dir) as owner:
        listing=client(f,scripts,"list-modems")
        assert listing.count("[ org.ofono.MessageManager ]")==2
        assert listing.count("[ org.ofono.VoiceCallManager ]")==2
        for slot,modem in [(1,M1),(2,M2)]:
            radio=script_output(f)[f"A22x SIM {slot}"]
            own(f,MROOT,EXT,"Invoke",CORE+"Unauthorized","otosav",modem,1,modem,"Cancel",[])
            with process(f,scripts,"dial-number",radio,NUMBER,"default") as proc:
                assert p.read(1,slot)==NUMBER.encode()
                p.ack()
                path=finish(proc).splitlines()[-1]
            assert path.startswith(radio+"/voicecall") and path in client(f,scripts,"list-calls")
            p.event(3,0x0205,b"\0\0\1\3",seq=1,tag=0)
            wait(lambda:f.of(path,"VoiceCall","GetProperties")["State"]=="active")
            with process(f,scripts,"hangup-call",path) as proc:
                p.read(3,slot)
                p.ack()
                finish(proc)
            wait(lambda:not f.of(radio,"VoiceCallManager","GetCalls"))
            sms_path=client(f,scripts,"send-sms",radio,NUMBER,"synthetic",str(slot-1)).splitlines()[-1]
            assert sms_path.startswith(radio+"/message_")
            p.lookup(slot)
            p.read(5,slot,part=1,total=1)
            assert sms_path in client(f,scripts,"list-messages")
            current=f.mm(modem,MSG,"List")[-1]
            assert f.get(current,SMS,"State")==4
            assert bool(f.get(current,SMS,"DeliveryReportRequest"))==(slot==2)
            p.sms()
            wait(lambda:f.get(current,SMS,"State")==5)
            wait(lambda:not f.of(radio,"MessageManager","GetMessages"))
            assert f.get(current,SMS,"DeliveryState")==0x100
            with interactive(f,scripts,"initiate-ussd",radio,"*123#") as proc:
                assert p.read(6,slot)[0]==1
                p.ack()
                wait(lambda:f.get(modem,USSD,"State")==2)
                p.ussd()
                wait(lambda:f.get(modem,USSD,"State")==3)
                proc.stdin.write("1\n")
                proc.stdin.flush()
                assert p.read(6,slot)[0]==2
                p.ack()
                wait(lambda:f.get(modem,USSD,"State")==2)
                p.ussd(False)
                output=finish(proc)
                assert "USSD: Menu" in output and "Done" in output
            assert not p.markers()
            p.quiet()
        assert owner.poll() is None
        return len(p.log)


if __name__=="__main__":
    if not __debug__: raise SystemExit(2)
    parser=argparse.ArgumentParser()
    parser.add_argument("--owner-dir",type=Path,required=True)
    parser.add_argument("--ofono",type=Path,required=True)
    options=parser.parse_args()
    print(json.dumps(dict(direct=direct(),via_owner=via_owner(options),result="OFFLINE_PASS",program=sha(PROGRAM),qemu=bool(SYSROOT),
                          physical="NOT_RUN"),sort_keys=True))
