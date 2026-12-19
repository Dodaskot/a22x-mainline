"""Independent clients and negative cases; fixtures are isolated per test."""
import json
from pathlib import Path
import subprocess
import time
import unittest
import xml.etree.ElementTree as ET

import dbus

from private_fixture import (
    CALL, INTROSPECT, MM, MODEM, MROOT, MSG, OF, OM, PROPS, REG, SIM,
    SIMPLE, SMS, TEST, VOICE, fixture,
)

NUMBER = "00000001"
M1, M2 = MROOT + "/Modem/42", MROOT + "/Modem/17"
O1, O2 = "/radio_blue", "/radio_orange"
CORE = MM + ".Error.Core."
FDO = "org.freedesktop.DBus.Error."


def metadata(interface):
    result = {}
    for kind in ("method", "property", "signal"):
        for member in interface.findall(kind):
            key = kind, member.get("name")
            if key in result:
                raise ValueError(f"duplicate declaration {key}")
            default = "in" if kind == "method" else "out"
            result[key] = (member.get("type"), member.get("access"),
                           [(a.get("type"), a.get("direction", default)) for a in member.findall("arg")])
    return result


class Lifecycle(unittest.TestCase):
    def setUp(self):
        manager = fixture()
        f = self.f = manager.__enter__()
        self.addCleanup(manager.__exit__, None,None,None)
        self.assertEqual(f.mm(MROOT,OM,"GetManagedObjects"), {})
        self.assertEqual(f.of("/", "Manager", "GetModems"), [])
        f.line(1,8,"home")
        f.line(2,14,"roaming")
        f.take()

    def refused(self, error, method, *args):
        with self.assertRaises(dbus.DBusException) as result:
            method(*args)
        self.assertEqual(result.exception.get_dbus_name(),error)

    def draft(self, modem=M2):
        return self.f.mm(modem,VOICE,"CreateCall","a{sv}",{"number":NUMBER})

    def sms(self, modem=M2):
        return self.f.mm(modem,MSG,"Create","a{sv}",{"number":NUMBER,"text":"тест"})

    def test_optional_extension_and_stale_generation(self):
        f = self.f
        interface = "org.a22x.Telephony1"
        props = f.mm(MROOT,PROPS,"GetAll","s",interface)
        self.assertEqual(props["Version"],1)
        self.assertEqual(props["Lines"][M2]["PhysicalSlot"],2)
        self.assertEqual(props["Lines"][M2]["Generation"],14)
        self.assertEqual(props["Lines"][M2]["OfonoPath"],O2)
        self.assertFalse(props["Capabilities"]["DualIms"])
        self.assertEqual(props["Capabilities"]["MaxConcurrentCalls"],1)
        f.mm(MROOT,interface,"SetDefault","sot","voice",M1,8)
        f.mm(MROOT,interface,"SetDefault","sot","sms",M2,14)
        self.assertEqual(f.get(MROOT,interface,"Defaults"),{"voice":M1,"sms":M2,"data":"/"})
        self.assertEqual(len([s for s in f.take() if s[0] == MROOT and s[4][0] == interface]),2)
        f.line(2,15,"home")
        self.assertEqual(f.get(MROOT,interface,"Defaults"),{"voice":M1,"sms":"/","data":"/"})
        self.refused(interface+".Error.WrongState",f.mm,MROOT,interface,"SetDefault","sot","sms",M2,14)
        self.refused(interface+".Error.Unsupported",f.mm,MROOT,interface,"SetDefault","sot","data",M2,15)

    def test_explicit_synthetic_subscriptions(self):
        def read(f,modem):
            card=f.get(modem,MODEM,"Sim")
            self.assertEqual(f.get(card,SIM,"Imsi"),"")
            self.assertEqual(f.get(card,SIM,"Eid"),"")
            return f.get(card,SIM,"SimIdentifier")
        for modem in (M1,M2):
            self.assertEqual(read(self.f,modem),"")
        with fixture(start=False) as f:
            f.command.append("--synthetic-subscriptions")
            for generation in (21,31):
                f.start()
                f.line(1,generation,"home")
                f.line(2,generation,"roaming")
                self.assertEqual(read(f,M1),"fixture-subscription-A")
                self.assertEqual(read(f,M2),"fixture-subscription-B")
                f.line(2,generation+1,"absent")
                self.assertEqual(read(f,M1),"fixture-subscription-A")
                f.line(2,generation+2,"home")
                self.assertEqual(read(f,M2),"fixture-subscription-B")
                self.assertEqual(f.test("Stats"),(0,0))
                f.shutdown()
            f.command.append("--synthetic-subscriptions")
            refused=subprocess.run(f.command,env=f.environment,capture_output=True,timeout=10)
            self.assertNotEqual(refused.returncode,0)
            self.assertFalse(f.bus.name_has_owner(MM))

    def test_exact_mm_api(self):
        f = self.f
        names = set()
        for path in (MROOT,M1,M2,f.get(M2,MODEM,"Sim"),self.draft(),self.sms()):
            xml = ET.fromstring(f.mm(path, INTROSPECT,"Introspect"))
            for iface in xml.findall("interface"):
                name = iface.get("name")
                if not name.startswith(MM):
                    continue
                names.add(name)
                reference = Path("/usr/share/dbus-1/interfaces") / (name+".xml")
                self.assertEqual(metadata(iface),metadata(ET.parse(reference).find("interface")),name)
                properties = f.mm(path,PROPS,"GetAll","s",name)
                self.assertEqual(set(properties), {p.get("name") for p in iface.findall("property")})
        self.assertEqual(names, {MM,MODEM,REG,SIMPLE,VOICE,MSG,SIM,SMS,CALL})

    def test_simple_status_uses_current_line_and_unsigned_state(self):
        import gi
        gi.require_version("ModemManager","1.0")
        from gi.repository import Gio, ModemManager
        f = self.f
        flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
        bus = Gio.DBusConnection.new_for_address_sync(f.address,flags,None,None)
        self.addCleanup(bus.close_sync,None)
        manager = ModemManager.Manager.new_sync(bus,Gio.DBusObjectManagerClientFlags.DO_NOT_AUTO_START,None)
        for modem,expected in ((M1,1),(M2,5)):
            self.assertIsInstance(f.get(modem,MODEM,"State"),dbus.Int32)
            fields = f.mm(modem,SIMPLE,"GetStatus")
            self.assertIsInstance(fields["state"],dbus.UInt32)
            self.assertEqual(fields,{"state":8,"access-technologies":1<<14,"signal-quality":(0,False),
                                     "m3gpp-registration-state":expected})
            status = manager.get_object(modem).get_modem_simple().get_status_sync(None)
            self.assertEqual(status.get_state(),8)
            self.assertEqual(status.get_3gpp_registration_state(),expected)
            self.assertEqual(status.get_access_technologies(),1<<14)
        f.line(1,8,"searching")
        self.assertEqual(f.mm(M1,SIMPLE,"GetStatus"),{"state":7})
        self.assertEqual(f.mm(M2,SIMPLE,"GetStatus")["m3gpp-registration-state"],5)
        f.line(2,15,"pin")
        self.assertNotIn(SIMPLE,f.mm(MROOT,OM,"GetManagedObjects")[M2])
        self.assertEqual(f.test("Stats"),(0,0))

    def test_independent_mmcli(self):
        f = self.f
        listing = f.cli("-L")
        self.assertIn(M1,listing)
        self.assertIn(M2,listing)
        for path,slot,generation,status in [(M1,1,8,"home"),(M2,2,14,"roaming")]:
            result = json.loads(f.cli("-J","-m",path))["modem"]
            self.assertEqual(result["3gpp"]["registration-state"],status)
            self.assertEqual(result["generic"]["sim"],f.get(path,MODEM,"Sim"))
            self.assertEqual(result["generic"]["access-technologies"],["lte"])
            f.cli("-m",path,"--voice-create-call=number="+NUMBER)
            call, = f.mm(path,VOICE,"ListCalls")
            self.assertEqual(f.get(call,CALL,"State"),0)
            f.expect(slot,generation,"dial")
            f.cli("-o",call,"--start")
            self.assertIn("dialing",f.cli("-o",call))
            f.expect(slot,generation,"hangup")
            f.cli("-o",call,"--hangup")
            f.cli("-m",path,"--voice-delete-call="+call)
            f.cli("-m",path,"--messaging-create-sms=number="+NUMBER+",text=test")
            sms, = f.mm(path,MSG,"List")
            f.expect(slot,generation,"send")
            f.cli("-s",sms,"--send")
            self.assertEqual(f.get(sms,SMS,"State"),5)
            f.cli("-m",path,"--messaging-delete-sms="+sms)
            self.assertEqual(f.mm(path,MSG,"List"),[])
        self.assertEqual(f.test("Stats"),(6,0))

    def test_call_order_and_shared_owner(self):
        f = self.f
        self.assertEqual(f.bus.get_name_owner(MM),f.bus.get_name_owner(OF))
        call = self.draft()
        self.assertEqual(f.test("Stats"),(0,0))
        self.assertEqual(f.of(O2,"VoiceCallManager","GetCalls"),[])
        self.assertEqual([(i,m,s) for _,i,m,s,_ in f.take()],[
            (PROPS,"PropertiesChanged","sa{sv}as"),(VOICE,"CallAdded","o")])
        self.refused(CORE+"InvalidArgs",f.mm,M1,VOICE,"DeleteCall","o",call)
        f.test("SetDefault","sy","voice",1)
        f.take()
        f.expect(2,14,"dial")
        f.mm(call,CALL,"Start")
        f.mm(call,CALL,"Start")
        self.assertEqual(f.test("Stats"),(1,0))
        self.assertEqual([(i,m,s) for _,i,m,s,_ in f.take()],[
            (PROPS,"PropertiesChanged","sa{sv}as"),(CALL,"StateChanged","iiu"),
            (OF+".VoiceCallManager","CallAdded","oa{sv}")])
        self.refused(CORE+"InProgress",self.draft,M1)
        self.assertEqual(f.of(O1,"VoiceCallManager","GetCalls"),[])
        (other,props), = f.of(O2,"VoiceCallManager","GetCalls")
        self.assertEqual(props["State"],"dialing")
        f.test("Progress","os",call,"alerting")
        f.mm(call,CALL,"Start")
        self.assertEqual(f.test("Stats"),(1,0))
        f.test("Progress","os",call,"active")
        self.refused(CORE+"WrongState",f.mm,call,CALL,"Start")
        f.mm(M1,VOICE,"HangupAll")
        self.assertEqual(f.get(call,CALL,"State"),4)
        f.expect(2,14,"hangup")
        f.of(other,"VoiceCall","Hangup")
        self.assertEqual(f.get(call,CALL,"State"),7)
        self.assertEqual(f.of(O2,"VoiceCallManager","GetCalls"),[])
        self.refused(FDO+"UnknownObject",f.of,other,"VoiceCall","GetProperties")
        f.mm(M2,VOICE,"DeleteCall","o",call)
        self.refused(FDO+"UnknownObject",f.get,call,CALL,"State")

    def test_refused_unsent_draft_releases_voice(self):
        f = self.f
        for line in (M1, M2):
            call = self.draft(line)
            f.take()
            self.refused(CORE+"Unsupported",f.mm,call,CALL,"Start")
            self.assertEqual(f.get(call,CALL,"State"),7)
            self.assertEqual(f.get(call,CALL,"StateReason"),6)
            events = f.take()
            self.assertEqual([(i,m,s) for _,i,m,s,_ in events],[
                (PROPS,"PropertiesChanged","sa{sv}as"),(CALL,"StateChanged","iiu")])
            self.assertEqual(tuple(events[1][4]),(0,7,6))
            self.refused(CORE+"WrongState",f.mm,call,CALL,"Start")
            self.assertEqual(f.test("Stats"),(0,0))
        self.assertEqual(f.test("VoiceCounts"),(2,4,0))
        call = self.draft(M1)
        f.expect(1,8,"dial","unknown")
        self.refused(CORE+"Timeout",f.mm,call,CALL,"Start")
        before = f.test("Stats")
        self.assertEqual(before[0],1)
        self.assertNotEqual(before[1],0)
        self.refused(CORE+"InProgress",f.mm,call,CALL,"Start")
        self.refused(CORE+"InProgress",f.mm,M1,VOICE,"DeleteCall","o",call)
        self.refused(CORE+"InProgress",self.draft,M2)
        self.assertEqual(f.test("VoiceCounts"),(4,6,1))
        self.assertEqual(f.test("Stats"),before)
        self.assertEqual(f.get(call,CALL,"State"),0)
        f.test("Resolve","ts",before[1],"reject")
        self.assertEqual(f.get(call,CALL,"State"),7)
        self.assertNotEqual(self.draft(M2),call)

    def test_delete_waits_for_confirmed_release(self):
        f = self.f
        call = self.draft()
        f.expect(2,14,"dial")
        f.mm(call,CALL,"Start")
        f.expect(2,14,"hangup","reject")
        self.refused(CORE+"Failed", f.mm,M2,VOICE,"DeleteCall","o",call)
        self.assertEqual(f.mm(M2,VOICE,"ListCalls"),[call])
        self.assertEqual(f.get(call,CALL,"State"),1)
        f.expect(2,14,"hangup")
        f.mm(M2,VOICE,"DeleteCall","o",call)
        self.assertEqual(f.mm(M2,VOICE,"ListCalls"),[])
        self.assertEqual(f.of(O2,"VoiceCallManager","GetCalls"),[])

    def test_attribution_and_failures(self):
        f = self.f
        sms = self.sms()
        self.assertEqual(f.test("Stats"),(0,0))
        self.assertEqual([(path,i,m,s) for path,i,m,s,_ in f.take()],[
            (M2,PROPS,"PropertiesChanged","sa{sv}as"),(M2,MSG,"Added","ob")])
        f.test("SetDefault","sy","sms",1)
        f.expect(2,14,"send","reject")
        self.refused(CORE+"Failed",f.mm,sms,SMS,"Send")
        self.refused(CORE+"WrongState",f.mm,sms,SMS,"Send")
        self.assertEqual(f.get(sms,SMS,"State"),0)
        self.assertEqual(f.get(sms,SMS,"PduType"),2)
        self.refused(CORE+"InvalidArgs",f.mm,M1,MSG,"Delete","o",sms)
        f.mm(M2,MSG,"Delete","o",sms)
        f.take()
        for slot,generation,path,radio in ((1,8,M1,O1),(2,14,M2,O2)):
            args = ("IncomingSms","yttss",slot,generation,1,"TEST","same")
            message = f.test(*args)
            self.refused(TEST+".Error.WrongState", f.test,*args)
            self.assertEqual(f.mm(path,MSG,"List"),[message])
            self.assertEqual(f.get(message,SMS,"State"),3)
            self.refused(CORE+"WrongState",f.mm,message,SMS,"Send")
            events = f.take()
            self.assertEqual([(p,a[1]) for p,i,n,_,a in events if i==MSG and n=="Added"],[(path,True)])
            self.assertEqual([(p,a[1]["Sender"]) for p,i,n,_,a in events if n=="IncomingMessage"],[(radio,"TEST")])
        self.assertEqual(f.test("Stats"),(1,0))

    def test_lost_receipt_is_not_a_retry(self):
        f = self.f
        sms = self.sms()
        f.expect(2,14,"send","unknown")
        self.refused(CORE+"Timeout",f.mm,sms,SMS,"Send")
        self.refused(CORE+"InProgress",f.mm,sms,SMS,"Send")
        self.refused(CORE+"InProgress",f.mm,M2,MSG,"Delete","o",sms)
        self.refused(TEST+".Error.WrongState",f.test,"Resolve","ts",999,"ok")
        count, serial = f.test("Stats")
        self.assertEqual(count,1)
        self.assertGreater(serial,0)
        f.test("Resolve","ts",serial,"ok")
        self.assertEqual(f.get(sms,SMS,"State"),5)
        self.refused(CORE+"WrongState",f.mm,sms,SMS,"Send")
        self.assertEqual(f.test("Stats"),(1,0))

    def test_mmcli_waits_for_exact_send_acknowledgement(self):
        f = self.f
        for n,outcome in enumerate(("ok","reject","unknown","hotplug"),1):
            with self.subTest(outcome=outcome):
                sms = self.sms()
                f.expect(2,14,"send","pending")
                command = ["mmcli","--test-session","--timeout=45","-s",sms,"--send"]
                send = subprocess.Popen(command,env=f.environment,stdout=subprocess.PIPE,
                                        stderr=subprocess.PIPE,text=True)
                try:
                    end = time.monotonic()+5
                    while f.get(sms,SMS,"State")!=4 and time.monotonic()<end:
                        time.sleep(.005)
                    self.assertEqual(f.get(sms,SMS,"State"),4)
                    count, serial = f.test("Stats")
                    self.assertEqual(count,n)
                    self.assertNotEqual(serial,0)
                    self.refused(CORE+"InProgress",f.mm,sms,SMS,"Send")
                    self.refused(CORE+"InProgress",f.mm,M2,MSG,"Delete","o",sms)
                    self.refused(TEST+".Error.WrongState",f.test,"Resolve","ts",serial+1,"ok")
                    # Give an incorrectly early reply time to reach the independent client.
                    with self.assertRaises(subprocess.TimeoutExpired):
                        send.wait(timeout=.12)
                    if outcome=="hotplug":
                        f.line(2,15,"absent")
                    elif outcome=="unknown":
                        self.refused(TEST+".Error.Timeout",f.test,"Resolve","ts",serial,outcome)
                    else:
                        f.test("Resolve","ts",serial,outcome)
                    output,errors = send.communicate(timeout=5)
                    if outcome=="ok":
                        self.assertEqual(send.returncode,0,errors)
                        self.assertEqual(f.get(sms,SMS,"State"),5)
                    else:
                        self.assertNotEqual(send.returncode,0,output)
                        expected = {"hotplug":"WrongState","unknown":"Timeout","reject":"Failed"}
                        self.assertIn(CORE+expected[outcome],errors)
                        if outcome!="hotplug":
                            self.assertEqual(f.get(sms,SMS,"State"),0)
                    if outcome=="unknown":
                        self.assertEqual(f.test("Stats"),(n,serial))
                        f.test("Resolve","ts",serial,"reject")
                    if outcome=="hotplug":
                        self.assertEqual(f.test("Stats"),(n,serial))
                        self.refused(TEST+".Error.WrongState",f.test,"Resolve","ts",serial,"ok")
                    else:
                        self.assertEqual(f.get(sms,SMS,"DeliveryState"),0x100)
                        f.mm(M2,MSG,"Delete","o",sms)
                    self.assertEqual(f.test("Stats"),(n,0))
                finally:
                    if send.poll() is None:
                        send.kill()
                    send.communicate(timeout=5)

    def test_mmcli_multipart_requires_ordered_proof(self):
        f=self.f
        sms=f.mm(M2,MSG,"Create","a{sv}",{"number":"+1 (23).45","text":"a"*307})
        self.assertEqual(f.get(sms,SMS,"Number"),"+12345")
        self.assertEqual(f.test("SmsProgress"),(0,0,0,0))
        f.expect(2,14,"send","pending")
        cmd=["mmcli","--test-session","--timeout=45","-s",sms,"--send"]
        with subprocess.Popen(cmd,env=f.environment,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True) as proc:
            try:
                end=time.monotonic()+5
                while f.get(sms,SMS,"State")!=4 and time.monotonic()<end:
                    time.sleep(.005)
                count,serial=f.test("Stats")
                self.assertEqual(count,1)
                self.refused(TEST+".Error.InvalidArgs",f.test,"Resolve","ts",serial,"ok")
                for n in (1,2,3):
                    self.assertEqual(f.test("SmsProgress"),(n,serial,n,3))
                    self.assertEqual(f.get(sms,SMS,"State"),4)
                    self.refused(TEST+".Error.WrongState",f.test,"ResolvePart","tys",serial,n-1,"ok")
                    self.refused(TEST+".Error.WrongState",f.test,"ResolvePart","tys",serial,n+1,"ok")
                    self.refused(TEST+".Error.WrongState",f.test,"ResolvePart","tys",serial+1,n,"ok")
                    with self.assertRaises(subprocess.TimeoutExpired):
                        proc.wait(timeout=.08)
                    f.test("ResolvePart","tys",serial,n,"ok")
                output,errors=proc.communicate(timeout=5)
                self.assertEqual(proc.returncode,0,errors)
                self.assertEqual(f.get(sms,SMS,"State"),5)
                self.assertEqual(f.get(sms,SMS,"DeliveryState"),0x100)
                self.assertEqual(f.test("SmsProgress"),(3,0,0,0))
                self.assertEqual(f.test("Stats"),(1,0))
                self.refused(TEST+".Error.WrongState",f.test,"ResolvePart","tys",serial,3,"ok")
            finally:
                if proc.poll() is None:
                    proc.kill()

    def test_mmcli_status_sequence_and_report_reference(self):
        f=self.f
        sms=f.mm(M2,MSG,"Create","a{sv}",{"number":NUMBER,"text":"a"*307})
        f.expect(2,14,"send","events")
        command=["mmcli","--test-session","--timeout=45","-s",sms,"--send"]
        with subprocess.Popen(command,env=f.environment,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True) as proc:
            try:
                end=time.monotonic()+5
                while f.get(sms,SMS,"State")!=4 and time.monotonic()<end:
                    time.sleep(.005)
                count,serial=f.test("Stats")
                self.assertEqual(count,0)
                self.assertNotEqual(serial,0)
                def event(seq,kind,ref=0,slot=2,gen=14):
                    f.test("SmsEvidence","tyttsy",serial,slot,gen,seq,kind,ref)
                self.refused(TEST+".Error.InProgress",f.test,"ResolvePart","tys",serial,1,"ok")
                self.refused(TEST+".Error.WrongState",event,1,"centre",0,2,13)
                event(1,"centre",slot=1,gen=8)
                event(2,"accepted",20)
                self.assertEqual(f.test("SmsPhase"),(1,10))
                self.assertEqual(f.test("SmsProgress"),(0,serial,1,3))
                event(3,"centre")
                self.assertEqual(f.test("Stats"),(1,serial))
                event(3,"accepted",20)
                event(4,"incomplete")
                event(5,"generic-submit-ok")
                for n in (1,2,3):
                    self.assertEqual(f.test("SmsProgress"),(n,serial,n,3))
                    self.assertEqual(f.get(sms,SMS,"State"),4)
                    self.assertEqual(f.get(sms,SMS,"MessageReference"),0)
                    self.assertEqual(f.test("SmsPhase"),(1,1))
                    with self.assertRaises(subprocess.TimeoutExpired):
                        proc.wait(timeout=.04)
                    event(5+n,"accepted",21+n)
                _,errors=proc.communicate(timeout=5)
                self.assertEqual(proc.returncode,0,errors)
                self.assertEqual(f.test("SmsPhase"),(1,0))
                self.assertEqual(f.get(sms,SMS,"MessageReference"),24)
                self.assertEqual(f.get(sms,SMS,"State"),5)
                self.assertEqual(f.get(sms,SMS,"DeliveryState"),0x100)
                changes=[args[1] for path,iface,method,_,args in f.take()
                         if path==sms and iface==PROPS and method=="PropertiesChanged"]
                self.assertEqual(changes,[{"State":4},{"State":5,"MessageReference":24}])
                self.refused(TEST+".Error.WrongState",event,9,"accepted",99)
                self.assertEqual(f.test("Stats"),(1,0))
            finally:
                if proc.poll() is None:
                    proc.kill()

    def test_status_errors_and_generation_withdrawal(self):
        for fault in ("invalid-centre","generic-lookup-failure","negative",
                      "generic-submit-failure","write","write-lookup","replace","replace-lookup"):
            with self.subTest(fault=fault),fixture() as f:
                submit=fault in ("negative","generic-submit-failure","write","replace")
                f.line(1,8,"home")
                f.expect(1,8,"send","events")
                f.of(O1,"MessageManager","SendMessage","ss",NUMBER,"a"*161)
                sms,=f.mm(M1,MSG,"List")
                _,serial=f.test("Stats")
                if submit:
                    f.test("SmsEvidence","tyttsy",serial,1,8,1,"centre",0)
                if fault.startswith("write"):
                    f.test("SmsWriteFailed","t",serial)
                elif fault.startswith("replace"):
                    f.line(1,9,"home")
                else:
                    f.test("SmsEvidence","tyttsy",serial,1,8,2,fault,0)
                unresolved=fault in ("replace","write")
                self.assertEqual(f.test("Stats"),(int(submit),serial if unresolved else 0))
                self.assertEqual(f.test("SmsPhase"),(1,0))
                if not fault.startswith("replace"):
                    self.assertEqual(f.get(sms,SMS,"State"),0)
                    self.assertEqual(f.get(sms,SMS,"MessageReference"),0)
                self.refused(TEST+".Error.WrongState",f.test,"SmsEvidence","tyttsy",serial,1,8,3,"accepted",7)
                if unresolved:
                    self.refused(TEST+".Error.InProgress",f.expect,1,8,"send","events")
                self.assertEqual(f.test("SmsProgress")[0],int(submit))

    def test_multipart_no_resume_after_failure_or_owner_loss(self):
        for reason in ("negative","unknown","searching","replace","restart"):
            with self.subTest(reason=reason),fixture() as f:
                f.line(1,8,"home")
                f.expect(1,8,"send","pending")
                f.of(O1,"MessageManager","SendMessage","ss",NUMBER,"ї"*135)
                sms,=f.mm(M1,MSG,"List")
                _,serial=f.test("Stats")
                self.assertEqual(f.test("SmsProgress"),(1,serial,1,3))
                f.test("ResolvePart","tys",serial,1,"ok")
                self.assertEqual(f.test("SmsProgress"),(2,serial,2,3))
                if reason=="negative":
                    f.test("ResolvePart","tys",serial,2,"reject")
                elif reason=="unknown":
                    self.refused(TEST+".Error.Timeout",f.test,"ResolvePart","tys",serial,2,"unknown")
                    self.assertEqual(f.get(sms,SMS,"State"),0)
                    self.refused(CORE+"InProgress",f.mm,sms,SMS,"Send")
                    self.refused(TEST+".Error.WrongState",f.test,"ResolvePart","tys",serial,1,"ok")
                    f.test("ResolvePart","tys",serial,2,"ok")
                elif reason=="searching":
                    f.line(1,8,"searching")
                    f.test("ResolvePart","tys",serial,2,"ok")
                    f.line(1,8,"home")
                elif reason=="replace":
                    f.line(1,9,"home")
                    self.refused(TEST+".Error.WrongState",f.test,"ResolvePart","tys",serial,2,"ok")
                    self.assertEqual(f.mm(M1,MSG,"List"),[])
                else:
                    f.service.kill()
                    f.shutdown()
                    f.start()
                    f.line(1,9,"home")
                    self.assertEqual(f.test("Stats"),(0,serial))
                    self.assertEqual(f.test("SmsProgress"),(0,0,0,0))
                    self.refused(TEST+".Error.InProgress",f.expect,1,9,"send")
                    proof=f.test("Recovered")
                    self.assertEqual(proof[1],serial)
                    f.test("Recover","ttytss",*proof,"reject")
                    self.assertEqual(f.test("Stats"),(0,0))
                    self.assertEqual(f.mm(M1,MSG,"List"),[])
                    continue
                self.assertEqual(f.test("Stats"),(1,0))
                self.assertEqual(f.test("SmsProgress"),(2,0,0,0))
                if reason!="replace":
                    self.assertEqual(f.get(sms,SMS,"State"),0)
                    self.refused(CORE+"WrongState",f.mm,sms,SMS,"Send")

    def test_multipart_invalid_before_submission(self):
        f=self.f
        for number,text in [("123",""),("0"*21,"text"),("++123","text"),("01","x"*(255*153+1))]:
            self.refused(CORE+"InvalidArgs",f.mm,M1,MSG,"Create","a{sv}",{"number":number,"text":text})
        bad=f.mm(M1,MSG,"Create","a{sv}",{"number":NUMBER,"text":"😀"*(255*33+1)})
        f.expect(1,8,"send")
        self.refused(CORE+"InvalidArgs",f.mm,bad,SMS,"Send")
        self.assertEqual(f.get(bad,SMS,"State"),0)
        self.assertEqual(f.test("Stats"),(0,0))
        self.assertEqual(f.test("SmsProgress"),(0,0,0,0))
        self.assertFalse((f.socket.parent/"transaction.v1").exists())
        good=f.mm(M1,MSG,"Create","a{sv}",{"number":NUMBER,"text":"a"*(255*153)})
        f.mm(good,SMS,"Send")
        self.assertEqual(f.get(good,SMS,"State"),5)
        self.assertEqual(f.test("SmsProgress"),(255,0,0,0))
        self.assertEqual(f.test("Stats"),(1,0))

    def test_sms_method_attempts_include_refusals(self):
        f = self.f
        self.assertEqual(f.test("SmsCounts"),(0,0,0))
        self.refused(CORE+"InvalidArgs",f.mm,M1,MSG,"Create","a{sv}",{"number":NUMBER})
        message = self.sms()
        f.expect(2,14,"send")
        f.mm(message,SMS,"Send")
        self.refused(CORE+"WrongState",f.mm,message,SMS,"Send")
        f.mm(M2,MSG,"Delete","o",message)
        self.refused(FDO+"UnknownObject",f.mm,message,SMS,"Send")
        self.refused(CORE+"NotFound",f.mm,M2,MSG,"Delete","o",message)
        self.assertEqual(f.test("SmsCounts"),(2,3,2))
        self.assertEqual(f.test("Stats"),(1,0))

    def test_owner_crash_with_pending_send(self):
        f = self.f
        f.expect(2,14,"send","pending")
        f.of(O2,"MessageManager","SendMessage","ss",NUMBER,"private message")
        old, = f.mm(M2,MSG,"List")
        count, serial = f.test("Stats")
        self.assertEqual(count,1)
        self.refused(TEST+".Error.InProgress",f.test,"Recovered")
        marker = f.socket.parent/"transaction.v1"
        self.assertEqual(marker.stat().st_mode & 0o7777,0o600)
        record = marker.read_bytes()
        self.assertEqual(len(record),38)
        self.assertNotIn(NUMBER.encode(),record)
        self.assertNotIn(b"private message",record)

        f.service.kill()
        f.shutdown()
        f.start()
        self.assertEqual(f.mm(MROOT,OM,"GetManagedObjects"), {})
        self.assertEqual(f.test("Stats"),(0,serial))
        self.assertEqual(marker.read_bytes(),record)
        proof = f.test("Recovered")
        self.assertEqual(proof,(int(old.rsplit("/",1)[1]),serial,2,14,"send"))
        self.refused(TEST+".Error.WrongState",f.test,"Resolve","ts",serial,"ok")
        f.line(1,9,"home")
        f.line(2,15,"home")
        self.assertEqual(f.mm(M2,MSG,"List"), [])
        self.assertEqual(f.of(O2,"MessageManager","GetMessages"), [])
        self.refused(TEST+".Error.InProgress",f.expect,1,9,"send")
        self.refused(OF+".Error.InProgress",f.of,O1,"VoiceCallManager","Dial","ss",NUMBER,"")
        new = self.sms(M1)
        self.assertNotEqual(old,new)
        self.refused(CORE+"InProgress",f.mm,new,SMS,"Send")
        for field,value in enumerate((proof[0]+1,proof[1]+1,1,15,"dial")):
            wrong = list(proof)
            wrong[field] = value
            self.refused(TEST+".Error.WrongState",f.test,"Recover","ttytss",*wrong,"ok")
        for uncertain in ("unknown","pending"):
            self.refused(TEST+".Error.Timeout",f.test,"Recover","ttytss",*proof,uncertain)
        self.assertEqual(marker.read_bytes(),record)
        f.test("Recover","ttytss",*proof,"ok")
        self.assertFalse(marker.exists())
        self.refused(TEST+".Error.NotFound",f.test,"Recovered")
        self.assertEqual(f.get(new,SMS,"State"),0)
        self.assertEqual(f.test("Stats"),(0,0))
        f.expect(1,9,"send","unknown")
        self.refused(CORE+"Timeout",f.mm,new,SMS,"Send")
        _, fresh = f.test("Stats")
        self.assertNotEqual(fresh,serial)
        self.refused(TEST+".Error.WrongState",f.test,"Resolve","ts",serial,"ok")
        f.test("Resolve","ts",fresh,"reject")
        self.assertFalse(marker.exists())
        self.assertEqual(f.test("Stats"),(1,0))

    def test_unknown_dial_across_two_restarts(self):
        f = self.f
        draft = self.draft()
        f.expect(2,14,"dial","unknown")
        self.refused(CORE+"Timeout",f.mm,draft,CALL,"Start")
        _, serial = f.test("Stats")
        for _ in range(2):
            f.shutdown()
            f.start()
            f.line(2,15,"home")
            self.assertEqual(f.mm(M2,VOICE,"ListCalls"),[])
            self.assertEqual(f.of(O2,"VoiceCallManager","GetCalls"),[])
            self.assertEqual(f.test("Stats"),(0,serial))
            proof = f.test("Recovered")
            self.assertEqual(proof[1:],(serial,2,14,"dial"))
            self.refused(TEST+".Error.InProgress",f.expect,2,15,"dial")
        f.test("Recover","ttytss",*proof,"reject")
        self.assertEqual(f.test("Stats"),(0,0))
        self.assertFalse((f.socket.parent/"transaction.v1").exists())

    def test_removed_card_receipt_can_only_release_fence(self):
        f = self.f
        f.expect(2,14,"send","pending")
        f.of(O2,"MessageManager","SendMessage","ss",NUMBER,"test")
        _, serial = f.test("Stats")
        f.line(2,15,"absent")
        f.line(2,16,"home")
        self.refused(TEST+".Error.InProgress",f.expect,2,16,"send")
        self.refused(TEST+".Error.WrongState",f.test,"Resolve","ts",serial,"ok")
        self.assertEqual(f.test("Stats"),(1,0))
        self.assertFalse((f.socket.parent/"transaction.v1").exists())
        self.assertEqual(f.mm(M2,MSG,"List"),[])
        self.assertEqual(f.of(O2,"MessageManager","GetMessages"),[])
        f.expect(2,16,"send")
        f.mm(self.sms(),SMS,"Send")
        self.assertEqual(f.test("Stats"),(2,0))

    def test_refuse_to_overwrite_unexpected_journal(self):
        f = self.f
        sms = self.sms()
        f.expect(2,14,"send")
        marker = f.socket.parent/"transaction.v1"
        marker.write_bytes(b"unexpected")
        self.refused(CORE+"Protocol",f.mm,sms,SMS,"Send")
        self.assertEqual(f.test("Stats"),(0,0))
        self.assertEqual(marker.read_bytes(),b"unexpected")
        self.refused(TEST+".Error.Protocol",f.expect,1,8,"dial")

    def test_spacebar_empty_data_with_text(self):
        f = self.f
        for path,slot,generation in ((M1,1,8),(M2,2,14)):
            fields = {"number":NUMBER,"text":"тест","data":dbus.ByteArray(b"")}
            sms = f.mm(path,MSG,"Create","a{sv}",fields)
            self.assertEqual(f.get(sms,SMS,"Text"),"тест")
            self.assertEqual(bytes(f.get(sms,SMS,"Data")),b"")
            self.assertEqual(f.get(sms,SMS,"State"),0)
            for data in (dbus.ByteArray(b"test"),dbus.UInt32(0),dbus.Array([],signature="s")):
                self.refused(CORE+"InvalidArgs",f.mm,path,MSG,"Create","a{sv}",{**fields,"data":data})
            self.refused(CORE+"InvalidArgs",f.mm,path,MSG,"Create","a{sv}",
                         {"number":NUMBER,"data":dbus.ByteArray(b"")})
            self.assertEqual(f.mm(path,MSG,"List"),[sms])
            f.expect(slot,generation,"send")
            f.mm(sms,SMS,"Send")
            self.assertEqual(f.get(sms,SMS,"State"),5)
        self.assertEqual(f.test("Stats"),(2,0))

    def test_chatty_relative_validity_and_delivery_request(self):
        f = self.f
        def validity(minutes,kind=1):
            return dbus.Struct((dbus.UInt32(kind),dbus.UInt32(minutes,variant_level=1)),signature="uv")
        for path,slot,generation in ((M1,1,8),(M2,2,14)):
            fields = {"number":NUMBER,"text":"synthetic","validity":validity(635040),
                      "delivery-report-request":dbus.Boolean(True)}
            message = f.mm(path,MSG,"Create","a{sv}",fields)
            self.assertEqual(f.get(message,SMS,"Validity"),(1,635040))
            self.assertTrue(f.get(message,SMS,"DeliveryReportRequest"))
            f.expect(slot,generation,"send")
            f.mm(message,SMS,"Send")
            self.assertEqual(f.get(message,SMS,"State"),5)
            self.assertEqual(f.get(message,SMS,"DeliveryState"),0x100)
            self.assertEqual(f.get(message,SMS,"DischargeTimestamp"),"")
            self.assertEqual(f.mm(path,MSG,"List"),[message])
            for key,invalid,code in [
                ("validity",validity(635041),"InvalidArgs"),
                ("validity",validity(1,2),"Unsupported"),
                ("validity",dbus.Struct((dbus.UInt32(1), dbus.String("minutes",variant_level=1)),signature="uv"),"InvalidArgs"),
                ("delivery-report-request",dbus.UInt32(1),"InvalidArgs")]:
                self.refused(CORE+code, f.mm,path,MSG,"Create","a{sv}",{**fields,key:invalid})

    def test_hotplug_lock_and_flight(self):
        f = self.f
        call = self.draft()
        sms = self.sms()
        f.take()
        f.line(2,15,"absent")
        events = [m for _,_,m,_,_ in f.take()]
        self.assertLess(events.index("CallDeleted"),events.index("InterfacesRemoved"))
        self.assertLess(events.index("Deleted"),events.index("InterfacesRemoved"))
        self.assertEqual(list(f.mm(MROOT,OM,"GetManagedObjects")),[M1])
        self.refused(TEST+".Error.WrongState",f.line,2,15,"home")
        f.line(2,16,"pin")
        self.assertEqual(f.get(M2,MODEM,"UnlockRequired"),2)
        self.assertNotIn(VOICE,f.mm(MROOT,OM,"GetManagedObjects")[M2])
        self.assertNotIn(OF+".VoiceCallManager",f.of(O2,"Modem","GetProperties")["Interfaces"])
        self.assertEqual(f.of(O2,"SimManager","GetProperties")["PinRequired"],"pin")
        f.line(2,16,"home")
        self.refused(FDO+"UnknownObject",f.mm,call,CALL,"Start")
        self.refused(FDO+"UnknownObject",f.mm,sms,SMS,"Send")
        self.assertEqual(f.mm(M2,VOICE,"ListCalls"),[])
        self.assertEqual(f.mm(M2,MSG,"List"),[])
        f.line(2,17,"offline")
        f.line(1,9,"offline")
        self.assertEqual(f.of("/","Manager","GetModems"),[])
        self.assertEqual(f.test("Stats"),(0,0))

    def test_invalid_or_unsupported_requests(self):
        f = self.f
        self.refused(CORE+"InvalidArgs",f.mm,M1,MSG,"Create","a{sv}",{"number":NUMBER})
        self.refused(CORE+"Unsupported",f.mm,M1,MSG,"Create","a{sv}",
                     {"number":NUMBER,"data":dbus.ByteArray(b"test")})
        self.refused(CORE+"Unsupported",f.mm,M1,VOICE,"Transfer")
        self.refused(CORE+"InvalidArgs",f.mm,M1,VOICE,"CreateCall","a{sv}",{"number":dbus.UInt32(1)})
        self.refused(FDO+"InvalidArgs",f.mm,M1,VOICE,"ListCalls","u",1)
        self.refused(FDO+"UnknownMethod",f.mm,M1,VOICE,"Missing")
        self.refused(FDO+"UnknownProperty",f.get,M1,MODEM,"Missing")
        self.refused(FDO+"PropertyReadOnly",f.mm,M1,PROPS,"Set","ssv",MODEM,"Model","ignored")
        self.refused(OF+".Error.NotImplemented",f.of,O1,"VoiceCallManager","Dial","ss",NUMBER,"enabled")
        self.refused(OF+".Error.NotImplemented",f.of,O2,"MessageManager","SetProperty","sv","UseDeliveryReports",True)
        self.assertEqual(f.test("Stats"),(0,0))


class BusOwnership(unittest.TestCase):
    def test_corrupt_transaction_refuses_startup(self):
        for kind in ("short","torn","mode","hardlink","symlink"):
            with self.subTest(kind=kind), fixture() as f:
                f.line(2,14,"home")
                f.expect(2,14,"send","pending")
                f.of(O2,"MessageManager","SendMessage","ss",NUMBER,"test")
                f.shutdown()
                marker = f.socket.parent/"transaction.v1"
                original = marker.read_bytes()
                other = marker.with_suffix(".other")
                if kind=="short":
                    marker.write_bytes(original[:10])
                elif kind=="torn":
                    marker.write_bytes(original[:-1]+bytes([original[-1]^16]))
                elif kind=="mode":
                    marker.chmod(0o644)
                elif kind=="hardlink":
                    other.hardlink_to(marker)
                else:
                    marker.rename(other)
                    marker.symlink_to(other.name)
                trial = subprocess.run(f.command,env=f.environment,capture_output=True,text=True,timeout=10)
                self.assertNotEqual(trial.returncode,0)
                self.assertIn("unreadable transaction record",trial.stderr)
                self.assertTrue(marker.exists())
                self.assertNotIn(TEST,f.bus.list_names())

    def test_conflict_detected_without_name_theft(self):
        for name in (OF,MM):
            for active in (True,False):
                with self.subTest(name=name, active=active), fixture(start=False,activatable=None if active else name) as f:
                    if active:
                        f.bus.request_name(name,dbus.bus.NAME_FLAG_DO_NOT_QUEUE)
                    trial = subprocess.run(f.command,env=f.environment,capture_output=True,text=True,timeout=4)
                    self.assertNotEqual(trial.returncode,0)
                    self.assertIn("bus conflict",trial.stderr)
                    self.assertNotIn(TEST,f.bus.list_names())
                    if active:
                        self.assertEqual(f.bus.get_name_owner(name),f.bus.get_unique_name())
                    else:
                        self.assertNotIn(name,f.bus.list_names())


if __name__ == "__main__":
    unittest.main(verbosity=2)
