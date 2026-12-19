#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Replay only synthetic observer state and display records. No daemon import."""
import ast
from collections import Counter
import hashlib
from io import StringIO
from itertools import product, islice
import json
from pathlib import Path
import re
import subprocess
import sys
from types import SimpleNamespace
from typing import NamedTuple

SOURCE = Path(__file__).resolve().parents[2] / (
    "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py")
RUN = 1_000_000_000
U64 = (1 << 64)-1
STATUSES = ("NO_REPORT","UNKNOWN","READY","PIN_REQUIRED","PUK_REQUIRED",
            "LOCKED","CARD_BLOCKED","CARD_ERROR","CARD_NOT_PRESENT")
NAMES = ("version","channel","run_ns","epoch","card_event","issued",
         "op","phase","observed","enabled","reg","act","fenced")


def oracle():
    raw = SOURCE.read_bytes()
    definitions = {"Slot2Sample","Slot2Evidence","slot2_card","slot2_v1","slot2_objects",
                   "slot2_v2","slot2_follows","signal2_quality","signal2_from_lane"}
    constants = {"_SIGNAL2_MAX","_SIGNAL2_TTL","_SIGNAL2_TAIL","_SLOT2_V1","_SLOT2_V2",
                 "_CARD_LABELS","_CARD_ROW","_INIT_LABELS","_SLOT2_VISIBLE","_SLOT2_INDEX",
                 "LOCKS","SIPC_2G"}
    classes = {
        "ReadOnlySlot2":{"__init__","generation_of","observe","poll"},
        "ReadOnlySlot2V2":{"__init__","generation_of","interrupt","update_evidence","poll"},
        "LocalSlot2":{"__init__","decorate","witness","crosscheck","poll"},
        "Slot2Domains":{"__init__","drop","mark","current","begin","receive","confirm","decorate"},
    }
    selected = []
    for node in ast.parse(raw).body:
        if isinstance(node,(ast.ClassDef,ast.FunctionDef)) and node.name in definitions:
            selected.append(node)
        if isinstance(node,ast.ClassDef) and node.name in classes:
            methods = classes[node.name]
            node.body = [f for f in node.body if isinstance(f,ast.FunctionDef) and f.name in methods]
            assert len(node.body) == len(methods)
            selected.append(node)
        if isinstance(node,ast.Assign) and len(node.targets)==1:
            target = node.targets[0]
            if isinstance(target,ast.Name) and target.id in constants:
                selected.append(node)
            if isinstance(target,ast.Tuple) and getattr(target.elts[0],"id",None) in ("LOCKED","LTE"):
                selected.append(node)
    module = ast.Module(body=selected,type_ignores=[])
    for node in ast.walk(module):
        if isinstance(node,ast.Import):
            # errno is a local constant used solely by the deferred-read branch.
            assert len(node.names)==1 and node.names[0].name=="errno"
        assert not isinstance(node,ast.ImportFrom)
        if isinstance(node,ast.Name):
            assert node.id not in {"subprocess","sys","Path","Gio"}
        if isinstance(node,ast.Attribute) and getattr(node.value,"id",None)=="os":
            assert node.attr=="path"
    env = dict(NamedTuple=NamedTuple,re=re,__name__="reference",
               MODEM2="m",SIM2="s",MM_MODEM="modem",MM_SIM="sim",MM_3GPP="network",
               SIM_STATUS=object(),SIM2_STATE=object(),SIM2_V2_STATE=object(),DATA_LANE=object(),
               RADIO_OFF=object(),modem_props=dict,V=lambda kind,value:value,
               GLib=SimpleNamespace(Error=RuntimeError))
    def card_stream(name, mode, encoding):
        assert name is env["SIM_STATUS"] and mode=="rt" and encoding=="ascii"
        return StringIO(env["card"])
    def radio_off(name):
        assert name is env["RADIO_OFF"]
        return not env["on"]
    def read_lane(name):
        assert name is env["DATA_LANE"]
        return env["lane"]
    env["open"] = card_stream
    env["os"] = SimpleNamespace(path=SimpleNamespace(lexists=radio_off))
    env["time"] = SimpleNamespace(CLOCK_BOOTTIME=0,clock_gettime_ns=lambda _:env["boot"],
                                  monotonic_ns=lambda:env["mono"])
    env["_read_text"] = read_lane
    exec(compile(module,"observer_reference","exec"),env)
    assert definitions | constants | classes.keys() <= env.keys()
    return env, hashlib.sha256(raw).hexdigest()


def wire(s):
    return s.encode().hex() or "-"


def display(view):
    if not view:
        return "-"
    m = view["m"]["modem"]
    return ",".join(map(str,(m["State"],view["m"]["network"]["RegistrationState"],
                            m["AccessTechnologies"],m["UnlockRequired"],
                            int(view["s"]["sim"]["Active"]),m["CurrentCapabilities"])))


def card(label="READY", events=3, latest=None, query="NOT_SENT"):
    return ("SIM1 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n"
            f"SIM2 {label} events={events} latest={latest or label} query={query}\n")


def v1(status="READY", epoch=1, events=5, cs=None, ps=None):
    a,x = cs or (-1,-1)
    b,y = ps or (-1,-1)
    return (f"version=1 epoch={epoch} events={events} status={status}"
            f" cs={a} ps={b} cs_act={x} ps_act={y}\n")


def row(cs=None, ps=None, *, run=RUN, epoch=1, boundary=2, witness=3, events=5,
        circuit=4, packet=5, status="READY"):
    a = circuit if cs else 0
    b = packet if ps else 0
    tail = v1(status,epoch,events,cs,ps).removeprefix("version=1 ")
    return (f"version=2 run_ns={run} channel=195 boundary={boundary} card_event={witness}"
            f" cs_event={a} ps_event={b} {tail}")


def parsers():
    domains = [None,*product((0,1,2,3,4,6,255),(0,1,2,3,33,255))]
    for cs,ps in product(domains,repeat=2):
        yield "v1",v1(cs=cs,ps=ps)
    for status in (*STATUSES,"N_A",""):
        for epoch,events in product((0,1,2,U64-1,U64,U64+1,"01","-1"),(0,1,3,U64,U64+1)):
            yield "v1",v1(status,epoch,events)
    for label in sorted(REF["_CARD_LABELS"] | {"LOCKED","UNKNOWN","INVALID"}):
        for events,latest,query in product((0,1,2,2**32-1,2**32,"01"),
                (label,"NO_REPORT","INIT_COMPLETE","PB_INIT_COMPLETE","INVALID"),("NOT_SENT","SENT")):
            yield "card",card(label,events,latest,query)
    for kind,text in (("card",card()),("v1",v1(cs=(2,33),ps=(6,1)))):
        for i in range(len(text)):
            for change in (""," ","0","\t","\0","x","\n"):
                yield kind,text[:i]+change+text[i+1:]


def conversions():
    for kind,text in parsers():
        sample = REF["slot2_"+kind](text)
        expected = "invalid" if sample is None else display(REF["slot2_objects"](sample))
        yield kind, f"{kind} {wire(text)}",expected,None
    for a,b,c in product(("1","01","0","-1","1 ","",str(U64),str(U64-1),"١"),repeat=3):
        value = ",".join((a,b,c))
        ok = REF["LocalSlot2"](value).selection is not None
        yield "selection","selection "+wire(value),str(int(ok)),None
    rows = []
    for bound,witness,cs,ps,events,epoch in product((2,6),(2,3,6,7),(0,4,6,7),(0,5,7,8),(5,7,8),(1,2)):
        text = row((2,1) if cs else None,(6,33) if ps else None,boundary=bound,witness=witness,
                   circuit=cs,packet=ps,events=events,epoch=epoch)
        parsed = REF["slot2_v2"](text)
        if parsed:
            rows.append((text,parsed))
    for control in (row((2,1),(6,33)),row((6,1),(6,33)),row((2,1),None),
                    row(None,(6,33)),row(),row(run=RUN+1)):
        old = REF["slot2_v2"](control)
        for text,parsed in rows:
            for a,b,x,y in ((control,text,old,parsed),(text,control,parsed,old)):
                result = REF["slot2_follows"](x,y)
                yield "follow",f"follow {wire(a)} {wire(b)}",str(int(result)),None


def step(a="",b=None,independent=None,*,bus=1,start=1000,blocked=0,ga=1000,gb=1000):
    return bus,start,blocked,ga,gb,a,b if b is not None else a,independent or card()


def flow(kind, steps, policy=None, key="1000000000,1,3"):
    if kind=="local":
        source = REF["LocalSlot2"](key)
    elif kind=="v2":
        source = REF["ReadOnlySlot2V2"]()
    else:
        source = REF["ReadOnlySlot2"](kind)

    def publish(view):
        source.objects = source.decorate(view) if kind=="local" else view

    def withdraw():
        if source.objects:
            source.did_withdraw = True
        source.objects = {}

    source.publish = source.revise = publish
    source.withdraw = withdraw
    command = ["flow",kind]
    if kind=="local":
        command.append(key)
    expected=[]
    for bus,start,blocked,ga,gb,a,b,raw in steps:
        source.did_withdraw = False
        command.append(":".join(map(str,(bus,start,blocked,ga,gb,wire(a),wire(b),wire(raw)))))
        reads=iter(((a,ga),(b,gb)))
        REF["card"]=raw

        def read(startup):
            text,guard=next(reads)
            return source.parse(text) if guard==startup and len(text)<=512 else None

        source.read=read
        source.poll(bus or None,dict(t_first=start,blocked=blocked,error=0,stop=0,finished=0))
        paused=getattr(source,"interrupted",False)
        selected=bool(kind=="local" and source.last and source.objects and not paused
                      and source.selection==source.witness(source.last))
        expected.append(f"{int(source.did_withdraw)}:{display(source.objects)}:{int(paused)}:{int(selected)}")
    stricter=None
    if policy:
        reason, final=policy
        assert final!=expected[-1]
        stricter=(reason,";".join([*expected[:-1],final]))
    return kind+"_flow"," ".join(command),";".join(expected),stricter


def flows():
    a=row((2,33),(2,33))
    b=row((2,33),(2,33),events=6,packet=6)
    c=row((2,33),(2,33),events=7,packet=6,witness=7)
    d=row((2,33),(2,33),events=8,packet=8,witness=7)
    entering=row(epoch=1,events=2,witness=2)
    for kind,initial,valid in (("card",step(card()),step(card("PIN_REQUIRED"))),
                               ("v1",step(v1()),step(v1(events=6,ps=(2,33)))),
                               ("v2",step(entering,a),step(a,b)),
                               ("local",step(a),step(b))):
        for bus,start,blocked,ga,gb in product((0,1,2),(0,1000,1001),(0,1),(1000,1001),(1000,1001)):
            altered=(bus,start,blocked,ga,gb,*valid[5:])
            yield flow(kind,[initial,altered])
        for bad in (step(),step("bad"),step(a,"bad"),step(a,a,card("PIN_REQUIRED"))):
            yield flow(kind,[initial,bad])
    for old,new in product((v1(),v1(ps=(2,2)),v1(epoch=2),v1(events=6),v1("PIN_REQUIRED")),
                           (v1(),v1(epoch=2,events=6),v1(events=6,cs=(6,33)),v1("LOCKED"),v1(epoch=3))):
        yield flow("v1",[step(old),step(new),step(new)])
    for old,new in product(("READY","PIN_REQUIRED","CARD_ERROR"),repeat=2):
        yield flow("card",[step(card(old)),step(card(new,events=2)),step(card(new,events=3))])
    for first,last in product((a,b,c,d,entering),repeat=2):
        yield flow("v2",[step(first,last)])
    for sample in (a,b,entering,row(run=RUN+1),row(run=RUN+(1<<32)*1_000_000)):
        yield flow("local",[step(a),step(sample)])
    yield flow("local",[step(a),step(b),step(c)],("fresh_witness","1:0,4,0,1,0,4:1:0"))
    yield flow("v2",[step(entering,a),step(a,b),step(b,c)],("fresh_witness","1:0,4,0,1,0,0:0:0"))
    yield flow("local",[step(a),step(b),step(),step(b)],("lost_window","0:0,4,0,1,0,4:1:0"))
    yield flow("local",[step(a),step(b),step(),step(c)],("lost_window","0:0,4,0,1,0,4:1:0"))
    yield flow("v2",[step(entering,a),step(),step(entering,a)])
    yield flow("v2",[step(entering,a),step(),step(b,c),step(c,d)])
    for st in ("READY","PIN_REQUIRED","PUK_REQUIRED","LOCKED","CARD_BLOCKED","CARD_ERROR"):
        label="LOCK_SC" if st=="LOCKED" else st
        text=row(witness=2,status=st)
        for independent in ("READY","PIN_REQUIRED","PUK_REQUIRED",label,"CARD_ERROR"):
            yield flow("local",[step(text,independent=card(independent))],key="1000000000,1,2")


def times(ns,drift=0,on=True):
    return ns,ns-RUN-drift,int(on)


START=3_000_000_000
PS=(1,195,RUN,1,3,START+1,3,2,START+2,-1,2,33,0)
CS=(1,195,RUN,1,3,START+3,2,2,START+4,-1,2,33,0)
CLOCKS=(times(START),times(START+2),times(START+4),times(START+5))


def domain_case(ps=PS, cs=CS, first=None, last=None, clocks=CLOCKS, floor=5):
    raw=first or row()
    end=last or raw
    event=REF["slot2_v2"](raw)
    current=REF["slot2_v2"](end)
    assert event and current
    source=REF["Slot2Domains"]()

    def move(n):
        REF["boot"],REF["mono"],REF["on"]=clocks[n]

    move(0)
    source.begin(event)
    ok=[source.anchor is not None]
    move(1)
    source.receive(event,dict(zip(NAMES,ps)))
    ok.append(source.ps is not None)
    move(2)
    source.receive(event,dict(zip(NAMES,cs)))
    ok.append(source.cs is not None)
    move(3)
    source.confirm(current)
    ok.append(source.visible)
    shown=current.sample
    if current.cs_event<=floor:
        shown=shown._replace(cs=-1,cs_act=-1)
    if current.ps_event<=floor:
        shown=shown._replace(ps=-1,ps_act=-1)
    view=REF["slot2_objects"](shown)
    source.decorate(view,current,shown)
    args=(wire(raw),wire(end),str(floor),*("/".join(map(str,part)) for part in (ps,cs,*clocks)))
    expected="".join(str(int(v)) for v in ok)+":"+display(view)
    return "domains"," ".join(("domains",*args)),expected,None


def replace(seq,n,value):
    return seq[:n]+(value,)+seq[n+1:]


def domains():
    for position in range(13):
        values=(0,1,2,3,4,5,6,33,195,255)
        if position in (2,3,4,5,8):
            values+= (START-1,START,START+1,START+2,START+3,START+4,START+5,U64)
        if position in (9,10,11):
            values+=(-2,-1,256)
        for value in values:
            yield domain_case(ps=replace(PS,position,value))
            yield domain_case(cs=replace(CS,position,value))
    choices=list(product((0,1,2,3,4,5,6),(0,1,2,3,33,255)))
    for (r1,a1),(r2,a2) in product(choices,repeat=2):
        yield domain_case(ps=(*PS[:10],r1,a1,0),cs=(*CS[:10],r2,a2,0))
    for cs,ps in product([None,(2,33),(2,1),(6,33),(1,255)],repeat=2):
        for floor in (0,4,5):
            yield domain_case(first=row(cs,ps),floor=floor)
    for event in (row(run=RUN+1),row(witness=4),row(events=6),row(epoch=2),
                  row((2,33),None),row(status="PIN_REQUIRED",witness=2)):
        yield domain_case(last=event)
    for pos in range(4):
        yield domain_case(clocks=replace(CLOCKS,pos,times(CLOCKS[pos][0],on=False)))
    for pos in (1,2,3):
        for drift in (-100000000,-99999999,0,99999999,100000000):
            schedule=tuple(times(START+i*200_000_000,drift if i>=pos else 0) for i in range(4))
            yield domain_case(clocks=schedule)
    for delta in (3999999999,4000000000,4000000001):
        schedule=(times(START),times(START+1+delta),times(START+3+delta),times(START+4+delta))
        yield domain_case(clocks=schedule)


def signals():
    now=20*RUN
    for act in (1,2,3,33):
        text=row((2,act),(2,act))
        evidence=REF["slot2_v2"](text)
        name="lte_rsrp" if act==33 else "gsm_asu"
        for level,age,lane in product((0,1,32,50,100,101),(0,14_999_999_999,15_000_000_000),
                                      ("","x sig2=1/6/75/100/3","x sig2=1/6/75/100/15000")):
            raw=(text.rstrip().replace("version=2","version=1")+
                 f" observed_boot_ns={now-age} metric={name} quality={level}\n")
            REF["lane"]=lane
            result=REF["signal2_quality"](raw,evidence,now)
            if not result[1]:
                result=REF["signal2_from_lane"](evidence)
            cmd=f"signal {wire(text)} {wire(raw)} {wire(lane)} {now}"
            yield "signal",cmd,f"{result[0]},{int(result[1])}",None


def all_cases():
    yield from conversions()
    yield from flows()
    yield from domains()
    yield from signals()


def run(command):
    totals=Counter()
    policy=Counter()
    exact=0
    failed=[]
    digest=hashlib.sha256()
    cases=iter(all_cases())
    while batch:=list(islice(cases,256)):
        request="".join(line+"\n" for _,line,_,_ in batch).encode()
        digest.update(request)
        proc=subprocess.run(command,input=request,capture_output=True,check=True)
        results=proc.stdout.decode().splitlines()
        assert len(results)==len(batch) and not proc.stderr
        for (group,_,expected,exception),out in zip(batch,results):
            totals[group]+=1
            if exception and out==exception[1]:
                policy[exception[0]]+=1
            elif not exception and expected==out:
                exact+=1
            else:
                failed.append([group,totals[group],expected,out])
    print(json.dumps(dict(cases=sum(totals.values()),exact=exact,policy=policy,by_group=totals,
                          unexpected=len(failed),examples=failed[:10],source_sha256=CHECKSUM,
                          generated_sha256=digest.hexdigest()),indent=2,sort_keys=True))
    return int(bool(failed))


if __name__=="__main__":
    if not __debug__:
        raise RuntimeError("Run with reference assertions enabled")
    REF,CHECKSUM=oracle()
    raise SystemExit(run(sys.argv[1:]))
