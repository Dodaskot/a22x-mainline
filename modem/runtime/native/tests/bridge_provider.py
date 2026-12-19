"""D18's real per-SIM dispatch over synthetic lanes, no hardware endpoint.

The bridge can use only a private socket. The pinned owner constructor is
never called. No filesystem spool, transport, radio, audio or host service
is attached. The only command sink counts command kinds and lanes.
"""
import argparse
from collections import Counter
import contextlib
import io
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from gi.repository import Gio, GLib

from d18_provider import CONTROL, DBUS, PROPS_XML, Provider, V
from reference import Source


ACTIONS=CONTROL+".Actions"
EXT="org.a22x.Telephony1"
CHECK_XML="""
 <method name="CheckOperation">
 <arg type="o" direction="in" name="modem"/><arg type="o" direction="in" name="sim"/>
 <arg type="u" direction="in" name="slot"/><arg type="t" direction="in" name="generation"/>
 <arg type="s" direction="in" name="operation"/><arg type="o" direction="in" name="child"/>
 </method>"""
ACTIONS_XML="""
 <method name="Reads"><arg type="a{su}" direction="out"/></method>
 <method name="Stats"><arg type="a{su}" direction="out"/></method>
 <method name="Resolve"><arg type="s" direction="in"/></method>
 <method name="Ussd"><arg type="y" direction="in"/><arg type="s" direction="in"/></method>
 <method name="Incoming"><arg type="y" direction="in"/><arg type="s" direction="in"/>
  <arg type="o" direction="out"/></method>
 <method name="Step"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
 <method name="Plan"><arg type="s" direction="in"/></method>"""
NUMBER="00000001"


def forbidden(*_,**__):
    raise AssertionError("unavailable in the synthetic provider")


class ActiveProvider(Provider):
    def __init__(self,socket,reference=None):
        super().__init__(reference or Source("sms-ack",git_snapshot=True),socket)
        self.plan=""
        self.generation=[11,12]
        self.count=Counter()
        self.reads=Counter()
        self.pending_calls=set()
        self.ussd_owner=None
        m,d=self.m,self.d
        self.allowed={m.I+".Call":{"Start","Accept","Hangup"},
                      m.I+".Sms":{"Send"},
                      m.I+".Modem.Modem3gpp.Ussd":{"Initiate","Respond","Cancel"},
                      m.I+".Modem.Voice":{"CreateCall","ListCalls"},
                      m.I+".Modem.Messaging":{"List","Create"}}
        # These imports were SHA-bound by Source. Replace all physical
        # entry points before exposing any application method.
        m._read_text=m._new_events=m.slot2_sample_now=forbidden
        # The newer owner factors the final submission into a separate
        # function. Exercise its actual lane routing up to that boundary.
        # Neither the attempted transaction nor a background open may
        # reach a file in this fixture.
        m.open=forbidden
        m.CALLS=None
        if hasattr(d,"write_transaction"):
            d.write_transaction=self.transaction
        else:
            d.command=self.record
        d.calls,d.sms,d.outbox,d.objects={},{},[],{}
        d.announced,d.cs_closing=set(),set()
        d.multi_paths,d.n,d.ref,d.call_lane,d.dtmf_path={},0,0,0,None
        d.ims_proc_lane,d.ims_registered,d.volte_path,d.multi_draining=0,False,None,False
        d.volte_start=lambda _:False
        d.cs_hold_capabilities=d.audio=lambda:None
        d.centre=d.centre2=b"\x00"
        d.owns_bus_name,d.present,d.blocked=True,True,False
        d.sms_pending,d.sms_uncertain,d.sms_lane=None,set(),0
        d.sms_centres=dict(enumerate(self.generation))
        d.sms_floor=lambda lane:100
        d.sms_clock=lambda:5.0
        d.ussd_inv,d.ussi_id,d.ussi_selected,d.ussd_hold=None,None,False,0
        d.ussi_tick=d._radio_deadline=lambda:None
        d.sec_seen=lambda:True
        d.ussi_available=lambda:False
        d.ussd_send=self.ussd_sink
        d.export=self.export
        d.bus=self.bus
        with patch.dict("os.environ",{"A22X_PERSIM_LEGACY_SMS":""}):
            d.persim=m.PerSim(d)
        d.persim.exported=lambda:bool(d.sim2.objects)
        d.persim.card_now=self.card
        d.sim2.objects=d.persim.overlay(self.generation[1],d.sim2.objects)
        for iface,body in ((m.DBUS_PROPS,PROPS_XML),(ACTIONS,ACTIONS_XML),(EXT,CHECK_XML)):
            if not self.bus.register_object(m.ROOT,m.info(iface,body),self.call,None,None):
                raise RuntimeError("private metadata registration failed")
        for path in (m.MODEM,m.MODEM2):
            for iface in (d.persim.VOICE,d.persim.MSG,d.persim.USSD):
                self.export(path,iface,m.XML[iface])

    def card(self,lane):
        if lane==1 and not self.d.sim2.objects:
            return None
        return self.generation[lane],SimpleNamespace(sample=SimpleNamespace(cs=6))

    def export(self,path,iface,body):
        if iface not in self.allowed:
            raise RuntimeError("unexpected fixture export")
        handle=self.bus.register_object(path,self.m.info(iface,body),self.call,self.d.get,None)
        if not handle:
            raise RuntimeError("private object registration failed")
        return handle

    def transaction(self,raw):
        word=raw.split(" ",1)[0]
        if word in ("answer","answer1","hangup","hangup1"):
            lane=int(word.endswith("1"))
            live=self.d.call_live()
            if len(live)!=1 or self.d.persim.lane_of(live[0])!=lane:
                return forbidden()
            raw=word.removesuffix("1")
        self.record(raw)
        if self.plan=="uncertain-"+word.removesuffix("1"):
            raise OSError("synthetic transaction outcome is unknown")

    def record(self,raw):
        d=self.d
        word=raw.split(" ",1)[0]
        if word in ("dial","dial1","raw","raw1"):
            kind="dial" if word.startswith("dial") else "submit"
            lane=int(word.endswith("1"))
        elif word in ("answer","hangup"):
            live=d.call_live()
            if len(live)!=1:
                return forbidden()
            kind,lane=word,d.persim.lane_of(live[0])
            self.pending_calls.add(live[0])
        else:
            return forbidden()
        self.count[f"{kind}{lane+1}"]+=1

    def ussd_sink(self,frame):
        # A synthetic sink replaces outbound transport before the daemon
        # can inspect or consume any physical event source.
        lane=self.d.ussd_lane
        kind={1:"initiate",2:"respond",3:"cancel"}[frame[0]]
        self.count[kind+str(lane+1)]+=1
        self.ussd_owner=None if kind=="cancel" else (lane,self.generation[lane])

    def ussd_event(self,slot,mode):
        m,d=self.m,self.d
        lane=slot-1
        path=(m.MODEM,m.MODEM2)[lane]
        if mode in ("network-request","network-notification"):
            if d.ussd_inv is not None:
                raise ValueError("unexpected mobile-initiated session")
            d.ussd_lane=lane
        elif lane!=d.ussd_lane or d.ussd_inv is None:
            raise ValueError("no synthetic pending session")
        request=mode in ("network-request","request")
        if mode=="network-request":
            self.ussd_owner=(lane,self.generation[lane])
        elif not request:
            self.ussd_owner=None
        text="synthetic-prompt" if request else ("network-notification" if mode=="network-notification" else "synthetic-end")
        d.update(path,d.persim.USSD,State=V("u",3 if request else 1),
                 NetworkRequest=V("s",text if request else ""),
                 NetworkNotification=V("s","" if request else text))
        if mode=="error":
            d.ussd_done(error="synthetic refusal")
        elif mode in ("request","end"):
            d.ussd_done(text=text)

    def check_operation(self,request,inv):
        # One owner-side observation of the slot, provider mode, object
        # and outstanding work. This never dispatches a control request.
        m,d=self.m,self.d
        self.reads["CheckOperation"]+=1
        modem,sim,slot,generation,operation,child=request
        def fail(reason="WrongState"):
            return inv.return_dbus_error(m.I+".Error.Core."+reason,"operation unavailable")
        if slot not in (1,2) or self.plan in ("wrong-version","non-fixture","early-ack","no-check",
                "legacy-route","wrong-slot"):
            return fail()
        lane=slot-1
        if (modem!=(m.MODEM,m.MODEM2)[lane] or sim!=(m.SIM,m.SIM2)[lane] or
                generation!=self.generation[lane] or modem not in d.managed()):
            return fail()
        if operation in ("ussd","ussd-start","ussd-respond","ussd-cancel"):
            if self.plan in ("sms-only","voice-only","no-ussd") or child!="/":
                return fail("Unsupported")
            state=m.PROPS[modem][d.persim.USSD]["State"].unpack()
            if state not in (1,2,3) or state!=1 and self.ussd_owner!=(lane,generation):
                return fail()
            if operation=="ussd-start" and (state!=1 or self.ussd_owner is not None):
                return fail("InProgress")
            if operation=="ussd-respond" and state!=3 or operation=="ussd-cancel" and state==1:
                return fail()
            return inv.return_value(None)
        voice=operation in ("voice","control","release")
        if (operation not in ("voice","control","release","sms","submit") or
                voice and self.plan=="sms-only" or not voice and self.plan=="voice-only"):
            return fail("Unsupported")
        if child!="/":
            if (d.persim.owner_of.get(child)!=(lane,generation) or
                    child not in (d.calls if voice else d.sms)):
                return fail()
            if operation=="control" and child in self.pending_calls:
                return fail("InProgress")
            if operation=="release":
                if not hasattr(d,"voice_lane") or self.plan=="revoke-release":
                    return fail("Unsupported")
                if d.voice_attempts.get(child,(None,))[0]=="Hangup":
                    return fail("InProgress")
        elif operation in ("control","release"):
            return fail()
        if operation=="submit":
            if d.outbox:
                return fail("InProgress")
            if lane in d.sms_uncertain:
                return fail()
        return inv.return_value(None)

    def metadata(self,key):
        self.reads[key]+=1
        m,d=self.m,self.d
        if key=="Version":
            return V("u",2 if self.plan=="wrong-version" else 1)
        if key=="Capabilities":
            return V("a{sv}",{
                "Replay":V("b",self.plan!="non-fixture"),
                "CheckOperation":V("b",self.plan!="no-check"),
                "DeferredSmsAck":V("b",self.plan!="early-ack"),
                "ExplicitSmsRouting":V("b",self.plan!="legacy-route"),
                "SharedRadio":V("b",True)})
        if key=="OperationOwners":
            return V("a{o(utb)}",{path:(lane+1,token,path in self.pending_calls)
                     for path,(lane,token) in d.persim.owner_of.items() if token})
        if key=="Lines":
            lines={}
            for lane,modem in enumerate((m.MODEM,m.MODEM2)):
                if modem not in d.managed():
                    continue
                sim=(m.SIM,m.SIM2)[lane]
                lines[modem]={
                    "PhysicalSlot":V("u",1 if self.plan=="wrong-slot" else lane+1),
                    "Generation":V("t",self.generation[lane]),
                    "Sim":V("o",sim),"OfonoPath":V("o","/"),
                    "SubmissionInFlight":V("b",any(d.persim.lane_of(item[0])==lane for item in d.outbox)),
                    "SubmissionUncertain":V("b",lane in d.sms_uncertain),
                    "EmergencyNumbers":V("as",sorted(m.EMERGENCY)),
                    "Ussd":V("b",self.plan not in ("sms-only","voice-only","no-ussd")),
                    "UssdGeneration":V("t",self.ussd_owner[1] if self.ussd_owner and self.ussd_owner[0]==lane else 0),
                    "UssdState":m.PROPS[modem][d.persim.USSD]["State"],
                    "ReleaseAfterAnswer":V("b",hasattr(d,"voice_lane") and self.plan!="revoke-release"),
                    "Voice":V("b",self.plan!="sms-only"),
                    "Messaging":V("b",self.plan!="voice-only")}
            return V("a{oa{sv}}",lines)
        raise ValueError("unrecognized descriptor")

    def fresh_card(self,lane):
        self.generation[lane]+=10
        self.d.sms_centres[lane]=self.generation[lane]
        self.emit(self.m.ROOT,self.m.DBUS_PROPS,"PropertiesChanged",V("(sa{sv}as)",(EXT,{},["Lines"])))

    def incoming(self,lane,kind):
        m,d=self.m,self.d
        if not self.card(lane) or kind not in {"call","sms","receiving"}:
            raise ValueError("invalid test input")
        if kind=="call":
            if d.call_current():
                raise ValueError("already calling")
            d.call_lane=lane
            path=d.call_add(1,NUMBER,lane=lane,gen=self.generation[lane])
            d.call_state(path,d.RINGING_IN,2)
            d.announce(path)
            return path
        props=dict(m.SMS_PROPS,Number=V("s",NUMBER),Text=V("s","synthetic"),
                   State=V("u",2 if kind=="receiving" else 3))
        path=d.add("Sms",props)
        d.sms[path]={}
        d.persim.own(path,lane,self.generation[lane])
        d.sms_list()
        d.persim.message_signal(path,"Added",V("(ob)",(path,True)))
        return path

    def step(self,path,kind):
        m,d=self.m,self.d
        if path in d.calls:
            state={"active":d.ACTIVE,"ended":d.TERMINATED,"alerting":d.RINGING_OUT}[kind]
            self.pending_calls.discard(path)
            d.call_state(path,state,4 if state==d.TERMINATED else 3)
        elif path in d.sms and kind=="received":
            d.update(path,m.I+".Sms",State=V("u",3))
        elif path in d.sms and kind=="repeat":
            d.persim.message_signal(path,"Added",V("(ob)",(path,True)))
        else:
            raise ValueError("invalid step")

    def action(self,method,args,inv):
        d=self.d
        if method=="Reads":
            return inv.return_value(V("(a{su})",(dict(self.reads),)))
        if method=="Stats":
            return inv.return_value(V("(a{su})",(dict(self.count),)))
        if method=="Resolve":
            result,=args
            if result in ("ok","negative"):
                d.sent(result=="ok",17)
            elif result=="timeout":
                d.sms_abort_queue("Timeout")
            else:
                raise ValueError("invalid resolution")
        elif method=="Ussd":
            slot,mode=args
            if slot not in (1,2) or mode not in ("request","end","error","network-request","network-notification"):
                raise ValueError("invalid supplementary-service event")
            self.ussd_event(slot,mode)
        elif method=="Plan":
            choice,=args
            if choice in ("replace1","replace2"):
                self.fresh_card(int(choice[-1])-1)
            elif choice in ("","early-ack","legacy-route","non-fixture","wrong-version","wrong-slot","no-check",
                            "after-sms","after-call","sms-only","voice-only","no-ussd",
                            "uncertain-dial","uncertain-answer","uncertain-hangup","revoke-release"):
                self.plan=choice
            else:
                raise ValueError("invalid plan")
        elif method=="Incoming":
            slot,kind=args
            if slot not in (1,2):
                raise ValueError("invalid slot")
            return inv.return_value(V("(o)",(self.incoming(slot-1,kind),)))
        elif method=="Step":
            self.step(*args)
        else:
            raise ValueError("invalid action")
        inv.return_value(None)

    def call(self,bus,sender,path,iface,method,args,invocation):
        m,d=self.m,self.d
        if iface==EXT and path==m.ROOT and method=="CheckOperation":
            return self.check_operation(args.unpack(),invocation)
        if iface==m.DBUS_PROPS and path==m.ROOT and method=="Get":
            requested,key=args.unpack()
            if requested==EXT and key in ("Version","Lines","Capabilities","OperationOwners"):
                return invocation.return_value(V("(v)",(self.metadata(key),)))
        if iface==ACTIONS:
            with contextlib.redirect_stdout(io.StringIO()):
                return self.action(method,args.unpack(),invocation)
        if iface not in self.allowed:
            return super().call(bus,sender,path,iface,method,args,invocation)
        if method not in self.allowed[iface]:
            self.count["unsupported"]+=1
            return invocation.return_dbus_error(DBUS+".Error.UnknownMethod","operation unavailable")
        if method not in ("List","ListCalls"):
            owner=bus.call_sync(DBUS,"/org/freedesktop/DBus",DBUS,"GetNameOwner",
                                V("(s)",("org.ofono",)),None,Gio.DBusCallFlags.NO_AUTO_START,2000,None)
            if owner.unpack()!=(sender,):
                return invocation.return_dbus_error(DBUS+".Error.AccessDenied","adapter required")
        self.count[method]+=1
        with contextlib.redirect_stdout(io.StringIO()):
            d.call(bus,sender,path,iface,method,args,invocation)
            if ((method=="Create" and self.plan=="after-sms") or
                    (method=="CreateCall" and self.plan=="after-call")):
                self.plan=""
                self.fresh_card(d.persim.lane_for(path))


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--private-socket",type=Path,required=True)
    parser.add_argument("--reference",choices=("sms-ack","voice-ack","release-ack"),default="sms-ack")
    args=parser.parse_args()
    instance=ActiveProvider(args.private_socket,Source(args.reference,git_snapshot=True))
    print("READY",flush=True)
    GLib.MainLoop().run()
