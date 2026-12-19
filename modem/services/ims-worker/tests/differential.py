"""Invoke allowlisted original Python definitions on generated records only.

The service modules have import-time platform dependencies. Extracting the
unchanged syntax nodes avoids running imports, driver initialization or main.
The only open-like object exposed to these definitions is a StringIO fixture.
"""
import ast
from io import StringIO
import ipaddress
import math
from pathlib import Path
import random
import re
import subprocess
import sys
from types import SimpleNamespace as Record

ROOT = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
rng = random.Random(901)
records = []
expected = []


def definitions(path, names, context):
    tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    items = [n for n in tree.body if isinstance(n, (ast.FunctionDef, ast.ClassDef)) and n.name in names]
    assert set(n.name for n in items) == set(names)
    exec(compile(ast.Module(items, type_ignores=[]), str(path), "exec"), context)


def corpus(slot):
    start = len(records)
    source = ROOT / ("a22x-volte" + ("2" if slot == 2 else ""))
    def add(args, result):
        records.append("|".join(map(str, (slot, *args))))
        expected.append(str(result))

    data = {}
    api = dict(ipaddress=ipaddress, LANE=slot - 1, DEV=f"a22x{slot}",
               Path=lambda _: Record(read_text=lambda _: data['radio']), S="",
               open=lambda key: StringIO(data[key]))
    definitions(source / "ims.py", {"packet_lte", "advertised_proxies"}, api)
    said = []
    tick = 0
    context = dict(re=re, math=math, I_=Record(**api), IF_INET6="addresses", ALIAS="alias",
                   open=api["open"], elapsed=lambda: tick, say=said.append, log=lambda *_: None)
    definitions(source / "a22x_ims.py", {"outgoing_command", "RegistrationMarker", "Service",
                                        "ims_session", "refresh_delay"}, context)
    for life in [0, 1, 2, 60, 120, 121, 659, 660, 661, 1199, 1200, 1201, 7200, 2**32-1] + [
        rng.randrange(1, 100000) for _ in range(750)]:
        try:
            delay = int(context["refresh_delay"](life) * 10**9)
        except ValueError:
            delay = "error"
        add(("refresh",life), delay)
    for raw in ["@1 100", "@01 222", "@0 123", "100", "@1", "@ 100", "@900  100",
                "@100 +123", *[f"@{i} 100" for i in range(1,101)]]:
        number, say = context["outgoing_command"](raw)
        say("fallback not-registered")
        add(("call",raw), number+"|"+said.pop())
    service = object.__new__(context["Service"])
    for subscription in [0,1]:
        context["I_"].subscription_packet = lambda _: bool(subscription)
        for method in ["ACK","INVITE","MESSAGE","OPTIONS","NOTIFY","BYE","CANCEL","UPDATE","PRACK","PUBLISH"]:
            said[:] = ["ignore"]
            service.incoming = lambda _: said.append("incoming")
            service.reply = lambda _,code,text,extra="": said.append(f"{code}|{text}|{extra.strip()}")
            service.idle_request(method+" sip:x.invalid SIP/2.0")
            add(("idle",method,subscription), said.pop())
    for status in ["READY","ABSENT","bad"]:
        for domain in range(16):
            for act in [33,1,0,35]:
                data["radio"] = (f"registered={domain} act={act}" if slot==1
                                 else f"status={status} ps={domain} ps_act={act}")
                add(("lte",data["radio"]),int(api["packet_lte"]("radio")))
    aliases = ["a :: ::", "a ::1 ff02::5", "a 2001:db8::1 ::", "a 2001:db8::1 2001:db8::2",
               "a 2001:db8::1 2001:db8::1", "a 2001:db8::2 2001:db8::3", "a :: 2001:db8::2",
               "a ::ffff:192.0.2.1 ::", "a x bad", "a 2001:db8::5 :: extra"]
    rows = [f"20010db800000000000000000000000{i} 04 40 00 80 a22x{i}" for i in [1,2]]
    for lines in [[],rows,rows[:1],rows[1:],[r.replace(" 00 ", " 20 ") for r in rows]]:
        data["addresses"] = "\n".join(lines)
        for alias in aliases:
            data["alias"] = alias
            session = context["ims_session"]()
            result = "-" if not session else "|".join((session[1],session[0][0],
                                                        session[0][1] if len(session[0])>1 else "-"))
            add(("session",alias,";".join(lines)),result)
    row = rows[slot-1]
    data["addresses"] = row
    for before in aliases:
        data["alias"] = before
        service.session = context["ims_session"]()
        if not service.session:
            continue
        for after in aliases:
            data["alias"] = after
            for peer in [None,"2001:db8::1","2001:db8::2","2001:db8::3"]:
                service.ims = Record(pcscf=peer)
                add(("same",row,before,after,peer or "-"),int(service.same_session()))
    klass = context["RegistrationMarker"]
    for prior in [0,5,50,math.inf]:
        for _ in range(125):
            tick = 0
            saved = [prior]
            mark = object.__new__(klass)
            mark.prior,mark.current,mark.write = prior,0,saved.append
            actions = []
            for _ in range(3):
                tick += rng.randrange(0,10)
                mark.begin()
                actions.append(f"{tick}:b")
                if rng.randrange(3):
                    tick += 1
                    life = rng.randrange(1,40)
                    mark.confirmed(life)
                    actions.append(f"{tick}:{life}")
                tick += rng.randrange(1,10)
                removed = bool(rng.randrange(2))
                mark.finish(removed)
                actions.append(f"{tick}:{'r' if removed else 'f'}")
                tick += rng.randrange(1,10)
                mark.expire_prior()
                actions.append(f"{tick}:e")
            add(("marker",prior,*actions),f"{mark.prior}|{mark.current}|{saved[-1]}")
    return len(records)-start


counts = [corpus(slot) for slot in (1,2)]
actual = subprocess.run(sys.argv[1:],input="\n".join(records)+"\n",capture_output=True,
                        text=True,check=True,timeout=60).stdout.splitlines()
assert len(actual)==len(expected)
for i,(a,b) in enumerate(zip(actual,expected)):
    if a!=b:
        raise AssertionError((i,records[i],a,b))
print(f"PASS {sum(counts)} differential records, SIM1={counts[0]}, SIM2={counts[1]}")
