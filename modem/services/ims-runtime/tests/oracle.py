"""Offline MM reference. Only selected method declarations run. No imports of the
daemon, subprocesses, helpers, devices, bus, radio, file probes or subscribers.
Every simulated command is counted and discarded immediately.
"""
import ast
from collections import Counter
import itertools
from pathlib import Path
import sys
from types import SimpleNamespace as Record

source, dest = map(Path, sys.argv[1:])
tree = ast.parse(source.read_bytes(), str(source))
daemon, = (n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "Modemd")
names = {"ims_lane", "ims_enabled", "ims_poll", "ims_back_off", "ims2_ready",
         "ims2_iface", "ims_stop", "ims_shutdown", "ims_stop_timeout",
         "ims_send", "ims_line", "ims_eof"}
methods = [n for n in daemon.body if isinstance(n, ast.FunctionDef) and n.name in names]
assert {n.name for n in methods} == names
grace, = (ast.literal_eval(n.value) for n in tree.body if isinstance(n, ast.Assign)
          and isinstance(n.targets[0], ast.Tuple)
          and [getattr(k, "id", "") for k in n.targets[0].elts] == ["IMS_QUIT_GRACE", "IMS_TERM_GRACE"])
cid, = (ast.literal_eval(n.value) for n in tree.body if isinstance(n, ast.Assign)
        and getattr(n.targets[0], "id", "") == "IMS2_CID")
rows = []
noop = lambda *a, **k: None
g = dict(IMS_QUIT_GRACE=grace[0], IMS_TERM_GRACE=grace[1], IMS2_CID=cid,
         VOLTE_SWITCH="switch", RADIO_OFF="blocked", VOICE_SIM_FILE="lane",
         IMS_SERVICE="fixture1", IMS2_DIR="fixture2", print=noop, sys=Record(executable="fixture"),
         time=Record(monotonic=lambda: now), Path=lambda _: Record(read_text=lambda: switch),
         os=Record(path=Record(exists=lambda p: blocked if p == "blocked" else bool(alias)),
                   environ={},set_blocking=noop), _read_text=lambda p: lane if p=="lane" else
                   alias if p.endswith("ifalias") else addrs,
         GLib=Record(io_add_watch=noop,PRIORITY_DEFAULT=0,IO_IN=1,IO_HUP=2,IO_ERR=4,
                     timeout_add_seconds=lambda t,*_: events.append("timer"+str(t))))
exec(compile(ast.Module(methods, type_ignores=[]), str(source), "exec"), g)
Owner = type("Owner", (), {name:g[name] for name in names})
def row(*args):
    rows.append("|".join(map(str,args)))

class Timeout(Exception):
    pass

def proc():
    return Record(poll=lambda:None, stdin=Record(write=lambda _: events.append("write"),
        flush=lambda:events.append("flush"), close=lambda:events.append("close")),
        stdout=Record(closed=False,fileno=lambda:9,close=lambda:events.append("close-out")),
        wait=lambda timeout:events.append("wait"+str(timeout)),
        terminate=lambda:events.append("term"),kill=lambda:events.append("kill"))

def popen(*a,**k):
    events.append("spawn")
    return proc()

g["subprocess"]=Record(PIPE=1, DEVNULL=2, Popen=popen, TimeoutExpired=Timeout)
def new():
    s=Owner()
    s.__dict__.update(ims_proc=None,ims_stopping=False,ims_registered=False,ims_started=0,
        ims_backoff=30,ims_retry_at=0,ims_buffer=bytearray(),volte=None,volte_up=None,
        volte_retry_at=0,volte_path=None,calls={},multi_bind=noop,multi_finish=noop,
        ussi_reset=noop,sim2=object(),sim2_sample=lambda:ev,command=lambda _:events.append("count"),
        _ims_reaped=lambda:events.append("reap"),_stop_proc=lambda p,timeout:events.append("stop"+str(timeout)))
    return s

now=100
alias=""
addrs=""
blocked=False
switch="on"
for present, lane in itertools.product((0,1),("","1","2"," 2 ","12")):
    s=new()
    if not present:
        s.sim2=None
    row("lane",present,lane,s.ims_lane())

for index in (0,1):
    lane=str(index+1)
    for mask in range(1024):
        enabled, blocked, ready, standalone, helper, retry, cooldown, iface, running, wrong = [
            (mask>>i)&1 for i in range(10)]
        if wrong and not running:
            continue
        switch="on" if enabled else "off"
        ev=Record(sample=Record(status="READY" if ready else "OTHER"))
        s=new()
        s.sim_prev=ev.sample.status
        s.ims2_iface=noop
        s.ims2_ready=lambda:iface
        s.ims_retry_at=now+cooldown
        s.ims_proc=proc() if running else None
        s.ims_proc_lane=index^wrong
        s.volte=proc() if standalone else None
        s.volte_up=proc() if helper else None
        s.volte_retry_at=retry
        events=[]
        s.ims_poll()
        actual="start" if "spawn" in events else "stop" if s.ims_stopping else "keep" if running else "idle"
        row("poll",index,mask,actual)

for a, alias in enumerate(("", "a b", "a b c", "a b c d")):
    for m, addrs in enumerate(("", "x 02 40 20 80 a22x2", "x 02 40 00 80 a22x1",
                              "x 02 40 00 80 a22x2","x\nx 02 40 00 80 a22x2 extra")):
        row("link",a,m,int(new().ims2_ready()))

# Backoff boundary and generation changes, followed by helper cooldown.
s=new()
for now, key, state in ([(t,1,0) for t in (0,59,60,179,180,419,420,899,900,1799,1800)]
         + [(1801,2,0),(1802,2,1),(1821,2,1),(1822,2,1),(1842,2,2),(1843,3,0)]):
    events=[]
    alias="a b c" if state else ""
    addrs="x 02 40 00 80 a22x2" if state==2 else ""
    ev=Record(run_ns=key,card_event=1,sample=Record(status="READY",epoch=1,ps=2,ps_act=33))
    s.ims2_up=None
    s.ims2_iface()
    assert events in ([],["count","count"],["spawn"])
    row("iface",now,key,state,"define" if "count" in events else "configure" if events else "idle")
for status,ps,act,helper in itertools.product(("READY","NOT_READY"),(1,2,6),(32,33),(0,1)):
    s=new()
    events=[]
    if helper:s.ims2_up=proc()
    ev=Record(run_ns=1,card_event=1,sample=Record(status=status,epoch=1,ps=ps,ps_act=act))
    s.ims2_iface()
    row("gate",int(status=="READY"),ps,act,helper,len(events))

s=new()
now=0
for age,planned in [(30,False)]*7+[(600,False),(601,False),(40,True)]:
    now+=age
    events=[]
    s.ims_proc=proc()
    s.ims_started=now-age
    s.ims_stopping=planned
    s.ims_eof(s.ims_proc)
    row("eof",age,int(planned),int(s.ims_retry_at),s.ims_backoff)

for mode in ("none","stopped","running","exited","write","flush"):
    s=new()
    events=[]
    if mode!="none":s.ims_proc=proc()
    if mode=="stopped":s.ims_stopping=True
    if mode=="exited":s.ims_proc.poll=lambda:0
    if mode in ("write","flush"):
        def fail(*args):
            events.append("failure")
            raise OSError()
        setattr(s.ims_proc.stdin,mode,fail)
    for command in ("multi enable","call @1 111"):
        events=[]
        try:sent=str(int(s.ims_send(command)))
        except OSError:sent="unknown"
        row("send",mode,int(command.startswith("call")),sent,",".join(events))

for mode in ("normal","stuck","stale","shutdown","timeout"):
    s=new()
    events=[]
    s.ims_proc=proc()
    if mode in ("normal","stuck","stale"):
        s.ims_stop()
        s.ims_stop()
        if mode!="normal":
            p=s.ims_proc if mode=="stuck" else proc()
            s.ims_stop_timeout(p,False)
            s.ims_stop_timeout(p,True)
    else:
        if mode=="timeout":
            def timeout(**kwargs):raise Timeout()
            s.ims_proc.wait=timeout
        s.ims_shutdown()
    row("stop",mode,",".join(events))

payload=b"registered\nmulti ready\nunregistered stopped\n"
for n in range(1,len(payload)):
    s=new()
    s.ims_proc=proc()
    events=[]
    s.ims_event=events.append
    s.ims_eof=lambda _:events.append("eof")
    for fragment in (payload[:n],payload[n:]):
        chunks=[fragment]
        def read(*args):
            if chunks:return chunks.pop()
            raise BlockingIOError()
        g["os"].read=read
        assert s.ims_line(None,0,s.ims_proc)
    g["os"].read=lambda *_:b""
    assert not s.ims_line(None,0,s.ims_proc)
    row("line",n,",".join(events))
dest.write_text("\n".join(rows)+"\n",encoding="ascii")
print("Selected methods",len(methods),sorted(names))
print("Reference records",len(rows),sorted(Counter(s.split("|")[0] for s in rows).items()))
