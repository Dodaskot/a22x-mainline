"""Direct MM dispatcher checks, no bus or physical descriptors.

Use the actual final lane-routing code. A synthetic transaction may fail
after being counted. Another public method may follow after simulated
elapsed time, but no second release may reach the sink.
"""
import argparse
from collections import Counter
import contextlib
import io
from itertools import product
import json
from types import SimpleNamespace
from unittest.mock import patch

from gi.repository import GLib

from reference import Source


RELEASE=("Hangup","DeleteCall","HangupAll")


def forbidden(*_,**__):
    raise AssertionError("unexpected external action")


class Reply:
    result=None

    def return_value(self,reply):
        assert self.result is None
        self.result="ok"

    def return_dbus_error(self,name,text):
        assert self.result is None
        self.result=name.rsplit(".",1)[-1]


class Radio:
    """Single call and one eligible synthetic subscription."""
    def __init__(self,m,lane,ims=False):
        self.m,self.lane,self.ims=m,lane,ims
        self.commands=Counter()
        self.events=Counter()
        self.generation=[11,12]
        self.writes_fail=True
        self.clock=100.0
        self.d=d=object.__new__(m.Modemd)
        d.voice_clock=lambda:self.clock
        d.sim2=None
        d.calls,d.objects,d.voice_attempts={},{},{}
        d.announced,d.cs_closing=set(),set()
        d.multi_paths,d.n,d.dtmf_path={},0,None
        d.call_lane=1-lane  # Deliberately stale. Ownership must select the true port.
        d.ims_registered,d.ims_pending_end,d.multi_draining=False,False,False
        d.volte_path=None
        d.cs_hold_capabilities=d.audio=lambda:None
        d.owns_bus_name,d.present,d.blocked=True,True,False
        d.bus=SimpleNamespace(unregister_object=lambda _:True)
        d.export=lambda *_:1
        d.emit=lambda path,iface,event,args:self.events.update([event])
        d.update=lambda path,iface,**values:m.PROPS[path][iface].update(values)
        d.write_transaction=self.transaction
        d.ims_send=self.ims_send
        with patch.dict("os.environ",{"A22X_PERSIM_LEGACY_SMS":""}):
            d.persim=m.PerSim(d)
        d.persim.exported=lambda:True
        d.persim.card_now=lambda lane:(self.generation[lane],SimpleNamespace(sample=SimpleNamespace(cs=6)))
        self.path=d.call_add(1,"00000001",lane=lane,gen=self.generation[lane])
        if ims:
            d.volte_path=self.path
        d.call_state(self.path,d.RINGING_IN,2)
        d.announce(self.path)

    def transaction(self,raw):
        assert not self.ims
        assert raw in ("answer","answer1","hangup","hangup1")
        assert int(raw.endswith("1"))==self.lane
        self.commands[raw.removesuffix("1")]+=1
        if self.writes_fail:
            raise OSError("synthetic transaction outcome is unknown")

    def ims_send(self,kind):
        assert self.ims and kind in ("answer","hangup")
        self.commands[kind]+=1
        return not self.writes_fail

    def invoke(self,method,other=False):
        d,m=self.d,self.m
        modem=(m.MODEM,m.MODEM2)[self.lane^int(other)]
        path,iface=(modem,d.persim.VOICE) if method in ("DeleteCall","HangupAll") else (self.path,m.I+".Call")
        args=GLib.Variant("(o)",(self.path,)) if method=="DeleteCall" else GLib.Variant("()",())
        reply=Reply()
        d.call(None,None,path,iface,method,args,reply)
        assert reply.result is not None
        return reply.result

    def active(self):
        self.d.call_state(self.path,self.d.ACTIVE,3)

    def retained(self):
        assert self.path in self.d.calls
        assert self.d.call_value(self.path)==self.d.ACTIVE
        assert not self.events["CallDeleted"]
        if self.ims:
            assert self.d.volte_path==self.path and not self.d.ims_pending_end

    def settle(self):
        self.d.call_state(self.path,self.d.TERMINATED,4)
        self.d.volte_path=None
        assert self.invoke("DeleteCall")=="ok"
        assert self.events["CallDeleted"]==1
        assert self.path not in self.d.calls and self.path not in self.d.voice_attempts
        assert self.invoke("HangupAll")=="ok"


def matrix(m):
    # No command file, no event reader, no service. Invoke the local Python
    # handler with typed GLib variants and retain only state and counts.
    m.open=m._read_text=m._new_events=m.slot2_sample_now=forbidden
    m.CALLS=None
    totals=Counter()
    for lane,ims,first,second,delay in product((0,1),(False,True),RELEASE,RELEASE,(0,29,30,31)):
        radio=Radio(m,lane,ims)
        radio.active()
        assert radio.invoke(first)=="Failed",(lane,ims,first)
        radio.retained()
        radio.clock+=delay
        assert radio.invoke(second)==("InProgress" if delay<30 else "WrongState"),(lane,ims,first,second,delay)
        radio.retained()
        radio.settle()
        assert radio.commands=={"hangup":1}
        totals["lost_ims_reply" if ims else "lost_cs_reply"]+=1
    for lane,ims,method in product((0,1),(False,True),RELEASE):
        radio=Radio(m,lane,ims)
        radio.active()
        assert radio.invoke("DeleteCall",other=True)=="InvalidArgs"
        assert radio.invoke("HangupAll",other=True)=="ok"
        radio.generation[lane]+=1
        assert radio.invoke(method)=="WrongState"
        radio.retained()
        assert not radio.commands
        totals["other_or_retired"]+=1
        radio=Radio(m,lane,ims)
        radio.writes_fail=False
        assert radio.invoke("Accept")=="ok"
        assert radio.invoke(method)=="ok"
        if method!="DeleteCall":
            assert radio.d.call_value(radio.path)==radio.d.TERMINATED
        assert radio.commands=={"answer":1,"hangup":1}
        totals["end_while_answer_pending"]+=1
    return totals


def main():
    if not __debug__:
        raise SystemExit("test requires assertions")
    parser=argparse.ArgumentParser()
    parser.add_argument("--reference",choices=("release-ack",),default="release-ack")
    args=parser.parse_args()
    source=Source(args.reference,git_snapshot=True)
    with contextlib.redirect_stdout(io.StringIO()):
        daemon,_=source.modules()
        counts=matrix(daemon)
    print(json.dumps(dict(result="OFFLINE_PASS",source=source.evidence(),counts=counts,
        repeated_release_commands=0,stale_commands=0,premature_removals=0,
        clocks_s=[0,29,30,31],hardware="NOT_RUN",actual_ims="NOT_RUN"),indent=2))


if __name__=="__main__":
    main()
