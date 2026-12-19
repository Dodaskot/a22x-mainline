"""Independent PyGObject discovery check, isolated guest bus and synthetic MM.

Place next to the read-only ELF. No system or desktop session bus access.
"""
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import select
import stat
import subprocess
import sys
import tempfile

from gi.repository import Gio, GLib

MM="org.freedesktop.ModemManager1"
ROOT="/org/freedesktop/ModemManager1"
MODEM=MM+".Modem"
NET=MODEM+".Modem3gpp"
SIM=MM+".Sim"
PROPS="org.freedesktop.DBus.Properties"
OM="org.freedesktop.DBus.ObjectManager"
DBUS="org.freedesktop.DBus"
DPATH="/org/freedesktop/DBus"
OF="org.ofono"
V=GLib.Variant
TIMEOUT=30


def connect(socket):
    if (not re.fullmatch(r"/tmp/a22x-v5-bus-[a-zA-Z0-9_]{6,}/bus", str(socket))
            or socket.resolve(strict=True)!=socket or not socket.is_socket()
            or stat.S_IMODE(socket.parent.stat().st_mode)!=0o700):
        raise ValueError("private socket required")
    flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT|Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
    return Gio.DBusConnection.new_for_address_sync("unix:path="+str(socket),flags,None,None)


def call(bus,name,path,iface,method,sig="",*args):
    return bus.call_sync(name,path,iface,method,V("("+sig+")",args),None,
                         Gio.DBusCallFlags.NO_AUTO_START,TIMEOUT*1000,None).unpack()


def provider(socket):
    bus=connect(socket)
    cards=set()
    views={}
    for slot,radio,card in [(1,42,19),(2,17,7)]:
        path=ROOT+"/Modem/"+str(radio)
        sim=ROOT+"/SIM/"+str(card)
        cards.add(sim)
        views[path]={MODEM:{
            "DeviceIdentifier":V("s","a22x-modem" if slot==1 else "a22x-slot2"),
            "Plugin":V("s","a22x" if slot==1 else "a22x-ipc1"),
            "State":V("i",8),"PowerState":V("u",3 if slot==1 else 0),
            "Sim":V("o",sim),"UnlockRequired":V("u",1),"AccessTechnologies":V("u",16384),
            "SignalQuality":V("(ub)",(81,slot==1)),"CurrentCapabilities":V("u",8)},
            NET:{"RegistrationState":V("u",1 if slot==1 else 5),"EnabledFacilityLocks":V("u",0)}}

    def dispatch(conn,sender,path,iface,method,params,inv):
        if path==ROOT and iface==OM and method=="GetManagedObjects":
            inv.return_value(V("(a{oa{sa{sv}}})",(views,)))
        elif path in cards and iface==PROPS and method=="Get" and params.unpack()==(SIM,"Active"):
            inv.return_value(V("(v)",(V("b",True),)))
        else:
            inv.return_dbus_error(DBUS+".Error.UnknownMethod","no control")

    def register(path,iface,methods):
        xml=f'<node><interface name="{iface}">{methods}</interface></node>'
        info=Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0]
        assert bus.register_object(path,info,dispatch,None,None)
    register(ROOT,OM,'<method name="GetManagedObjects"><arg direction="out" type="a{oa{sa{sv}}}"/></method>')
    for path in cards:
        register(path,PROPS,'<method name="Get"><arg direction="in" type="s"/><arg direction="in" type="s"/>'
                            '<arg direction="out" type="v"/></method>')
    assert call(bus,DBUS,DPATH,DBUS,"RequestName","su",MM,4)==(1,)
    print(bus.get_unique_name(),flush=True)
    GLib.MainLoop().run()


def main():
    if not __debug__:
        raise SystemExit("test requires assertions")
    if len(sys.argv)==3 and sys.argv[1]=="--fixture":
        provider(Path(sys.argv[2]))
        return
    if len(sys.argv)!=1:
        raise SystemExit("no arguments expected")
    script=Path(__file__).resolve()
    binary=script.with_name("a22x-ofono-view")
    digest=hashlib.sha256(binary.read_bytes()).hexdigest()
    with tempfile.TemporaryDirectory(dir="/tmp",prefix="a22x-v5-bus-") as directory:
        path=Path(directory)
        socket=path/"bus"
        address="unix:path="+str(socket)
        env=dict(os.environ,DBUS_SYSTEM_BUS_ADDRESS=address,DBUS_SESSION_BUS_ADDRESS=address)
        conf=path/"bus.conf"
        conf.write_text(f"""<busconfig><type>session</type><listen>{address}</listen><auth>EXTERNAL</auth>
          <policy context="default"><allow send_destination="*"/><allow receive_sender="*"/>
            <allow own="*"/></policy></busconfig>""")
        children=[]

        def launch(args):
            proc=subprocess.Popen(args,env=env,stdout=subprocess.PIPE,text=True)
            children.append(proc)
            if not select.select([proc.stdout],[],[],TIMEOUT)[0]:
                raise TimeoutError("private process startup")
            marker=proc.stdout.readline().strip()
            if not marker:
                raise RuntimeError("empty startup marker")
            return proc,marker

        try:
            _,actual=launch(["dbus-daemon","--nofork","--print-address=1","--config-file="+str(conf)])
            assert actual.split(",")[0]==address
            bus=connect(socket)
            try:
                peer,owner=launch([sys.executable,"-B",script,"--fixture",socket])
                assert call(bus,DBUS,DPATH,DBUS,"GetNameOwner","s",MM)==(owner,)
                cmd=[binary,"--private-socket",socket,"--mm-owner",owner,"--mm-pid",str(peer.pid)]
                def has_name():
                    return call(bus,DBUS,DPATH,DBUS,"NameHasOwner","s",OF)[0]
                seen=subprocess.run(cmd+["--observe"],env=env,capture_output=True,check=True,
                                    text=True,timeout=TIMEOUT)
                before=json.loads(seen.stdout)
                assert before["slot_mask"]==3 and before["registered"]==2
                assert before["lte"]==2 and before["roaming"]==1 and before["read_only"]
                assert not has_name() and not before["published"]
                assert before["process_cpu_ns"] > 0
                adapter,ready=launch(cmd+["--publish-seconds","5"])
                assert ready=="READY" and has_name()
                radios,=call(bus,OF,"/",OF+".Manager","GetModems")
                assert set(dict(radios))=={"/a22x_sim1","/a22x_sim2"}
                for path,fields in radios:
                    assert fields["Type"]=="test" and fields["Online"]
                    assert set(fields["Interfaces"])=={OF+".SimManager",OF+".NetworkRegistration"}
                    sim,=call(bus,OF,path,OF+".SimManager","GetProperties")
                    assert sim["Present"] and sim["PinRequired"]=="none"
                    net,=call(bus,OF,path,OF+".NetworkRegistration","GetProperties")
                    assert net["Status"]==("registered" if path.endswith("1") else "roaming")
                    assert net["Technology"]=="lte"
                assert adapter.wait(timeout=TIMEOUT)==0 and not has_name()
                end=json.loads(adapter.stdout.readline())
                assert end["result"]=="RELEASED" and end["published"] and end["read_only"]
                assert end["process_cpu_ns"] > 0
                assert call(bus,DBUS,DPATH,DBUS,"GetNameOwner","s",MM)==(owner,)
            finally:
                bus.close_sync(None)
        finally:
            for proc in reversed(children):
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=TIMEOUT)
                proc.stdout.close()
    assert hashlib.sha256(binary.read_bytes()).hexdigest()==digest
    print("A22X_OFONO_VIEW",json.dumps(dict(status="OFFLINE_PASS",arch=platform.machine(),
          kernel=platform.release(),program_sha256=digest,physical="NOT_RUN",commands=0,
          synthetic=True,observed=before,published=end),sort_keys=True),flush=True)


if __name__=="__main__":
    main()
