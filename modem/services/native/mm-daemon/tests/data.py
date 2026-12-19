"""Independent libmm-glib and dbus-python clients. No network or real helper."""
import argparse
import json
from pathlib import Path
import subprocess
import time
import dbus
import dbus.lowlevel as wire
from gi.repository import GLib
from staged import MM, MROOT, M1, M2, SIMPLE, MODEM, SIM, PROGRAM, SYSROOT, sha, snapshot, secondary
from audio import pair
from private_fixture import PROPS
NM="org.freedesktop.NetworkManager"
ROOT="/org/freedesktop/NetworkManager"
BEARER=MM+".Bearer"
PATH=ROOT+"/Settings/7"
DEVICE=ROOT+"/Devices/7"
ACTIVE=ROOT+"/ActiveConnection/7"
UUID="e7399d42-b16c-4cb7-b8a0-a6b37da8d384"
MODEMS=[M1,M2]
BEARERS=[MROOT+"/Bearer/0",MROOT+"/Bearer/2"]
PORTS=["a22x-sim1","a22x-sim2"]
IDS=["a22x-modem","a22x-slot2"]
U=dbus.UInt32
P=dbus.ObjectPath
A=lambda seq:dbus.Array([P(p) for p in seq], signature="o")

def spin(test,seconds=8):
    deadline=time.monotonic()+seconds
    context=GLib.MainContext.default()
    while time.monotonic()<deadline:
        while context.pending():
            context.iteration(False)
        if test():return
        time.sleep(.002)
    raise RuntimeError("private reply timeout")

class Network:
    def __init__(self,f,slot):
        self.f=f
        self.slot=slot
        self.bus=dbus.bus.BusConnection(f.address)
        self.bus.add_message_filter(self.handler)
        self.writes=[]
        self.calls=[]
        self.errors=[]
        self.profile="correct"
        self.state=30
        self.on_read=None
        assert self.bus.request_name(NM,dbus.bus.NAME_FLAG_DO_NOT_QUEUE)==1
    def close(self):
        self.bus.close()
        assert not self.errors,self.errors
    def handler(self,conn,m):
        if m.get_type()!=wire.MESSAGE_TYPE_METHOD_CALL:return
        try:
            assert m.get_sender()==self.f.bus.get_name_owner(MM)
            assert m.get_destination()==conn.get_unique_name() and not m.get_auto_start()
            method=m.get_member()
            self.calls.append(method)
            reply=wire.MethodReturnMessage(m)
            path=m.get_path()
            k=self.slot
            active=self.state!=30
            if method=="ListConnections":
                reply.append(A([PATH]),signature="ao")
            elif method=="GetAll":
                name,=m.get_args_list()
                if path==ROOT and name==NM:
                    fields=dict(NetworkingEnabled=True,WwanEnabled=True,WwanHardwareEnabled=True,
                                Devices=A([DEVICE]),ActiveConnections=A([ACTIVE] if active else []))
                elif path==DEVICE and name==NM+".Device":
                    fields=dict(Managed=True,Autoconnect=True,DeviceType=U(8),State=U(self.state),
                                StateReason=dbus.Struct([U(self.state),U(0)],signature="uu"),
                                Udi=MODEMS[k],Interface=PORTS[k],IpInterface="a22x0",
                                ActiveConnection=P(ACTIVE if active else "/"),AvailableConnections=A([PATH]))
                elif path==DEVICE and name==NM+".Device.Modem":
                    fields={"DeviceId":IDS[k]}
                elif path==ACTIVE and name==NM+".Connection.Active":
                    fields=dict(Type="gsm",Uuid=UUID,Devices=A([DEVICE]),Connection=P(PATH),State=U(1 if self.state==40 else 2))
                elif path==PATH and name==NM+".Settings.Connection":
                    fields=dict(VersionId=dbus.UInt64(11))
                else:raise AssertionError((path,name))
                reply.append(fields,signature="a{sv}")
            elif method=="GetSettings":
                assert path==PATH
                con={"type":"gsm","uuid":UUID,"autoconnect":True,"interface-name":PORTS[k]}
                gsm={"device-id":IDS[k]}
                if self.profile=="wrong-device":gsm["device-id"]=IDS[1-k]
                if self.profile=="wrong-port":con["interface-name"]=PORTS[1-k]
                if self.profile=="old-id":gsm["sim-id"]="a22x-slot2"
                reply.append({"connection":con,"gsm":gsm,"ipv4":{"route-metric":dbus.Int64(1040)}},signature="a{sa{sv}}")
                if self.on_read:
                    cb,self.on_read=self.on_read,None
                    cb()
            else:
                self.writes.append(method)
                raise AssertionError("unexpected outgoing method")
            conn.send_message(reply)
        except Exception as e:
            self.errors.append((type(e).__name__,str(e)))
            conn.send_message(wire.ErrorMessage(m,NM+".Error.Failed","synthetic fixture rejected the call"))
        return dbus.lowlevel.HANDLER_RESULT_HANDLED

    def request(self,path,iface,method,sig="",*args):
        reply=[]
        self.bus.call_async(MM,path,iface,method,sig,args,
                reply_handler=lambda *v:reply.append((True,v)),
                error_handler=lambda e:reply.append((False,e.get_dbus_name())),timeout=6)
        spin(lambda:reply)
        return reply[0]

def cli(f,*args):
    with subprocess.Popen(["mmcli","--test-session","--timeout=5",*args],
                          env=f.environment,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True) as proc:
        spin(lambda:proc.poll() is not None,10)
        out,err=proc.communicate(timeout=1)
        assert not proc.returncode,(args,out[-180:],err[-180:])
        return out

def counts(root):
    path=root/"link.count"
    return path.read_text().splitlines() if path.exists() else []

def select(root,k):
    (root/"etc/a22x/data-sim").write_text(f"{k+1}\n")
    (root/"n084/data_lane").write_text(f"lane={k} phase=5 want=0 step=0 fail=0 switches=0\n")

def activation(args):
    with pair(args) as (f,n,root):
        nm=Network(f,1)
        nm.state=40
        try:
            choice=root/"etc/a22x/data-sim"
            new_choice=choice.with_suffix(".new")
            new_choice.write_text("2\n")
            new_choice.replace(choice)
            spin(lambda:"GetSettings" in nm.calls)
            old=snapshot(f)[0]
            m=M2
            for profile in ["wrong-device","wrong-port","old-id"]:
                nm.profile=profile
                ok,reason=nm.request(m,SIMPLE,"Connect","a{sv}",{"ip-type":U(4)})
                assert (ok,reason)==(False,MM+".Error.Core.WrongState"),(profile,reason)
            assert not counts(root)
            nm.profile="correct"
            nm.on_read=lambda:secondary(root/"n084",epoch=6,boundary=12)
            ok,reason=nm.request(m,SIMPLE,"Connect","a{sv}",{"ip-type":U(4)})
            assert not ok and reason==MM+".Error.Core.WrongState",reason
            newer=snapshot(f)[0]
            assert old[M1]==newer[M1] and newer[M2][2]>old[M2][2]
            assert not counts(root) and not nm.writes
            # A new activation with this generation must re-read the profile.
            before=nm.calls.count("GetSettings")
            def fresh_lane():
                select(root,1)
                return False
            # This fixture only emulates the asynchronous lane readback.
            nm.on_read=lambda: GLib.timeout_add(450,fresh_lane)
            ok,reason=nm.request(m,SIMPLE,"Connect","a{sv}",{"ip-type":U(4)})
            assert ok and list(reason)==[BEARERS[1]],(reason,nm.calls)
            assert nm.calls.count("GetSettings")>=before+2
            assert f.get(BEARERS[1],BEARER,"Connected") and not f.get(M1,MODEM,"Bearers")
            assert set(counts(root))=={"ip","iptables","ip6tables"}
            assert not list((root/"var/lib/a22x-mm-native").glob("pending.*"))
            assert not nm.writes
            n.quiet(.01)
            return dict(refused=3,retired=1,admitted=1,controls=len(nm.writes),helpers=len(counts(root)))
        finally:nm.close()


def check(args,k):
    with pair(args) as (f,n,root):
        select(root,k)
        nm=Network(f,k)
        try:
            modem=MODEMS[k]
            bearer=BEARERS[k]
            for i,path in enumerate(MODEMS):
                assert f.get(path,MODEM,"PrimaryPort")==PORTS[i]
                assert f.get(path,MODEM,"DeviceIdentifier")==IDS[i]
                assert not f.get(f.get(path,MODEM,"Sim"),SIM,"SimIdentifier")
                assert f.get(path,MODEM,"SupportedIpFamilies")==7
                assert not f.mm(path,MODEM,"ListBearers")
            spin(lambda:"ListConnections" in nm.calls)
            spin(lambda:"GetSettings" in nm.calls)
            assert not counts(root)
            for path,fields in [
                (MODEMS[1-k],{}),(modem,{"apn-type":U(8)}),(modem,{"ip-type":"4"}),
                (modem,{"allow-roaming":U(0)}),
            ]:
                ok,reason=nm.request(path,SIMPLE,"Connect","a{sv}",fields)
                assert not ok and reason.startswith(MM+".Error."),(k,path,reason)
            assert not counts(root)
            cli(f,"-m",str(k),"--simple-connect=ip-type=ipv4v6")
            assert f.get(bearer,BEARER,"Connected")
            assert f.get(bearer,BEARER,"Interface")=="a22x0"
            assert f.get(bearer,BEARER,"Ip4Config")["address"]=="192.0.2.3"
            assert f.get(bearer,BEARER,"Ip6Config")["address"]=="2001:db8::11"
            assert f.get(modem,MODEM,"State")==11
            assert list(f.mm(modem,MODEM,"ListBearers"))==[bearer]
            assert not f.get(MODEMS[1-k],MODEM,"Bearers")
            detail=cli(f,"-b",bearer,"-K")
            assert "192.0.2.3" in detail and "2001:db8::11" in detail
            assert set(counts(root))=={"ip","iptables","ip6tables"},counts(root)
            cli(f,"-m",str(k),"--simple-disconnect")
            assert not f.get(bearer,BEARER,"Connected")
            assert f.get(bearer,BEARER,"Ip4Config")=={"method":U(0)}
            assert not list(f.mm(modem,MODEM,"ListBearers"))
            assert not list((root/"var/lib/a22x-mm-native").glob("pending.*"))
            assert not nm.writes
            n.quiet(.01)
            return dict(slot=k+1,reads=len(nm.calls),helpers=len(counts(root)))
        finally:nm.close()

if __name__=="__main__":
    if not __debug__:raise SystemExit(2)
    parser=argparse.ArgumentParser()
    parser.add_argument("--contract",type=Path,required=True)
    opt=parser.parse_args()
    print(json.dumps(dict(program=sha(PROGRAM),qemu=bool(SYSROOT),result="OFFLINE_PASS",
        slots=[check(opt,k) for k in (0,1)],activation=activation(opt),physical="NOT_RUN"),sort_keys=True))
