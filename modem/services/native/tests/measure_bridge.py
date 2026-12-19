"""Common active D18 workload, separate frontend and fixture process metrics.

All MM actions terminate in the synthetic counter. Negative comparisons
are separate from measurements so that both measured paths issue exactly
the same number of logical commands.
"""
import argparse
import contextlib
import hashlib
import json
import platform
import time

import dbus
from gi.repository import GLib

from external_ofono import OFONO_FILE, OFONO_SHA, OFONO_VOICE_ACK_SHA, process, wait
from measure_bus import IDLE_SECONDS, REPEATS, ROUNDS, WARMUP, delta, medians, snapshot
from ofono_bridge import (ERR, NUMBER, OF, PROGRAM, Recipe, bridge, control, modems, names, pair,
                          properties, refused, resolve, stats, submitted)
from reference import Source
from runner import SYSROOT

ADAPTERS={"sms-ack":OFONO_SHA,"voice-ack":OFONO_VOICE_ACK_SHA,"release-ack":OFONO_VOICE_ACK_SHA}


@contextlib.contextmanager
def frontend(f,args,rust,script,recipe):
    if rust:
        with bridge(f,args) as proc:
            yield proc
    else:
        with process(f,None,script,expect_empty=False,expected_sha=ADAPTERS[recipe.reference]) as (proc,_):
            yield proc


def gaps(rust,script,recipe):
    current=rust or recipe.reference!="sms-ack"
    with pair(recipe) as (f,_,args):
        path=f.socket.parent/"adapter.py"
        path.write_bytes(script)
        with frontend(f,args,rust,path,recipe):
            wait(lambda:len(modems(f))==2)
            radio=names(f)[1]
            req=(radio,"MessageManager","SetProperty","sv","UseDeliveryReports",dbus.Boolean(False))
            if current:
                f.of(*req)
            else:
                refused(f,ERR+"NotImplemented",*req)
            incoming=control(f,"Incoming","ys",1,"call")
            call=wait(lambda:f.of(radio,"VoiceCallManager","GetCalls"))[0][0]
            f.of(call,"VoiceCall","Answer")
            assert properties(f,call,"VoiceCall")["State"]=="incoming"
            if current:
                refused(f,ERR+"InProgress",call,"VoiceCall","Answer")
            else:
                f.of(call,"VoiceCall","Answer")
            count=stats(f)
            assert count["Accept"]==(1 if rust else 2)
            assert count["answer1"]==(1 if current else 2)
            control(f,"Step","os",incoming,"active")
            wait(lambda:properties(f,call,"VoiceCall")["State"]=="active")
            f.of(call,"VoiceCall","Hangup")
            return dict(ofono_answer_attempts=2,mm_accept=count["Accept"],transport_answers=count["answer1"],
                        use_delivery_reports_false="ok" if current else ERR+"NotImplemented")


def query(f,radios,ussd):
    assert names(f)==radios
    for radio in radios.values():
        assert properties(f,radio,"Modem")["Online"]
        assert properties(f,radio,"SimManager")["Present"]
        assert properties(f,radio,"NetworkRegistration")["Technology"]=="lte"
        assert not f.of(radio,"VoiceCallManager","GetCalls")
        assert not f.of(radio,"MessageManager","GetMessages")
        if ussd:
            assert properties(f,radio,"SupplementaryServices")["State"]=="idle"


def session(f,slot,radio):
    # The same two genuine, delayed D-Bus method calls for both adapters.
    iface="SupplementaryServices"
    loop=GLib.MainContext.default()
    for method,text,mode,expected,final in [
            ("Initiate","*123#","request",("USSD","synthetic-prompt"),"user-response"),
            ("Respond","1","end",("synthetic-end",),"idle")]:
        result=[]
        pending=f.bus.call_async(OF,radio,OF+"."+iface,method,"s",(text,),
                        lambda *args:result.append(tuple(map(str,args))),
                        lambda error:result.append(error.get_dbus_name()),timeout=5)
        wait(lambda:properties(f,radio,iface)["State"]=="active")
        control(f,"Ussd","ys",slot,mode)
        def done():
            while loop.pending():
                loop.iteration(False)
            return result
        assert wait(done)==[expected],result
        assert pending.get_completed()
        assert properties(f,radio,iface)["State"]==final


def active(f,radios,ussd):
    for slot,radio in sorted(radios.items()):
        call=f.of(radio,"VoiceCallManager","Dial","ss",NUMBER,"default")
        wait(lambda:properties(f,call,"VoiceCall")["State"]=="dialing")
        f.of(call,"VoiceCall","Hangup")
        wait(lambda:not f.of(radio,"VoiceCallManager","GetCalls"))
        incoming=control(f,"Incoming","ys",slot,"call")
        call=wait(lambda:f.of(radio,"VoiceCallManager","GetCalls"))[0][0]
        f.of(call,"VoiceCall","Answer")
        control(f,"Step","os",incoming,"active")
        wait(lambda:properties(f,call,"VoiceCall")["State"]=="active")
        f.of(call,"VoiceCall","Hangup")
        wait(lambda:not f.of(radio,"VoiceCallManager","GetCalls"))
        message=f.of(radio,"MessageManager","SendMessage","ss",NUMBER,"synthetic")
        submitted(f,slot,1)
        assert properties(f,message,"Message")["State"]=="pending"
        resolve(f,"ok" if slot==1 else "negative")
        wait(lambda:not f.of(radio,"MessageManager","GetMessages"))
        if ussd:
            session(f,slot,radio)
    row=stats(f)
    for slot in ("1","2"):
        assert row["dial"+slot]==row["answer"+slot]==row["submit"+slot]==1
        assert row["hangup"+slot]==2
        if ussd:
            assert row["initiate"+slot]==row["respond"+slot]==1
    assert row["CreateCall"]==row["Start"]==row["Create"]==row["Send"]==row["Accept"]==2
    assert row["Hangup"]==4


def measure(rust,script,recipe,ussd,*,pair_factory=pair,metadata=None):
    if metadata is None:
        metadata=("Version","Capabilities","Lines","OperationOwners","CheckOperation")
    with pair_factory(recipe) as (f,mm,args):
        path=f.socket.parent/"adapter.py"
        path.write_bytes(script)
        start=time.monotonic_ns()
        with frontend(f,args,rust,path,recipe) as proc:
            wait(lambda:len(modems(f))==2)
            radios=names(f)
            query(f,radios,ussd)
            ready_ms=(time.monotonic_ns()-start)/1e6
            for _ in range(WARMUP):
                query(f,radios,ussd)
            pids={"frontend":proc.pid,"synthetic_provider":mm.pid}
            def sample():
                return {name:snapshot([pid]) for name,pid in pids.items()}
            warm=sample()
            start=time.monotonic_ns()
            for _ in range(ROUNDS):
                query(f,radios,ussd)
            after=sample()
            reads={name:delta(warm[name],after[name],start) for name in pids}
            start=time.monotonic_ns()
            active(f,radios,ussd)
            final=sample()
            ops={name:delta(after[name],final[name],start) for name in pids}
            time.sleep(.1)
            settled=sample()
            start=time.monotonic_ns()
            time.sleep(IDLE_SECONDS)
            idle={name:delta(settled[name],row,start) for name,row in sample().items()}
            meta=control(f,"Reads")
            return dict(ready_ms=ready_ms,metadata={name:int(meta.get(name,0)) for name in metadata},processes={name:dict(
                rss_kib=after[name]["rss_kib"],pss_kib=after[name]["pss_kib"],
                reads=reads[name],operations=ops[name],idle=idle[name]) for name in pids})


def main():
    if SYSROOT or not __debug__:
        raise SystemExit("use native Python without -O")
    digest=hashlib.sha256(PROGRAM.read_bytes()).hexdigest()
    parser=argparse.ArgumentParser()
    parser.add_argument("--reference",choices=ADAPTERS,default="sms-ack")
    parser.add_argument("--include-ussd",action="store_true")
    args=parser.parse_args()
    recipe=Recipe(PROGRAM,args.reference)
    source=Source(args.reference,git_snapshot=True)
    digest_py=ADAPTERS[args.reference]
    script=source.read(OFONO_FILE,digest_py)
    calls=13 if args.include_ussd else 11
    raw={"rust_bridge":[],"python_adapter":[]}
    differences={key:gaps(key=="rust_bridge",script,recipe) for key in raw}
    for i in range(REPEATS):
        for key in list(raw)[::1 if i%2==0 else -1]:
            raw[key].append(measure(key=="rust_bridge",script,recipe,args.include_ussd))
    assert hashlib.sha256(PROGRAM.read_bytes()).hexdigest()==digest
    print(json.dumps(dict(profile="same D18 discovery, voice and SMS workloads on a private bus",
        architecture=platform.machine(),python=platform.python_version(),repeats=REPEATS,
        queries=calls*ROUNDS,warmup_queries=calls*WARMUP,slots=2,include_ussd=args.include_ussd,
        commands_per_iteration=14 if args.include_ussd else 10,
        program_sha256=digest,python_ofono_sha256=digest_py,source=source.evidence(),
        medians={k:medians(v) for k,v in raw.items()},raw=raw,separate_negative_cases=differences,
        physical="NOT_RUN",hardware_wakeups="NOT_RUN",battery="NOT_RUN"),indent=2,sort_keys=True))


if __name__=="__main__":
    main()
