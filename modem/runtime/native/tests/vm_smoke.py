"""Independent PyGObject client for an isolated Linux guest. No host bus."""
import hashlib
import json
import os
from pathlib import Path
import platform
import select
import subprocess
import tempfile

from gi.repository import Gio, GLib

MM = "org.freedesktop.ModemManager1"
MROOT = "/org/freedesktop/ModemManager1"
OM = "org.freedesktop.DBus.ObjectManager"
PROPS = "org.freedesktop.DBus.Properties"
EXT = "org.a22x.Telephony1"
TEST = "org.a22x.Replay1"
CONTROL = "/org/a22x/Replay"
OF = "org.ofono"
VOICE = MM+".Modem.Voice"
CALL = MM+".Call"
MSG = MM+".Modem.Messaging"
SMS = MM+".Sms"
NUMBER = "00000001"
V = GLib.Variant


def launch(args, env, children):
    process = subprocess.Popen(args, env=env, stdout=subprocess.PIPE, text=True)
    children.append(process)
    if not select.select([process.stdout], [], [], 30)[0]:
        raise TimeoutError("private process startup")
    marker = process.stdout.readline().strip()
    if not marker:
        raise RuntimeError("empty startup marker")
    return marker


def exercise(bus, restart):
    def call(name,path,iface,method,sig="",*args):
        return bus.call_sync(name,path,iface,method,V("("+sig+")",args),None,
                             Gio.DBusCallFlags.NO_AUTO_START,30000,None).unpack()
    def test(method,sig="",*args):
        return call(TEST,CONTROL,TEST,method,sig,*args)
    def get(path,iface,key):
        return call(MM,path,PROPS,"Get","ss",iface,key)[0]
    def owner(name):
        return call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus",
                    "GetNameOwner","s",name)[0]

    assert owner(MM) == owner(OF) == owner(TEST)
    assert call(MM,MROOT,OM,"GetManagedObjects") == ({},)
    test("SetLine","yts",1,8,"home")
    test("SetLine","yts",2,14,"roaming")
    lines = get(MROOT,EXT,"Lines")
    devices, = call(MM,MROOT,OM,"GetManagedObjects")
    radios, = call(OF,"/",OF+".Manager","GetModems")
    assert set(lines)==set(devices) and len(lines)==len(radios)==2
    for modem, info in sorted(lines.items()):
        slot,gen,radio = info["PhysicalSlot"], info["Generation"], info["OfonoPath"]
        assert radio in dict(radios)
        assert info["Sim"] == devices[modem][MM+".Modem"]["Sim"]
        before = test("Stats")
        path, = call(MM,modem,VOICE,"CreateCall","a{sv}",{"number":V("s",NUMBER)})
        assert get(path,CALL,"State")==0 and test("Stats")==before
        test("Expect","ytss",slot,gen,"dial","ok")
        call(MM,path,CALL,"Start")
        call(MM,path,CALL,"Start")
        assert test("Stats")== (before[0]+1,0)
        calls, = call(OF,radio,OF+".VoiceCallManager","GetCalls")
        assert len(calls)==1 and calls[0][1]["State"]=="dialing"
        test("Expect","ytss",slot,gen,"hangup","ok")
        call(OF,calls[0][0],OF+".VoiceCall","Hangup")
        assert get(path,CALL,"State")==7
        call(MM,modem,VOICE,"DeleteCall","o",path)
        assert call(MM,modem,VOICE,"ListCalls")==([],)
        test("Expect","ytss",slot,gen,"send","pending")
        pending, = call(OF,radio,OF+".MessageManager","SendMessage","ss",NUMBER,"test")
        assert pending.startswith(radio+"/")
        messages, = call(MM,modem,MSG,"List")
        assert len(messages)==1 and get(messages[0],SMS,"State")==4
        test("Resolve","ts",test("Stats")[1],"ok" if slot==1 else "reject")
        assert get(messages[0],SMS,"State")==(5 if slot==1 else 0)
        assert get(messages[0],SMS,"PduType")==2
        call(MM,modem,MSG,"Delete","o",messages[0])
    assert test("Stats")== (6,0)
    test("SetLine","yts",2,15,"absent")
    assert len(call(MM,MROOT,OM,"GetManagedObjects")[0])==1
    assert len(call(OF,"/",OF+".Manager","GetModems")[0])==1
    # A pending transmission on the surviving line must outlive a service
    # crash as an unresolved receipt, never as another outgoing request.
    radio, = [v["OfonoPath"] for v in lines.values() if v["PhysicalSlot"]==1]
    test("Expect","ytss",1,8,"send","pending")
    call(OF,radio,OF+".MessageManager","SendMessage","ss",NUMBER,"test")
    count, serial = test("Stats")
    assert count == 7 and serial != 0
    before_owner = owner(MM)
    restart()
    assert owner(MM) == owner(OF) == owner(TEST) != before_owner
    assert test("Stats") == (0,serial)
    assert call(MM,MROOT,OM,"GetManagedObjects") == ({},)
    test("SetLine","yts",1,9,"home")
    assert call(OF,radio,OF+".MessageManager","GetMessages") == ([],)
    receipt = test("Recovered")
    assert receipt[1:] == (serial,1,8,"send")
    try:
        test("Expect","ytss",1,9,"send","ok")
    except GLib.Error as error:
        assert Gio.DBusError.get_remote_error(error)==TEST+".Error.InProgress"
    else:
        raise AssertionError("unresolved request lost")
    test("Recover","ttytss",*receipt,"ok")
    assert test("Stats")== (0,0)
    return {"slots":2,"requests":7,"restart":"OFFLINE_PASS",
            "restart_resubmissions":0,"physical":"NOT_RUN"}


def main():
    if not __debug__:
        raise SystemExit("assertions required")
    program = Path(__file__).resolve().with_name("a22x-replay-bus")
    with tempfile.TemporaryDirectory(dir="/tmp",prefix="a22x-v5-bus-") as directory:
        path = Path(directory)
        socket = path/"bus"
        address = "unix:path="+str(socket)
        env = dict(os.environ, DBUS_SYSTEM_BUS_ADDRESS=address,DBUS_SESSION_BUS_ADDRESS=address)
        config = path/"bus.conf"
        config.write_text(f"""<busconfig>
          <type>session</type><listen>{address}</listen><auth>EXTERNAL</auth>
          <policy context="default"><allow send_destination="*"/><allow receive_sender="*"/>
            <allow own="*"/></policy>
        </busconfig>""")
        children = []
        try:
            actual = launch(["dbus-daemon","--nofork","--print-address=1","--config-file="+str(config)],env,children)
            assert actual.split(",")[0] == address
            flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
            bus = Gio.DBusConnection.new_for_address_sync(address,flags,None,None)
            try:
                command = [str(program),"--private-socket",str(socket)]
                assert launch(command,env,children) == "READY"
                def restart():
                    process = children[-1]
                    process.kill()
                    process.wait(timeout=10)
                    assert launch(command,env,children)=="READY"
                result = exercise(bus,restart)
            finally:
                bus.close_sync(None)
        finally:
            for process in reversed(children):
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)
                process.stdout.close()
        result.update(status="OFFLINE_PASS",arch=platform.machine(),kernel=platform.release(),
                      sha256=hashlib.sha256(program.read_bytes()).hexdigest())
        print("A22X_PRIVATE_BUS",json.dumps(result,sort_keys=True),flush=True)


if __name__ == "__main__":
    main()
