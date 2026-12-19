"""Invoke the complete Python methods on in-memory Modemd and PerSim ports."""
from pathlib import Path
from collections import Counter, deque
import ast, io, json, importlib.util, sys

HERE=Path(__file__).resolve().parent
SCRATCH=Path(sys.argv[1])
OUT=Path(sys.argv[2])
spec=importlib.util.spec_from_file_location("synthetic",HERE.parent/"differential.py")
fixture=importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
fixture.MODEM=SCRATCH/"modemd.py"
fixture.SMS=SCRATCH/"sms.py"
fixture.SOURCES={
    fixture.MODEM:"040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9",
    fixture.SMS:"8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1",
}
env=fixture.reference()
tree=fixture.read(fixture.MODEM)
members=next(n for n in tree.body if isinstance(n,ast.ClassDef) and n.name=="Modemd")
extras=[n for n in members.body if isinstance(n,ast.FunctionDef) and n.name=="_radio_fault"]
assert len(extras)==1
exec(compile(ast.Module(extras,[]),str(fixture.MODEM),"exec"),env)
env["Modemd"]._radio_fault=env["_radio_fault"]
wait=next(n for n in tree.body if isinstance(n,ast.Assign) and isinstance(n.targets[0],ast.Name) and n.targets[0].id=="USSD_WAIT")
assert ast.literal_eval(wait.value)==env["USSD_WAIT"]==30
TRACE=[]
COUNTS=Counter()
EFFECT=[]
USSD=fixture.USSD

def text(v):
    return v.encode().hex()

def prop(slot):
    fields=fixture.PROPS[slot][USSD]
    return f"{fields['State'].unpack()}:{text(fields['NetworkRequest'].unpack())}:{text(fields['NetworkNotification'].unpack())}"

def open_fake(path,mode,buffering):
    assert path is fixture.SEC and mode=="rb" and buffering==0
    EFFECT.append("read")
    if RAW is None:
        raise OSError("fixture")
    return io.BytesIO(RAW)

def update(slot, name, **updates):
    assert name==USSD
    before=prop(slot)
    fixture.PROPS[slot][name].update(updates)
    after=prop(slot)
    TRACE.append(["update",slot,{k:v.unpack() for k,v in updates.items()}])
    if before!=after:
        EFFECT.append(f"props:{slot}:{after}")

def send(frame):
    name,payload=frame.split()
    assert name in ("raw","raw1") and payload.startswith("0c0801") and len(payload)==376
    EFFECT.append(f"write:{int(name=='raw1')}:{payload[6:]}")
    if REFUSE:
        raise OSError("fixture")

def cb_read():
    EFFECT.append(f"cb:{int(d.cb_dedicated)}")
    return d.cb_dedicated

def cb_poll(rows):
    selected="".join(" ".join(row)+"\n" for row in rows)
    EFFECT.append("legacy:"+text(selected))
    if rows:
        d.cb_seq=int(rows[-1][0])

def verdict(code):
    EFFECT.append(f"verdict:{code}")
    if FINISH:
        d.cs_action=d.cs_floor=None

def arm():
    TRACE.append(["arm",fixture.NOW+30_000])

def profile(frame,event,value):
    if frame.f_code.co_filename!=str(fixture.MODEM):
        return
    name=frame.f_code.co_name
    if event=="call":
        COUNTS[name]+=1
        TRACE.append(["call",name,len(EFFECT)])
        if name=="ussd_done":
            data=frame.f_locals
            TRACE.append(["completion",d.ussd_inv.serial if d.ussd_inv else None,
                          data["text"],data["error"],bool(d.ussi_probe)])
    if event=="return":
        result=value if isinstance(value,(bool,int,str)) else None
        if name=="ussd_done":
            assert d.ussd_inv is None and d.ussi_probe is None
        TRACE.append(["return",name,result,len(EFFECT)])

class Radio:
    def arm(self):
        arm()

    def __setattr__(self,key,value):
        assert key=="fault" and value is True
        EFFECT.append("fault:Aborted")

class Invocation:
    def __init__(self,lane):
        self.lane=lane
        self.serial=serial
        self.done=False
    def returned(self):
        assert not self.done
        self.done=True
    def return_value(self,value):
        self.returned()
        if value is None:
            EFFECT.append(f"empty:{self.serial}:{self.lane}")
        else:
            EFFECT.append(f"ok:{self.serial}:{self.lane}:{text(value.unpack()[0])}")
    def return_dbus_error(self,name,message):
        self.returned()
        EFFECT.append(f"err:{self.serial}:{self.lane}:{name.split('.')[-1]}:{text(message)}")

def deadline():
    if d.ussi_id is not None:
        return d.ussi_until
    if d.ussd_inv is not None:
        when=round(d.ussd_at*1000)+30000
        return min(when,d.ussi_probe['end']) if d.ussi_probe else when
    return "-"

def snapshot():
    menu=fixture.PROPS[d.ussd_lane][USSD]['State'].unpack()==3
    owner=d.ussd_lane if d.ussd_inv or d.ussi_id is not None or menu else "-"
    pending=d.ussd_inv.serial if d.ussd_inv else "-"
    return [prop(0),prop(1),owner,pending,deadline(),d.sec_seq,d.cb_seq if not d.cb_dedicated else "-",
            d.cs_floor if d.cs_action else "-",int(d.ussi_selected)]

env["open"]=open_fake
env["print"]=lambda *args,**kwargs:TRACE.append(["log",*args])
queue=deque((OUT/"queue.tsv").read_text().splitlines())
details=[]
sys.setprofile(profile)
while queue:
    name,step,op,lane,ms,payload=queue.popleft().split("\t")
    slot=int(lane)
    arg=bytes.fromhex(payload).decode()
    TRACE.clear()
    EFFECT.clear()
    ret="ok"
    fixture.NOW=int(ms)
    if op=="init":
        d=fixture.controller(env)
        RAW,REFUSE,FINISH,serial=b"",False,False,0
        d.cb_seq=d.cs_floor=None
        d.command,d.update=send,update
        d.radio_events=Radio()
        d.ims_send=lambda line:EFFECT.append('ims:'+text(line)) or True
        d.cb_read,d.cb_poll,d.cs_verdict=cb_read,cb_poll,verdict
    elif op in ("Initiate","Respond","Cancel"):
        serial+=1
        assert d.ussd_call(op,[] if op=="Cancel" else [arg],Invocation(slot),path=slot) is None
    elif op in ("poll","fail"):
        RAW=arg.encode() if op=="poll" else None
        assert d.ussd_poll() is None
    elif op=="load":
        RAW=arg.encode()
    elif op=="no-read":
        RAW=None
    elif op=="refuse":
        REFUSE=arg=="1"
    elif op=="legacy":
        d.cb_dedicated=False
        d.cb_seq=int(arg)
    elif op=="management":
        d.cs_action=object()
        d.cs_floor=int(arg.rstrip("!"))
        FINISH=arg.endswith("!")
    elif op=="prepared":
        d.ussd_lane=slot
        d.ussd_gen=d.persim.require(slot)
        d.persim.generations[slot]+=1
        ret=str(d.ussd_current(before_write=True)).lower()
    elif op=="blocked":
        if slot==0:
            d.sim_prev="PIN"
        else:
            d.persim.token=lambda index:None if index==slot else d.persim.generations[index]
    elif op=="replace":
        d.persim.generations[slot]+=1
    elif op=="rebind":
        pass
    elif op=="ready":
        d.ims_registered=True
        d.ussi_event("ready 0000000000000001 online")
    elif op=="event":
        d.ussi_event(arg)
    elif op in ("current","prewrite"):
        ret=str(d.ussd_current(before_write=op=="prewrite")).lower()
    else:
        raise AssertionError(op)
    print("\t".join(map(str,[name,step,op,ret,*snapshot(),",".join(EFFECT)])))
    details.append(dict(name=name,step=int(step),op=op,ret=ret,calls=list(TRACE),effects=list(EFFECT),
                        lane=d.ussd_lane,hold=getattr(d,"ussd_hold",0),generation=d.ussd_gen,
                        invocation=d.ussd_inv.serial if d.ussd_inv else None,probe=bool(d.ussi_probe)))
sys.setprofile(None)
(OUT/"python.jsonl").write_text("".join(json.dumps(item,ensure_ascii=False)+"\n" for item in details))
(OUT/"counts.json").write_text(json.dumps(COUNTS,sort_keys=True,indent=2)+"\n")
