"""Independent oFono USSD clients over the pinned, inert D18 provider."""
import contextlib
import subprocess
import sys

from ofono_bridge import (ERR, FDO, OF, bridge, client, control, modems, names, pair,
                          plan, properties, refused, stats, take, wait)

SUP="SupplementaryServices"
IFACE=OF+"."+SUP


def actions(f):
    return {k:v for k,v in stats(f).items() if k not in ("ListCalls","List")}


def event(f,slot,mode):
    control(f,"Ussd","ys",slot,mode)


def state(f,radio):
    return str(properties(f,radio,SUP)["State"])


def signals(f,radio):
    return [(str(name),str(sig),list(map(str,values)))
            for path,iface,name,sig,values in take(f) if path==radio and iface==IFACE]


def awaiting(f,slot,radio,kind,count=1):
    wait(lambda:stats(f).get(kind+str(slot),0)==count and state(f,radio)=="active")


@contextlib.contextmanager
def interactive(f,scripts,name,radio,text):
    assert f.environment.get("DBUS_SYSTEM_BUS_ADDRESS")==f.address
    assert f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    command=[sys.executable,"-I","-B","-c",scripts[name].decode(),radio,text]
    with subprocess.Popen(command,env=f.environment,stdin=subprocess.PIPE,stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE,text=True) as proc:
        try:
            yield proc
        finally:
            if proc.poll() is None:
                proc.kill()


def finish(proc,error=None,timeout=10):
    out,err=proc.communicate(timeout=timeout)
    if error is None:
        assert proc.returncode==0 and err=="",err
    else:
        assert proc.returncode!=0 and error in err,err
    return out


def normal(f,scripts):
    radios=names(f)
    for slot,radio in sorted(radios.items()):
        other=radios[3-slot]
        assert "ussd" in modems(f)[radio]["Features"]
        assert IFACE in modems(f)[radio]["Interfaces"]
        assert state(f,radio)=="idle"
        for text,reason in [("","InvalidFormat"),("1234","NotRecognized"),("12","NotRecognized"),
                            ("€"*91+"#","InvalidFormat"),("ї#","InvalidFormat"),("*#06#","NotImplemented")]:
            refused(f,ERR+reason,radio,SUP,"Initiate","s",text)
        refused(f,ERR+"NotActive",radio,SUP,"Cancel")
        refused(f,ERR+"NotActive",radio,SUP,"Respond","s","1")
        take(f)
        with interactive(f,scripts,"initiate-ussd",radio,"*123#") as proc:
            awaiting(f,slot,radio,"initiate")
            assert state(f,other)=="idle"
            refused(f,ERR+"InProgress",other,SUP,"Initiate","s","*123#")
            refused(f,ERR+"NotActive",other,SUP,"Respond","s","1")
            refused(f,ERR+"NotActive",other,SUP,"Cancel")
            refused(f,ERR+"InProgress",radio,SUP,"Initiate","s","*123#")
            event(f,slot,"request")
            wait(lambda:state(f,radio)=="user-response")
            proc.stdin.write("1\n")
            proc.stdin.flush()
            awaiting(f,slot,radio,"respond")
            event(f,slot,"end")
            output=finish(proc)
            assert "USSD: synthetic-prompt" in output and "synthetic-end" in output
            assert state(f,radio)=="idle"
        expected=["active","user-response","active","idle"]
        seen=signals(f,radio)
        assert seen==[("PropertyChanged","sv",["State",v]) for v in expected],seen

        event(f,slot,"network-request")
        wait(lambda:state(f,radio)=="user-response")
        assert signals(f,radio)==[("PropertyChanged","sv",["State","user-response"]),
                                  ("RequestReceived","s",["synthetic-prompt"])]
        with interactive(f,scripts,"send-ussd",radio,"1") as proc:
            awaiting(f,slot,radio,"respond",2)
            event(f,slot,"end")
            assert "synthetic-end" in finish(proc)
        assert state(f,radio)=="idle"
        take(f)
        event(f,slot,"network-notification")
        wait(lambda:signals(f,radio)==[("NotificationReceived","s",["network-notification"])])
        assert state(f,radio)=="idle"
        with interactive(f,scripts,"initiate-ussd",radio,"*123#") as proc:
            awaiting(f,slot,radio,"initiate",2)
            assert "State: active" in client(f,scripts,"cancel-ussd",radio)
            finish(proc,ERR+"Terminated")
        wait(lambda:state(f,radio)=="idle")
        with interactive(f,scripts,"initiate-ussd",radio,"*123#") as proc:
            awaiting(f,slot,radio,"initiate",3)
            event(f,slot,"error")
            finish(proc,ERR+"Failed")
        assert state(f,radio)=="idle"
    result=actions(f)
    assert result=={"Initiate":6,"Respond":4,"Cancel":2,
                    "initiate1":3,"initiate2":3,"respond1":2,"respond2":2,"cancel1":1,"cancel2":1},result
    return result


def retire(program,scripts):
    with pair(program) as (f,_,args),bridge(f,args):
        radio=names(f)[2]
        with interactive(f,scripts,"initiate-ussd",radio,"*123#") as proc:
            awaiting(f,2,radio,"initiate")
            plan(f,"replace2")
            finish(proc,ERR+"Terminated")
        new=wait(lambda:names(f)[2] if names(f)[2]!=radio else None)
        assert IFACE not in modems(f)[new]["Interfaces"]
        refused(f,FDO+"UnknownInterface",new,SUP,"Cancel")
        take(f)
        event(f,2,"end")
        wait(lambda:IFACE in modems(f)[new]["Interfaces"])
        assert state(f,new)=="idle"
        assert not signals(f,new)
        assert actions(f)=={"Initiate":1,"initiate2":1}


def restart(program,scripts):
    with pair(program) as (f,_,args):
        with bridge(f,args) as old:
            radio=names(f)[1]
            with interactive(f,scripts,"initiate-ussd",radio,"*123#") as proc:
                awaiting(f,1,radio,"initiate")
                old.kill()
                old.wait(timeout=3)
                finish(proc,FDO+"NoReply")
        with bridge(f,args):
            assert state(f,radio)=="active"
            refused(f,ERR+"InProgress",radio,SUP,"Initiate","s","*123#")
            refused(f,ERR+"InProgress",names(f)[2],SUP,"Initiate","s","*123#")
            take(f)
            event(f,1,"end")
            wait(lambda:state(f,radio)=="idle")
            assert signals(f,radio)==[("PropertyChanged","sv",["State","idle"])]
            assert actions(f)=={"Initiate":1,"initiate1":1}


def exercise(program,scripts):
    with pair(program) as (f,_,args),bridge(f,args):
        result=normal(f,scripts)
    retire(program,scripts)
    restart(program,scripts)
    with pair(program) as (f,_,args):
        plan(f,"no-ussd")
        with bridge(f,args):
            for radio,fields in modems(f).items():
                assert IFACE not in fields["Interfaces"]
                refused(f,FDO+"UnknownInterface",radio,SUP,"Initiate","s","*123#")
            assert not actions(f)
    return dict(actions=result,automatic_retries=0,stale_replies_forwarded=0)
