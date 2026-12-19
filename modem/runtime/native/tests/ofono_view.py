"""Black-box read-only oFono qualification over a SHA-locked D18 provider."""
import argparse
import contextlib
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import xml.etree.ElementTree as ET

import dbus
from gi.repository import GLib

from d18_provider import CONTROL, MARKER
from external_ofono import wait
from ofono_client import ARCHIVE_SHA256, clients
from private_fixture import INTROSPECT, MM, MROOT, OF, fixture, launch, stop
from reference import options, selection
from runner import SYSROOT, command, executable

BINARY = executable("a22x-ofono-view")
PROVIDER = Path(__file__).with_name("d18_provider.py")
SIM1, SIM2 = "/a22x_sim1", "/a22x_sim2"
PUBLISH = ["--publish-seconds", "30"]


def stats(f):
    return tuple(map(int,f.mm(MROOT,CONTROL,"Stats")))


def change(f, state):
    f.mm(MROOT,CONTROL,"Set","s",state)


@contextlib.contextmanager
def provider(f, source):
    cmd = [sys.executable, "-B", str(PROVIDER), "--private-socket", str(f.socket),
           "--reference", source.name]
    if source.git_snapshot:
        cmd.append("--git-snapshot")
    if source.tree is not None:
        cmd += ["--tree", str(source.tree)]
    proc, ready = launch(cmd, f.environment)
    try:
        if ready != "READY":
            raise RuntimeError("no D18 fixture")
        owner = str(f.bus.get_name_owner(MM))
        args = command(BINARY) + ["--private-socket", str(f.socket), "--mm-owner",
                                 owner, "--mm-pid", str(proc.pid)]
        yield proc, args
    finally:
        stop(proc)


def invoke(f, args, mode=None, failure=None):
    before = f.bus.name_has_owner(OF)
    result = subprocess.run(args+(mode or ["--observe"]), env=f.environment,
                            capture_output=True, timeout=10, text=True)
    assert f.bus.name_has_owner(OF) == before
    assert MARKER not in result.stdout+result.stderr
    if failure:
        assert not result.stdout and result.returncode != 0
        assert json.loads(result.stderr) == {"result":"REFUSED","error":failure}
        return
    assert not result.stderr and result.returncode == 0
    data = json.loads(result.stdout)
    assert set(data)=={"contract","result","read_only","published","lines","registered","roaming","lte",
                       "elapsed_us","process_cpu_ns","rss_kib","pss_kib","slot_mask"}
    assert data["elapsed_us"]>0 and data["slot_mask"].bit_count()==data["lines"]
    assert data["process_cpu_ns"] > 0
    if not SYSROOT:
        assert data["rss_kib"] >= data["pss_kib"] > 0
    assert data["contract"]==1 and data["result"]=="OBSERVED" and data["read_only"]
    assert not data["published"]
    return tuple(data[key] for key in ("lines","registered","roaming","lte"))


@contextlib.contextmanager
def published(f, args, duration=30):
    proc, ready = launch(args+["--publish-seconds",str(duration)], f.environment)
    try:
        assert ready=="READY" and f.bus.name_has_owner(OF)
        assert f.bus.get_name_owner(OF) != f.bus.get_name_owner(MM)
        yield proc
    finally:
        stop(proc)


def modems(f):
    return dict(f.of("/","Manager","GetModems"))


def properties(f, path, interface):
    return f.of(path,interface,"GetProperties")


def take(f):
    modems(f)
    loop=GLib.MainContext.default()
    while loop.pending():
        loop.iteration(False)
    entries, f.signals=f.signals,[]
    return [entry for entry in entries if entry[1].startswith(OF+".")]


def refused(f, expected, *args):
    try:
        f.of(*args)
    except dbus.DBusException as error:
        assert error.get_dbus_name()==expected,error.get_dbus_name()
    else:
        raise AssertionError("method should have failed")


def reference_client(f, script):
    assert f.environment["DBUS_SYSTEM_BUS_ADDRESS"]==f.address
    result = subprocess.run([sys.executable,"-I","-B","-"],env=f.environment,input=script,
                            timeout=10,capture_output=True,check=True)
    output = result.stdout.decode()
    assert MARKER not in output and not result.stderr
    assert set(row.split()[1] for row in output.splitlines() if row.startswith("[ /"))=={SIM1,SIM2}
    for text in ("Status = registered","Status = roaming","Technology = lte","Strength = 64"):
        assert text in output,text
    for private in ("SubscriberIdentity","CardIdentifier","SubscriberNumbers","Serial","VoiceCallManager",
                    "MessageManager","SupplementaryServices","ConnectionManager"):
        assert private not in output,private


def discovery(f, script):
    roots = ET.fromstring(f.call(OF,"/",INTROSPECT,"Introspect"))
    assert {node.get("name") for node in roots.findall("node")}=={SIM1[1:],SIM2[1:]}
    radios=modems(f)
    assert set(radios)=={SIM1,SIM2}
    for slot, path in enumerate([SIM1,SIM2],1):
        fields=radios[path]
        assert fields==properties(f,path,"Modem")
        assert fields["Name"]==f"A22x SIM {slot}"
        assert fields["Online"] and fields["Powered"] and fields["Type"]=="test"
        assert set(fields["Interfaces"])=={OF+".SimManager",OF+".NetworkRegistration"}
        assert set(fields["Features"])=={"sim","net"}
        sim=properties(f,path,"SimManager")
        assert sim["Present"] and sim["PinRequired"]=="none"
        net=properties(f,path,"NetworkRegistration")
        assert net["Mode"]=="auto-only"
        assert net["Technology"]=="lte" and net["Status"]==("registered" if slot==1 else "roaming")
        if slot==1:
            assert isinstance(net["Strength"],dbus.Byte) and net["Strength"]==64
        else:
            assert "Strength" not in net
        assert MARKER not in str((fields,sim,net))
    reference_client(f,script)
    reads=stats(f)
    refused(f,OF+".Error.NotImplemented",SIM1,"Modem","SetProperty","sv","Online",dbus.Boolean(False))
    refused(f,OF+".Error.NotImplemented",SIM1,"NetworkRegistration","Register")
    refused(f,OF+".Error.NotImplemented",SIM2,"SimManager","EnterPin","ss","pin","synthetic")
    refused(f,"org.freedesktop.DBus.Error.InvalidArgs",SIM1,"Modem","GetProperties","s","extra")
    refused(f,"org.freedesktop.DBus.Error.UnknownMethod",SIM2,"Modem","Unknown")
    refused(f,"org.freedesktop.DBus.Error.UnknownInterface",SIM2,"MessageManager","GetMessages")
    assert reads==stats(f)==(1,2,0,0)
    take(f)


def lifecycle(f):
    change(f,"refresh")
    wait(lambda:properties(f,SIM1,"NetworkRegistration").get("Strength")==81)
    events=take(f)
    assert len(events)==1 and events[0][:4]==(SIM1,OF+".NetworkRegistration","PropertyChanged","sv")
    assert events[0][4]==["Strength",81]
    change(f,"stale")
    wait(lambda:"Strength" not in properties(f,SIM1,"NetworkRegistration"))
    change(f,"search")
    wait(lambda:properties(f,SIM1,"NetworkRegistration")["Status"]=="searching")
    network=properties(f,SIM1,"NetworkRegistration")
    assert "Strength" not in network and "Technology" not in network and not network["Name"]
    change(f,"locked")
    wait(lambda:properties(f,SIM2,"SimManager").get("PinRequired")=="pin")
    assert properties(f,SIM2,"SimManager")["Present"]
    assert OF+".NetworkRegistration" not in modems(f)[SIM2]["Interfaces"]
    assert not modems(f)[SIM2]["Online"]
    change(f,"inactive")
    wait(lambda:properties(f,SIM2,"SimManager").get("PinRequired")=="none")
    assert properties(f,SIM2,"SimManager")["Present"]
    assert OF+".NetworkRegistration" not in modems(f)[SIM2]["Interfaces"]
    change(f,"no-card")
    wait(lambda:not properties(f,SIM2,"SimManager")["Present"])
    change(f,"both")
    wait(lambda:properties(f,SIM2,"SimManager")["Present"])
    take(f)
    change(f,"absent")
    wait(lambda:SIM2 not in modems(f))
    refused(f,"org.freedesktop.DBus.Error.UnknownObject",SIM2,"SimManager","GetProperties")
    events=take(f)
    assert [(s[2],str(s[4][0])) for s in events]==[("ModemRemoved",SIM2)]
    change(f,"both")
    wait(lambda:SIM2 in modems(f))
    assert [(s[2],str(s[4][0])) for s in take(f)]==[("ModemAdded",SIM2)]
    change(f,"replug")
    events=wait(lambda:take(f))
    if len(events)==1:
        events.extend(wait(lambda:take(f)))
    assert [(s[2],str(s[4][0])) for s in events]==[("ModemRemoved",SIM2),("ModemAdded",SIM2)]
    assert stats(f)[2:]==(0,0)


def examine(source,script):
    with fixture(start=False) as f, provider(f,source) as (_,args):
        assert stats(f)==(0,0,0,0)
        invoke(f,args[:-1]+[str(int(args[-1])+1)],failure="Owner")
        invoke(f,args[:-3]+[f.bus.get_unique_name()]+args[-2:],failure="Owner")
        assert stats(f)==(0,0,0,0)
        assert invoke(f,args)==(2,2,1,2)
        assert stats(f)==(1,2,0,0)
        positive = {"both":(2,2,1,2), "absent":(1,1,0,1), "slot2":(1,1,1,1),
                    "locked":(2,1,0,1), "foreign":(1,1,0,1), "ipc1":(2,2,1,2)}
        for state,expected in positive.items():
            change(f,state)
            assert invoke(f,args)==expected,state
        for state in ("duplicate","alias","bad-plugin","bad-state","nonboolean","malformed"):
            change(f,state)
            invoke(f,args,failure="Shape")
        change(f,"none")
        invoke(f,args,failure="NoModem")
        change(f,"missing")
        invoke(f,args,failure="Read")
        assert stats(f)[2:]==(0,1)
    for conflict in (None,OF,MM):
        with fixture(start=False,activatable=conflict) as f, provider(f,source) as (_,args):
            if conflict is None:
                assert f.bus.request_name(OF,4)==1
            invoke(f,args,PUBLISH,"Conflict")
            assert stats(f)==(0,0,0,0)
            assert invoke(f,args)==(2,2,1,2)
            if conflict is None:
                assert f.bus.get_name_owner(OF)==f.bus.get_unique_name()
    with fixture(start=False) as f, provider(f,source) as (p,args):
        with published(f,args) as view:
            discovery(f,script)
            lifecycle(f)
            p.terminate()
            p.wait(timeout=5)
            assert view.wait(timeout=5)==75
            assert not f.bus.name_has_owner(OF)
        with provider(f,source) as (_,fresh):
            invoke(f,args,PUBLISH,"Owner")
            assert stats(f)==(0,0,0,0)
            with published(f,fresh,1) as proc:
                assert len(modems(f))==2
                assert proc.wait(timeout=5)==0
                done=json.loads(proc.stdout.readline())
                assert done["published"] and done["read_only"] and done["result"]=="RELEASED"
                assert not f.bus.name_has_owner(OF)
            assert stats(f)==(1,2,0,0)


def main():
    if not __debug__:
        raise SystemExit("test requires assertions")
    parser=options(argparse.ArgumentParser())
    parser.add_argument("archive",type=Path)
    args=parser.parse_args()
    source=selection(args)
    digest=hashlib.sha256(BINARY.read_bytes()).hexdigest()
    examine(source,clients(args.archive)["list-modems"])
    assert hashlib.sha256(BINARY.read_bytes()).hexdigest()==digest
    print(json.dumps(dict(result="OFFLINE_PASS",source=source.evidence(),program_sha256=digest,
                          qemu_user=bool(SYSROOT),independent_client="oFono 2.19 list-modems",
                          source_archive_sha256=ARCHIVE_SHA256,synthetic_slots=2,commands=0,
                          active_and_activatable="REFUSED",owner_loss="EXIT",
                          timed_release="PASS",physical="NOT_RUN"),indent=2))


if __name__=="__main__":
    main()
