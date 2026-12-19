"""Pin a staged D18 owner and oFono by Git object and exact blob hashes.

Run the real Python adapter over the isolated D18 fixture. Diagnostic data
consist only of hashes, states, counts and fixed D-Bus error names.
"""
import argparse
import contextlib
import json
from pathlib import Path
import re
import subprocess
import sys

import dbus
from gi.repository import GLib

from bridge_provider import ActiveProvider, NUMBER
from external_ofono import OFONO_FILE, process, wait
from ofono_bridge import control, names, phone, properties, resolve, stats, submitted
from ofono_client import ARCHIVE_SHA256, clients
from ofono_view import change, modems
from private_fixture import MSG, SMS, fixture, launch, stop
from reference import SOURCES, Snapshot, Source

HERE=Path(__file__).resolve()
BASE=SOURCES["sms-ack"]


def source_for(args):
    if (not re.fullmatch(r"[a-f0-9]{40}",args.commit) or
            any(not re.fullmatch(r"[a-f0-9]{64}",value) for value in
                (args.daemon_sha256,args.ofono_sha256,args.profile_sha256,args.sms_sha256))):
        raise ValueError("full lowercase commit and SHA-256 hashes required")
    name="explicit-candidate"
    SOURCES[name]=Snapshot(args.commit,args.daemon_sha256,args.profile_sha256,args.sms_sha256)
    source=Source(name,git_snapshot=True)
    # Check every source, including the adapter, before any candidate code runs.
    for rel,digest in [*source.files().values(),(OFONO_FILE,args.ofono_sha256)]:
        source.read(rel,digest)
    return source


@contextlib.contextmanager
def pair(source,args,locked=False):
    with fixture(start=False) as f:
        command=[sys.executable,"-B",HERE,*sys.argv[1:],"--provider-socket",str(f.socket)]
        provider,ready=launch(command,f.environment)
        try:
            if ready!="READY":
                raise RuntimeError("private provider failed")
            if locked:
                change(f,"locked")
            with process(f,source,expect_empty=False,expected_sha=args.ofono_sha256):
                wait(lambda:len(modems(f))==2)
                yield f
        finally:
            stop(provider)


def accept(f,slot):
    radio=names(f)[slot]
    current=control(f,"Incoming","ys",slot,"call")
    call=wait(lambda:f.of(radio,"VoiceCallManager","GetCalls"))[0][0]
    f.of(call,"VoiceCall","Answer")
    assert properties(f,call,"VoiceCall")["State"]=="incoming"
    try:
        f.of(call,"VoiceCall","Answer")
        result="accepted"
    except dbus.DBusException as error:
        result=error.get_dbus_name()
    counters=stats(f)
    answers=counters.get("answer"+str(slot),0)
    assert answers in (1,2)
    assert counters.get("answer"+str(3-slot),0)==0
    control(f,"Step","os",current,"active")
    wait(lambda:properties(f,call,"VoiceCall")["State"]=="active")
    f.of(call,"VoiceCall","Hangup")
    wait(lambda:not f.of(radio,"VoiceCallManager","GetCalls"))
    assert stats(f).get("hangup"+str(slot))==1
    return dict(slot=slot,ofono_attempts=2,mm_accept=counters.get("Accept",0),
                transport_answers=answers,second_reply=result)


def sms(f,slot,script):
    radio=names(f)[slot]
    requested=slot==2
    assert f.environment.get("DBUS_SYSTEM_BUS_ADDRESS")==f.address
    assert f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    result=subprocess.run([sys.executable,"-I","-B","-",radio,NUMBER,"synthetic",str(int(requested))],
                          input=script,env=f.environment,capture_output=True,timeout=10)
    if result.returncode:
        # Distinguish the known SetProperty gap from arbitrary client errors.
        if b"org.ofono.Error.NotImplemented" not in result.stderr:
            raise RuntimeError("unrecognized failure of oFono test/send-sms")
        assert stats(f).get("submit"+str(slot),0)==0
        return dict(slot=slot,requested=requested,client="org.ofono.Error.NotImplemented",submitted=0)
    message=result.stdout.decode().splitlines()[-1]
    assert message.startswith(radio+"/")
    submitted(f,slot,1)
    assert properties(f,message,"Message")["State"]=="pending"
    draft,=f.mm(phone(slot),MSG,"List")
    actual=bool(f.get(draft,SMS,"DeliveryReportRequest"))
    assert actual==requested and f.get(draft,SMS,"State")==4
    resolve(f,"ok")
    wait(lambda:not f.of(radio,"MessageManager","GetMessages"))
    assert f.get(draft,SMS,"State")==5 and f.get(draft,SMS,"DeliveryState")==0x100
    assert stats(f).get("submit"+str(slot))==1
    return dict(slot=slot,requested=requested,mm_report=actual,client="ok",submitted=1)


def main():
    if not __debug__:
        raise SystemExit("test requires assertions")
    parser=argparse.ArgumentParser()
    parser.add_argument("--commit",required=True)
    parser.add_argument("--daemon-sha256",required=True)
    parser.add_argument("--ofono-sha256",required=True)
    parser.add_argument("--profile-sha256",default=BASE.profile)
    parser.add_argument("--sms-sha256",default=BASE.sms_sha)
    parser.add_argument("--archive",required=True,type=Path)
    parser.add_argument("--require-single-accept",action="store_true")
    parser.add_argument("--require-sms",action="store_true")
    parser.add_argument("--require-locked-present",action="store_true")
    parser.add_argument("--voice-faults",action="store_true",
                        help="simulate an indeterminate voice write at the write_transaction boundary")
    parser.add_argument("--require-single-on-error",action="store_true")
    parser.add_argument("--provider-socket",type=Path,help=argparse.SUPPRESS)
    args=parser.parse_args()
    source=source_for(args)
    if args.provider_socket is not None:
        instance=ActiveProvider(args.provider_socket,reference=source)
        print("READY",flush=True)
        GLib.MainLoop().run()
        return
    script=clients(args.archive)["send-sms"]
    checks={}
    with pair(source,args,locked=True) as f:
        sim=properties(f,names(f)[2],"SimManager")
        present,pin=bool(sim["Present"]),sim.get("PinRequired")
        checks["locked"]=dict(present=present,pin_required=pin)
    checks["answer"]=[]
    for slot in (1,2):
        with pair(source,args) as f:
            checks["answer"].append(accept(f,slot))
    with pair(source,args) as f:
        checks["sms"]=[sms(f,slot,script) for slot in (1,2)]
    passed=dict(single_accept=all(item["transport_answers"]==1 for item in checks["answer"]),
                sms=all(item["client"]=="ok" for item in checks["sms"]),
                locked_present=present and pin=="pin")
    if args.voice_faults or args.require_single_on_error:
        from voice_faults import try_twice
        checks["voice_faults"]=[]
        for kind in ("dial","answer","hangup"):
            for slot in (1,2):
                with pair(source,args) as f:
                    checks["voice_faults"].append(try_twice(f,slot,kind))
        passed["single_on_error"]=all(item["transaction_attempts"]==1 for item in checks["voice_faults"])
    required=[key for key in passed if getattr(args,"require_"+key)]
    failures=[key for key in required if not passed[key]]
    result="OFFLINE_FAIL" if failures else "OFFLINE_PASS" if all(passed.values()) else "OFFLINE_OBSERVED"
    print(json.dumps(dict(result=result,source=source.evidence(),ofono_sha256=args.ofono_sha256,
        archive_sha256=ARCHIVE_SHA256,checks=checks,passed=passed,required=required,
        failed_requirements=failures,physical="NOT_RUN"),indent=2))
    if failures:
        raise SystemExit(1)


if __name__=="__main__":
    main()
