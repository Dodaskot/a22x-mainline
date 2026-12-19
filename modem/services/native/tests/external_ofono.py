"""Qualify a pinned working Python oFono process above a Rust MM-only owner.

No application talks to the host bus. The opt-in pairing pins both the
unique name and process ID on a private fixture.
"""
import argparse
import contextlib
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time

import dbus

from private_fixture import CALL,MM,MROOT,MSG,OF,OM,PROGRAM,SMS,TEST,VOICE,fixture
from reference import Source

OFONO_SHA = "88060b90b3433674d8eee48c89300c1dda1735ef590562d4a48c65969fc0b5ce"
OFONO_VOICE_ACK_SHA = "d5bec35656471cd5f57f981d9c07d2cda594e91cd601e8fc155128cf9e9ab853"
OFONO_FILE = Path("a22x-modem/a22x-ofono.py")
NUMBER = "00000001"


def wait(test, seconds=10):
    deadline=time.monotonic()+seconds
    while time.monotonic() < deadline:
        value=test()
        if value:
            return value
        time.sleep(.01)
    raise TimeoutError("expected private fixture state was not observed")


@contextlib.contextmanager
def process(f,source,prepared=None,*,expect_empty=True,expected_sha=OFONO_SHA):
    script=f.socket.parent/"adapter.py"
    if prepared is None:
        script.write_bytes(source.read(OFONO_FILE,expected_sha))
    elif script!=prepared or hashlib.sha256(script.read_bytes()).hexdigest()!=expected_sha:
        raise ValueError("unqualified oFono adapter")
    env=dict(f.environment,A22X_OFONO_BUS=f.address)
    proc=subprocess.Popen([sys.executable,"-B",script],env=env,stdout=subprocess.DEVNULL,
                          stderr=subprocess.PIPE,text=True)
    try:
        def running():
            if proc.poll() is not None:
                raise RuntimeError("Python adapter failed to start")
            return f.bus.name_has_owner(OF)
        wait(running)
        owner=str(f.bus.get_name_owner(OF))
        if expect_empty:
            assert f.of("/","Manager","GetModems")==[]
        yield proc,owner
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
        proc.stderr.close()


def declined(f,args,word):
    result = subprocess.run(f.command+args,env=f.environment,capture_output=True,text=True,timeout=10)
    assert result.returncode!=0 and word in result.stderr, (result.returncode,result.stderr)
    assert not f.bus.name_has_owner(MM) and not f.bus.name_has_owner(TEST)


def enumerate_radios(f):
    modems = f.of("/","Manager","GetModems")
    if len(modems)!=2:
        return None
    status={}
    for path,fields in modems:
        assert OF+".MessageManager" in fields["Interfaces"]
        assert OF+".VoiceCallManager" in fields["Interfaces"]
        state=f.of(path,"NetworkRegistration","GetProperties")
        assert state["Technology"]=="lte"
        status[str(state["Status"])]=str(path)
    return status


def exercise(f,peers=None):
    current=wait(lambda:enumerate_radios(f))
    assert set(current)=={"registered","roaming"}
    mapped={1:current["registered"],2:current["roaming"]}
    metadata=f.get(MROOT,"org.a22x.Telephony1","Lines")
    devices={v["PhysicalSlot"]:p for p,v in metadata.items()}
    assert len(devices)==2
    if peers:
        assert all(v["OfonoPath"]=="/" for v in metadata.values())
        assert f.bus.get_name_owner(MM)!=f.bus.get_name_owner(OF)
        assert f.bus.get_name_owner(OF)==peers[1]
        try:
            f.call(MM,"/",OF+".Manager","GetModems")
        except dbus.DBusException as error:
            assert error.get_dbus_name()=="org.freedesktop.DBus.Error.UnknownInterface"
        else:
            raise AssertionError("unintended second oFono frontend")
    else:
        assert all(v["OfonoPath"]==mapped[v["PhysicalSlot"]] for v in metadata.values())
        assert f.bus.get_name_owner(MM)==f.bus.get_name_owner(OF)
    f.take()
    for slot,generation in ((1,8),(2,14)):
        modem=devices[slot]
        radio=mapped[slot]
        other=devices[3-slot]
        f.expect(slot,generation,"dial")
        call=f.of(radio,"VoiceCallManager","Dial","ss",NUMBER,"default")
        assert call.startswith(radio+"/")
        mmcall,=f.mm(modem,VOICE,"ListCalls")
        assert f.get(mmcall,CALL,"State")==1 and f.mm(other,VOICE,"ListCalls")==[]
        f.expect(slot,generation,"hangup")
        f.of(call,"VoiceCall","Hangup")
        assert f.get(mmcall,CALL,"State")==7
        f.mm(modem,VOICE,"DeleteCall","o",mmcall)
        wait(lambda:not f.of(radio,"VoiceCallManager","GetCalls"))

        f.expect(slot,generation,"send","pending")
        message=f.of(radio,"MessageManager","SendMessage","ss",NUMBER,"synthetic")
        assert message.startswith(radio+"/")
        _,serial=wait(lambda:f.test("Stats") if f.test("Stats")[1] else None)
        sms,=f.mm(modem,MSG,"List")
        assert f.get(sms,SMS,"State")==4 and f.mm(other,MSG,"List")==[]
        assert f.of(message,"Message","GetProperties")["State"]=="pending"
        f.test("Resolve","ts",serial,"ok" if slot==1 else "reject")
        wait(lambda:not f.of(radio,"MessageManager","GetMessages"))
        assert f.get(sms,SMS,"State")== (5 if slot==1 else 0)
        f.mm(modem,MSG,"Delete","o",sms)
        events=f.take()
        final=[args[1] for path,iface,name,_,args in events if path==message and
               iface==OF+".Message" and name=="PropertyChanged" and args[0]=="State"]
        assert final==["sent" if slot==1 else "failed"],final
        assert sum(name=="MessageAdded" and path==radio for path,_,name,_,_ in events)==1
    assert f.test("Stats")== (6,0)
    assert f.test("SmsCounts")== ((2,2,2) if peers else (0,0,2))


def multipart(f,archive):
    from ofono_client import clients
    script=clients(archive)["send-sms"]
    assert f.environment.get("DBUS_SYSTEM_BUS_ADDRESS")==f.address
    assert f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    current=enumerate_radios(f)
    devices={v["PhysicalSlot"]:p for p,v in f.get(MROOT,"org.a22x.Telephony1","Lines").items()}
    assert f.test("SmsProgress")== (2,0,0,0)
    for slot,generation,status,text in ((1,8,"registered","a"*307),(2,14,"roaming","ї"*135)):
        radio=current[status]
        f.expect(slot,generation,"send","events")
        result=subprocess.run([sys.executable,"-I","-B","-",radio,NUMBER,text,str(slot-1)],
                        input=script,env=f.environment,capture_output=True,timeout=10)
        assert result.returncode==0
        message=result.stdout.decode().splitlines()[-1]
        assert message.startswith(radio+"/")
        wait(lambda:f.test("SmsProgress")[2]==1)
        count,serial=f.test("Stats")
        assert count==5+slot and f.test("SmsPhase")== (slot,10)
        f.test("SmsEvidence","tyttsy",serial,slot,generation,1,"centre",0)
        assert f.test("SmsPhase")== (slot,1)
        sms,=f.mm(devices[slot],MSG,"List")
        assert bool(f.get(sms,SMS,"DeliveryReportRequest"))==(slot==2)
        for part in (1,2,3):
            assert f.test("SmsProgress")== (2+3*(slot-1)+part,serial,part,3)
            assert f.of(message,"Message","GetProperties")["State"]=="pending"
            assert f.get(sms,SMS,"State")==4
            assert f.get(sms,SMS,"MessageReference")==0
            f.test("SmsEvidence","tyttsy",serial,slot,generation,part+1,"accepted",100+part)
        wait(lambda:not f.of(radio,"MessageManager","GetMessages"))
        assert f.get(sms,SMS,"State")==5
        assert f.get(sms,SMS,"DeliveryState")==0x100
        assert f.get(sms,SMS,"MessageReference")==103
        f.mm(devices[slot],MSG,"Delete","o",sms)
    assert f.test("Stats")== (8,0)
    assert f.test("SmsProgress")== (8,0,0,0)
    assert f.test("SmsCounts")== (4,4,4)


def main():
    if not __debug__:
        raise SystemExit("use Python without -O")
    parser=argparse.ArgumentParser()
    parser.add_argument("--reference",choices=("candidate","voice-ack","release-ack"),default="candidate")
    parser.add_argument("--archive",type=Path)
    opts=parser.parse_args()
    source=Source(opts.reference,git_snapshot=True)
    adapter_sha=OFONO_SHA if opts.reference=="candidate" else OFONO_VOICE_ACK_SHA
    if opts.archive and adapter_sha==OFONO_SHA:
        parser.error("the candidate 88060b90 does not implement UseDeliveryReports")
    digest=hashlib.sha256(PROGRAM.read_bytes()).hexdigest()
    with fixture(start=False) as f, process(f,source,expected_sha=adapter_sha) as (proc,owner):
        selected=["--mm-for-ofono",owner,str(proc.pid)]
        declined(f,[],"bus conflict")
        declined(f,["--mm-for-ofono",owner,str(proc.pid+1)],"unexpected peer process")
        declined(f,["--mm-for-ofono",str(f.bus.get_unique_name()),str(proc.pid)],"unexpected peer owner")
        assert f.bus.get_name_owner(OF)==owner
        f.command+=selected
        f.start()
        f.line(1,8,"home")
        f.line(2,14,"roaming")
        exercise(f,(proc,owner))
        if opts.archive:
            multipart(f,opts.archive)
        # Losing the MM owner must withdraw old oFono objects. A fresh backend
        # can attach to that same explicitly configured, empty adapter.
        old=f.bus.get_name_owner(MM)
        f.shutdown()
        wait(lambda:not f.of("/","Manager","GetModems"))
        f.start()
        assert old!=f.bus.get_name_owner(MM)
        f.line(1,9,"home")
        f.line(2,15,"roaming")
        wait(lambda:enumerate_radios(f))
        assert f.test("Stats")== (0,0) and f.test("SmsCounts")== (0,0,0)
        proc.terminate()
        proc.wait(timeout=5)
        assert f.service.wait(timeout=5)!=0
        assert not f.bus.name_has_owner(MM) and not f.bus.name_has_owner(OF)
    assert hashlib.sha256(PROGRAM.read_bytes()).hexdigest()==digest
    print(json.dumps(dict(result="OFFLINE_PASS",provider_sha256=digest,adapter_sha256=adapter_sha,
                        backend="private Rust MM",frontend="Python oFono",slots=2,
                        submissions=8 if opts.archive else 6,sms_counts=[4,4,4] if opts.archive else [2,2,2],
                        multipart_parts=6 if opts.archive else 0,resubmissions=0,
                        centre_lookups=2 if opts.archive else 0,
                        refused_peers=3,peer_loss="stopped",physical="NOT_RUN"),sort_keys=True))


if __name__=="__main__":
    main()
