"""Independent clients, actual pinned D18 handlers, synthetic transport only."""
import argparse
import contextlib
import hashlib
import json
from pathlib import Path
import subprocess
import sys
from typing import NamedTuple

import dbus

from bridge_provider import ACTIONS, NUMBER
from external_ofono import wait
from ofono_client import ARCHIVE_SHA256, clients
from ofono_view import modems, properties, refused, take
from private_fixture import CALL, MM, MROOT, MSG, OF, SMS, VOICE, fixture, launch, stop
from reference import Source
from runner import SYSROOT, command, executable

PROVIDER=Path(__file__).with_name("bridge_provider.py")
PROGRAM=executable("a22x-ofono-bridge")
ERR=OF+".Error."
FDO="org.freedesktop.DBus.Error."


class Recipe(NamedTuple):
    binary: Path = PROGRAM
    reference: str = "sms-ack"


def control(f,method,signature="",*args):
    return f.mm(MROOT,ACTIONS,method,signature,*args)


def stats(f):
    return {str(k):int(v) for k,v in control(f,"Stats").items()}


def plan(f,mode):
    control(f,"Plan","s",mode)


def resolve(f,mode):
    control(f,"Resolve","s",mode)


@contextlib.contextmanager
def pair(program=Recipe(),activation=None):
    with fixture(start=False,activatable=activation) as f:
        proc,ready=launch([sys.executable,"-B",PROVIDER,"--private-socket",str(f.socket),
                           "--reference",program.reference],f.environment)
        try:
            assert ready=="READY"
            owner=str(f.bus.get_name_owner(MM))
            args=command(program.binary)+["--private-socket",str(f.socket),"--mm-owner",owner,
                                   "--mm-pid",str(proc.pid),"--fixture-v1"]
            yield f,proc,args
        finally:
            stop(proc)


@contextlib.contextmanager
def bridge(f,args):
    proc,ready=launch(args,f.environment)
    try:
        assert ready=="READY" and f.bus.get_name_owner(OF)!=f.bus.get_name_owner(MM)
        yield proc
    finally:
        stop(proc)


def names(f):
    return {int(fields["Name"].split()[-1]):str(path) for path,fields in modems(f).items()}


def phone(slot):
    return MROOT+"/Modem/"+str(slot-1)


def client(f,scripts,name,*args):
    assert f.environment.get("DBUS_SYSTEM_BUS_ADDRESS")==f.address
    assert f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    result=subprocess.run([sys.executable,"-I","-B","-",*args],input=scripts[name],
                          env=f.environment,timeout=10,capture_output=True,check=True)
    return result.stdout.decode()


def declined(f,args,word):
    result=subprocess.run(args,env=f.environment,capture_output=True,text=True,timeout=10)
    assert result.returncode!=0 and result.stdout=="" and word in result.stderr,result.stderr
    assert not stats(f)


def admission(program):
    count=0
    with pair(program) as (f,proc,args):
        for reason in ("non-fixture","early-ack","legacy-route","wrong-version","wrong-slot","no-check"):
            plan(f,reason)
            declined(f,args,"Shape")
            count+=1
        plan(f,"")
        declined(f,args[:-1],"Usage")
        declined(f,args[:-2]+[str(proc.pid+1),"--fixture-v1"],"Owner")
        declined(f,args[:-4]+[str(f.bus.get_unique_name())]+args[-3:],"Owner")
        count+=3
        assert not f.bus.name_has_owner(OF)
        assert f.bus.request_name(OF,4)==1
        declined(f,args,"Conflict")
        count+=1
        assert f.bus.get_name_owner(OF)==f.bus.get_unique_name()
    for activation in (MM,OF):
        with pair(program,activation) as (f,_,args):
            declined(f,args,"Conflict")
            count+=1
    return count


def sent_events(f,radio,path,final):
    rows=take(f)
    events=[name for p,_,name,_,values in rows if p in (path,radio) and
            (name in ("MessageAdded","MessageRemoved") or values[0]=="State")]
    assert events==["MessageAdded","PropertyChanged","MessageRemoved"],events
    assert [values for p,_,name,_,values in rows if p==path and name=="PropertyChanged"]==[["State",final]]


def submitted(f,slot,count):
    wait(lambda:stats(f).get("submit"+str(slot),0)==count)


def messages(f,scripts):
    radios=names(f)
    assert set(radios)=={1,2}
    listed=client(f,scripts,"list-modems")
    for path in radios.values():
        assert path in listed
    assert "Status = registered" in listed and "Status = roaming" in listed
    for slot,radio in sorted(radios.items()):
        take(f)
        requested=slot==2
        path=client(f,scripts,"send-sms",radio,NUMBER,"synthetic",str(int(requested))).splitlines()[-1]
        assert path.startswith(radio+"/message_")
        submitted(f,slot,1)
        assert properties(f,radio,"MessageManager")["UseDeliveryReports"]==requested
        assert properties(f,path,"Message")["State"]=="pending"
        listing=client(f,scripts,"list-messages")
        assert path in listing and "State = pending" in listing
        refused(f,ERR+"AccessDenied",path,"Message","Cancel")
        refused(f,ERR+"InProgress",radios[3-slot],"MessageManager","SendMessage","ss",NUMBER,"another")
        current=f.mm(phone(slot),MSG,"List")[-1]
        assert f.get(current,SMS,"State")==4
        assert f.get(current,SMS,"DeliveryReportRequest")==requested
        assert f.get(current,SMS,"DeliveryState")==0x100
        assert f.of(radios[3-slot],"MessageManager","GetMessages")==[]
        resolve(f,"ok" if slot==1 else "negative")
        wait(lambda:not f.of(radio,"MessageManager","GetMessages"))
        sent_events(f,radio,path,"sent" if slot==1 else "failed")
        assert f.get(current,SMS,"State")== (5 if slot==1 else 0)
        assert f.get(current,SMS,"DeliveryState")==0x100
        refused(f,FDO+"UnknownObject",path,"Message","GetProperties")
    result=stats(f)
    assert result["Create"]==result["Send"]==2
    assert result["submit1"]==result["submit2"]==1
    for number,text in [("","text"),("++12","text"),("123abc","text"),(NUMBER,"")]:
        refused(f,ERR+"InvalidArguments",radios[1],"MessageManager","SendMessage","ss",number,text)
    assert stats(f)==result
    for slot,radio in sorted(radios.items()):
        take(f)
        before=stats(f)["List"]
        path=control(f,"Incoming","ys",slot,"receiving")
        wait(lambda:stats(f)["List"]>before)
        assert not any(name=="IncomingMessage" for _,_,name,_,_ in take(f))
        control(f,"Step","os",path,"received")
        control(f,"Step","os",path,"repeat")
        rows=wait(lambda:take(f))
        assert [(p,info[0],info[1]["Sender"]) for p,_,name,_,info in rows if name=="IncomingMessage"]==[(radio,"synthetic",NUMBER)]
        control(f,"Step","os",path,"repeat")
        assert not any(name=="IncomingMessage" for _,_,name,_,_ in take(f))
    return {key:result[key] for key in ("Create","Send","submit1","submit2")}


def revoke(f):
    radio=names(f)[1]
    before=stats(f)
    for reason in ("non-fixture","early-ack","legacy-route","wrong-version","wrong-slot","no-check"):
        plan(f,reason)
        refused(f,ERR+"NotAvailable",radio,"MessageManager","SendMessage","ss",NUMBER,"synthetic")
        refused(f,ERR+"NotAvailable",radio,"VoiceCallManager","Dial","ss",NUMBER,"default")
    plan(f,"")
    assert before==stats(f)


def generation(f):
    old=names(f)[2]
    take(f)
    plan(f,"after-sms")
    refused(f,ERR+"NotAvailable",old,"MessageManager","SendMessage","ss",NUMBER,"synthetic")
    wait(lambda:names(f)[2]!=old)
    assert stats(f)["Create"]==1 and not stats(f).get("Send")
    refused(f,FDO+"UnknownObject",old,"MessageManager","SendMessage","ss",NUMBER,"synthetic")
    fresh=names(f)[2]
    assert [member for _,_,member,_,_ in take(f) if member.startswith("Modem")]==["ModemRemoved","ModemAdded"]
    path=f.of(fresh,"MessageManager","SendMessage","ss",NUMBER,"synthetic")
    submitted(f,2,1)
    plan(f,"replace2")
    wait(lambda:names(f)[2]!=fresh)
    rows=take(f)
    assert [entry[2] for entry in rows]==["MessageAdded","PropertyChanged","MessageRemoved","ModemRemoved","ModemAdded"]
    assert rows[1][0]==path and rows[1][4]==["State","failed"]
    resolve(f,"ok")
    assert not any(name=="MessageAdded" or values[0]=="State" for _,_,name,_,values in take(f))
    assert stats(f)["submit2"]==1 and stats(f)["Send"]==1


def restart(program):
    with pair(program) as (f,backend,args):
        with bridge(f,args) as first:
            radio=names(f)[1]
            path=f.of(radio,"MessageManager","SendMessage","ss",NUMBER,"synthetic")
            submitted(f,1,1)
            first.kill()
            first.wait(timeout=5)
        with bridge(f,args):
            assert f.of(radio,"MessageManager","GetMessages")==[]
            refused(f,FDO+"UnknownObject",path,"Message","GetProperties")
            refused(f,ERR+"InProgress",radio,"MessageManager","SendMessage","ss",NUMBER,"synthetic")
            assert stats(f)["Create"]==stats(f)["Send"]==stats(f)["submit1"]==1
            resolve(f,"timeout")
            refused(f,ERR+"NotAvailable",radio,"MessageManager","SendMessage","ss",NUMBER,"synthetic")
        with bridge(f,args) as final:
            refused(f,ERR+"NotAvailable",radio,"MessageManager","SendMessage","ss",NUMBER,"synthetic")
            assert stats(f)["Create"]==stats(f)["Send"]==stats(f)["submit1"]==1
            backend.terminate()
            backend.wait(timeout=5)
            assert final.wait(timeout=5)!=0
            assert not f.bus.name_has_owner(OF)


def call_events(f,radio,path,expected):
    rows=take(f)
    assert expected[-1] == "disconnected"
    initial=rows[0][4][1]
    assert initial["Name"]=="" and "StartTime" not in initial
    middle=[(path,"PropertyChanged") for _ in expected[:-1]]
    if "active" in expected:
        middle.append((path,"PropertyChanged"))
        stamp,=[v[1] for _,_,name,_,v in rows if name=="PropertyChanged" and v[0]=="StartTime"]
        assert stamp.endswith("+0000") and len(stamp)==24
    assert [(p,member) for p,_,member,_,_ in rows]==(
        [(radio,"CallAdded")]+middle+
        [(path,"DisconnectReason"),(path,"PropertyChanged"),(radio,"CallRemoved")])
    assert rows[-3][4]==["local"]
    assert [values[1] for _,_,name,_,values in rows if name=="PropertyChanged" and values[0]=="State"]==expected
    assert rows[-1][4]==[path] and rows[0][4][0]==path


def voice(f,scripts):
    radios=names(f)
    for slot,radio in sorted(radios.items()):
        other=radios[3-slot]
        assert OF+".VoiceCallManager" in properties(f,radio,"Modem")["Interfaces"]
        assert not f.of(radio,"VoiceCallManager","GetCalls")
        before=stats(f)
        for args,why in [(("abc","default"),"InvalidArguments"),(("12 34","default"),"InvalidArguments"),
                         ((NUMBER,"hidden"),"InvalidArguments"),((NUMBER,"enabled"),"NotImplemented")]:
            refused(f,ERR+why,radio,"VoiceCallManager","Dial","ss",*args)
        assert before==stats(f)
        take(f)
        path=client(f,scripts,"dial-number",radio,NUMBER,"default").splitlines()[-1]
        assert path.startswith(radio+"/voicecall") and path in client(f,scripts,"list-calls")
        assert properties(f,path,"VoiceCall")["State"]=="dialing"
        assert not f.of(other,"VoiceCallManager","GetCalls")
        current=f.mm(phone(slot),VOICE,"ListCalls")[-1]
        assert f.get(current,CALL,"State")==1
        refused(f,ERR+"InProgress",other,"VoiceCallManager","Dial","ss",NUMBER,"default")
        refused(f,ERR+"NotAvailable",path,"VoiceCall","Answer")
        f.of(other,"VoiceCallManager","HangupAll")
        assert f.get(current,CALL,"State")==1
        control(f,"Step","os",current,"alerting")
        wait(lambda:properties(f,path,"VoiceCall")["State"]=="alerting")
        client(f,scripts,"hangup-call",path)
        assert f.get(current,CALL,"State")==7
        assert f.of(radio,"VoiceCallManager","GetCalls")==[]
        call_events(f,radio,path,["alerting","disconnected"])
        refused(f,FDO+"UnknownObject",path,"VoiceCall","Hangup")

        incoming=control(f,"Incoming","ys",slot,"call")
        path=wait(lambda:f.of(radio,"VoiceCallManager","GetCalls"))[0][0]
        assert "incoming" in client(f,scripts,"answer-calls")
        assert properties(f,path,"VoiceCall")["State"]=="incoming"
        refused(f,ERR+"InProgress",path,"VoiceCall","Answer")
        control(f,"Step","os",incoming,"active")
        wait(lambda:properties(f,path,"VoiceCall")["State"]=="active")
        client(f,scripts,"hangup-call",path)
        call_events(f,radio,path,["active","disconnected"])
    result=stats(f)
    assert result["Start"]==result["CreateCall"]==result["Accept"]==2
    assert result["Hangup"]==4 and not result.get("unsupported")
    for slot in ("1","2"):
        assert result["dial"+slot]==result["answer"+slot]==1 and result["hangup"+slot]==2
    return {key:value for key,value in result.items() if key!="ListCalls"}


def voice_generation(program):
    with pair(program) as (f,_,args), bridge(f,args):
        old=names(f)[2]
        plan(f,"after-call")
        refused(f,ERR+"NotAvailable",old,"VoiceCallManager","Dial","ss",NUMBER,"default")
        wait(lambda:names(f)[2]!=old)
        assert stats(f)["CreateCall"]==1 and not stats(f).get("Start")
        assert not f.of(names(f)[2],"VoiceCallManager","GetCalls")
        refused(f,FDO+"UnknownObject",old,"VoiceCallManager","Dial","ss",NUMBER,"default")
        assert not stats(f).get("dial2")
    with pair(program) as (f,_,args), bridge(f,args):
        old=names(f)[1]
        call=control(f,"Incoming","ys",1,"call")
        path=wait(lambda:f.of(old,"VoiceCallManager","GetCalls"))[0][0]
        plan(f,"replace1")
        wait(lambda:names(f)[1]!=old)
        assert not f.of(names(f)[1],"VoiceCallManager","GetCalls")
        refused(f,FDO+"UnknownObject",path,"VoiceCall","Answer")
        assert f.get(call,CALL,"State")==3 and not stats(f).get("Accept")


def voice_restart(program):
    with pair(program) as (f,_,args):
        with bridge(f,args) as first:
            radio=names(f)[1]
            dial=f.of(radio,"VoiceCallManager","Dial","ss",NUMBER,"default")
            assert stats(f)["dial1"]==1
            first.kill()
            first.wait(timeout=5)
        with bridge(f,args) as second:
            resumed,=f.of(radio,"VoiceCallManager","GetCalls")
            assert resumed[0]!=dial and resumed[1]["State"]=="dialing"
            refused(f,FDO+"UnknownObject",dial,"VoiceCall","Hangup")
            assert stats(f)["CreateCall"]==stats(f)["Start"]==1
            f.of(resumed[0],"VoiceCall","Hangup")
            other=names(f)[2]
            current=control(f,"Incoming","ys",2,"call")
            incoming=wait(lambda:f.of(other,"VoiceCallManager","GetCalls"))[0][0]
            f.of(incoming,"VoiceCall","Answer")
            assert stats(f)["answer2"]==1
            second.kill()
            second.wait(timeout=5)
        with bridge(f,args):
            resumed,=f.of(other,"VoiceCallManager","GetCalls")
            assert resumed[0]!=incoming and resumed[1]["State"]=="incoming"
            refused(f,ERR+"InProgress",resumed[0],"VoiceCall","Answer")
            control(f,"Step","os",current,"active")
            wait(lambda:properties(f,resumed[0],"VoiceCall")["State"]=="active")
            f.of(other,"VoiceCallManager","HangupAll")
            assert not f.of(other,"VoiceCallManager","GetCalls")
            result=stats(f)
            assert result["dial1"]==result["answer2"]==result["hangup1"]==result["hangup2"]==1


def pending_release(program):
    # A release before the Answer state change is permitted only with a
    # binding-aware owner that distinguishes the terminal command.
    for slot in (1,2):
        with pair(program) as (f,_,args):
            with bridge(f,args) as first:
                radio=names(f)[slot]
                current=control(f,"Incoming","ys",slot,"call")
                path=wait(lambda:f.of(radio,"VoiceCallManager","GetCalls"))[0][0]
                f.of(path,"VoiceCall","Answer")
                assert f.get(current,CALL,"State")==3
                if program.reference!="release-ack":
                    refused(f,ERR+"InProgress",path,"VoiceCall","Hangup")
                    assert not stats(f).get("Hangup")
                    continue
                plan(f,"revoke-release")
                refused(f,ERR+"NotImplemented",path,"VoiceCall","Hangup")
                assert not stats(f).get("Hangup")
                plan(f,"")
                if slot==1:
                    f.of(path,"VoiceCall","Hangup")
                    assert f.get(current,CALL,"State")==7
                    assert stats(f)["answer1"]==stats(f)["hangup1"]==1
                    continue
                first.kill()
                first.wait(timeout=5)
            with bridge(f,args):
                path,fields=f.of(radio,"VoiceCallManager","GetCalls")[0]
                assert fields["State"]=="incoming"
                refused(f,ERR+"InProgress",path,"VoiceCall","Answer")
                plan(f,"uncertain-hangup")
                refused(f,ERR+"Failed",radio,"VoiceCallManager","HangupAll")
                refused(f,ERR+"InProgress",path,"VoiceCall","Hangup")
                assert f.get(current,CALL,"State")==3
                assert stats(f)["answer2"]==stats(f)["hangup2"]==1
            with bridge(f,args):
                path,fields=f.of(radio,"VoiceCallManager","GetCalls")[0]
                assert fields["State"]=="incoming"
                refused(f,ERR+"InProgress",path,"VoiceCall","Hangup")
                assert stats(f)["Hangup"]==stats(f)["hangup2"]==1
                control(f,"Step","os",current,"ended")
                wait(lambda:not f.of(radio,"VoiceCallManager","GetCalls"))


def capabilities(program):
    with pair(program) as (f,_,args):
        for setting,want,missing in [("sms-only","MessageManager","VoiceCallManager"),
                                     ("voice-only","VoiceCallManager","MessageManager")]:
            plan(f,setting)
            with bridge(f,args):
                for radio,fields in modems(f).items():
                    assert OF+"."+want in fields["Interfaces"]
                    assert OF+"."+missing not in fields["Interfaces"]
                    refused(f,FDO+"UnknownInterface",radio,missing,"GetProperties")


def main():
    if not __debug__:
        raise SystemExit("test requires assertions")
    parser=argparse.ArgumentParser()
    parser.add_argument("archive",type=Path)
    parser.add_argument("--debug-binary",action="store_true")
    parser.add_argument("--reference",choices=("sms-ack","voice-ack","release-ack"),default="sms-ack")
    args=parser.parse_args()
    scripts=clients(args.archive,ussd=True)
    binary=PROGRAM if not args.debug_binary else PROGRAM.parent.parent/"debug"/PROGRAM.name
    program=Recipe(binary,args.reference)
    digest=hashlib.sha256(binary.read_bytes()).hexdigest()
    refused_count=admission(program)
    with pair(program) as (f,_,launch_args), bridge(f,launch_args):
        revoke(f)
        result=messages(f,scripts)
    with pair(program) as (f,_,launch_args), bridge(f,launch_args):
        generation(f)
    restart(program)
    with pair(program) as (f,_,launch_args), bridge(f,launch_args):
        calls=voice(f,scripts)
    voice_generation(program)
    voice_restart(program)
    pending_release(program)
    capabilities(program)
    from bridge_ussd import exercise
    ussd=exercise(program,scripts)
    assert hashlib.sha256(binary.read_bytes()).hexdigest()==digest
    print(json.dumps(dict(result="OFFLINE_PASS",source=Source(args.reference,git_snapshot=True).evidence(),
        qemu_user=bool(SYSROOT),program_sha256=digest,archive_sha256=ARCHIVE_SHA256,
        independent_clients=sorted(scripts),sms=result,voice=calls,ussd=ussd,
        between_create_start=0,restart_redials=0,restart_duplicate_accepts=0,
        pending_release_supported=args.reference=="release-ack",repeat_releases=0,
        incoming_deduplicated=2,admission_refusals=refused_count,between_create_send=0,
        retired_submission_retries=0,restart_resubmissions=0,physical="NOT_RUN"),indent=2))


if __name__=="__main__":
    main()
