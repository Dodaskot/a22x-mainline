"""Private selected MM and session relay. Only mock audio children, FIFO and private sockets."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import subprocess

from staged import (M1,M2,MROOT,MM,PROGRAM,RUN,SYSROOT,fixture,prepare,secondary,sha,snapshot,wait,write,
                    refused)
from selected import EXPECTED,checked_unit,manager,snapshot_files
from n084 import Nodes,NUMBER,VOICE,CALL,CORE,own
from private_fixture import PROPS,launch,stop
from runner import command

AUDIO="org.a22x.CallAudio"
SESSION="org.mobian_project.CallAudio"
KEYS={"Speaker","Mute","BluetoothRequested","BluetoothActive","BluetoothBlocked"}


@contextlib.contextmanager
def pair(options, *, unit_kind="ok",prepare_inputs=None,adapters=False,stable_events=False):
    assert sha(options.contract)==EXPECTED
    samples=json.loads(options.contract.read_bytes())
    unit=checked_unit(samples)
    with fixture(start=False) as f:
        root=f.socket.parent
        inputs=prepare(f)
        elf=snapshot_files(root,samples["package"],unit)
        f.command=command(elf)+["--private-socket",str(f.socket),"--selected-run-ns",str(RUN)]
        if adapters:
            f.command.append("--adapter-fixture")
        os.mkfifo(inputs/"command",0o600)
        reader=os.open(inputs/"command",os.O_RDWR|os.O_NONBLOCK|os.O_CLOEXEC)
        n=Nodes(inputs,reader,stable_events=stable_events)
        try:
            if prepare_inputs is not None:
                prepare_inputs(root)
            with manager(f,unit_kind,"none"):
                f.start()
                assert list(sorted(snapshot(f)[0]))==[M1,M2]
                yield f,n,root
                f.shutdown()
        finally:
            os.close(reader)


def library(options,f):
    lib=options.callaudio_dir.resolve()
    program=options.arm_relay if SYSROOT else lib/"a22x-callaudio"
    assert sha(program)==("88428ceb4f731310ade41e8f17b50014f2174b82c2c7387f35902f09963dfb3b" if SYSROOT else
                         "3649b099433a960818674f3e1d86152227c32fe8b8756032850fb56627a315c0")
    assert sha(lib/"real-client")=="4b08ce2647bcdaa3037039a0f2a34645c032b15e3cee809815c119b697d400eb"
    assert sha(lib/"upstream/libcallaudio-0.1.so.0")=="04a5ef619968a3926f3bb07d1b80550dd8b36da80a01aaea2048c1968e4ea87d"
    with fixture(start=False) as s:
        assert s.address!=f.address and s.address.startswith("unix:path=/tmp/a22x-v5-bus-")
        env=dict(f.environment,DBUS_SESSION_BUS_ADDRESS=s.address,HOME=str(s.socket.parent),
                 XDG_RUNTIME_DIR=str(s.socket.parent),GSETTINGS_BACKEND="memory",LC_ALL="C")
        assert env["DBUS_SYSTEM_BUS_ADDRESS"]==f.address
        relay,ready=launch(command(program)+["--session-socket",str(s.socket),"--system-socket",
                            str(f.socket),"--mm-owner",str(f.bus.get_name_owner(MM)),
                            "--mm-pid",str(f.service.pid)],env)
        try:
            assert ready=="READY" and s.bus.name_has_owner(SESSION)
            assert not f.bus.name_has_owner(SESSION) and not s.bus.name_has_owner(MM)
            client_env=dict(env,LD_LIBRARY_PATH=str(lib/"upstream"))
            result=subprocess.run([lib/"real-client"],env=client_env,timeout=12,
                                  stdout=subprocess.PIPE,stderr=subprocess.PIPE)
            assert result.returncode==0 and result.stdout.strip()==b"CALLAUDIO_CLIENT_OK",result.stderr[-180:]
        finally:
            stop(relay)


def props(f):
    fields=f.mm(MROOT,PROPS,"GetAll","s",AUDIO)
    assert set(fields)==KEYS
    return {str(k):bool(v) for k,v in fields.items()}


def control(f,method,on):
    return bool(f.mm(MROOT,AUDIO,method,"b",on))


def active(f,n,root,slot):
    modem=(M1,M2)[slot-1]
    for name in ("voice.pid","wake.pid"):
        (root/name).unlink(missing_ok=True)
    call=f.mm(modem,VOICE,"CreateCall","a{sv}",{"number":NUMBER})
    wait(lambda:(root/"wake.pid").exists())
    assert not (root/"voice.pid").exists()
    assert not control(f,"SetBluetooth",True)
    own(f,call,CALL,"SendDtmf",CORE+"WrongState","s","1")
    n.quiet(.03)
    f.mm(call,CALL,"Start")
    assert n.read(slot,"dial",False)==b" "+NUMBER.encode()
    n.call(slot,"02050300000103")
    wait(lambda:f.get(call,CALL,"State")==4)
    wait(lambda:(root/"voice.pid").exists())
    return call


def exited(root):
    for name in ("voice","wake"):
        pid=int((root/(name+".pid")).read_text())
        if Path(f"/proc/{pid}").exists():
            return False
    return True


def token(ctl):
    return int(dict(row.split("=") for row in ctl.read_text().splitlines())["bt"])


def barriers(options):
    # A missing HFP release, as well as an unrelated token, must keep the
    # next SIM out even when both helper processes have already exited.
    with pair(options) as (f,n,root):
        call=active(f,n,root,1)
        assert control(f,"SetBluetooth",True)
        ctl=root/"run/a22x-voice-ctl"
        status=root/"run/a22x-voice-bt-status"
        cut=token(ctl)
        write(status,f"{cut} active\n")
        wait(lambda:props(f)["BluetoothActive"])
        f.mm(M1,VOICE,"DeleteCall","o",call)
        assert not n.read(1,"hangup",False)
        wait(lambda:exited(root))
        markers=lambda:list((root/"var/lib/a22x-mm-native").glob("pending.*"))
        assert len(markers())==1 and props(f)["BluetoothBlocked"]
        write(status,f"{cut+1} reverted\n")
        own(f,M2,VOICE,"CreateCall",CORE+"InProgress","a{sv}",{"number":NUMBER})
        assert len(markers())==1
        n.quiet(.05)
        write(status,f"{cut} reverted\n")
        wait(lambda:not markers())
        assert not any(props(f).values())
        call=active(f,n,root,2)
        (root/"voice.exit").write_bytes(b"synthetic failure")
        wait(lambda:not Path("/proc", (root/"voice.pid").read_text()).exists())
        own(f,MROOT,AUDIO,"SetBluetooth",CORE+"InProgress","b",True)
        old=int((root/"voice.pid").read_text())
        n.quiet(.18)
        assert int((root/"voice.pid").read_text())==old
        f.mm(M2,VOICE,"DeleteCall","o",call)
        assert not n.read(2,"hangup",False)
        wait(lambda:exited(root) and not markers())
        n.quiet(.05)

    # The card epoch changes during the call. Neither a delayed caller nor
    # a restart may re-issue a command from this generation.
    with pair(options) as (f,n,root):
        call=active(f,n,root,2)
        assert control(f,"SetMute",True)
        secondary(n.root,epoch=6,boundary=20)
        wait(lambda:exited(root))
        assert not (root/"run/a22x-voice-ctl").exists()
        assert len(list((root/"var/lib/a22x-mm-native").glob("pending.*")))==1
        n.quiet(.10)
        f.shutdown()
        refused(f)
        n.quiet(.10)


def check(options):
    with pair(options) as (f,n,root):
        assert not any(props(f).values())
        assert not control(f,"SetBluetooth",True)
        ctl=root/"run/a22x-voice-ctl"
        status=root/"run/a22x-voice-bt-status"
        pending=lambda:list((root/"var/lib/a22x-mm-native").glob("pending.*"))
        for slot,modem in [(1,M1),(2,M2),(1,M1)]:
            call=active(f,n,root,slot)
            assert len(pending())==2
            library(options,f)
            assert not any(props(f).values()) and not ctl.exists()
            assert control(f,"SetSpeaker",True)
            assert ctl.read_bytes()==b"route=speaker\nmute=0\n"
            assert control(f,"SetMute",True)
            assert ctl.read_bytes()==b"route=speaker\nmute=1\n"
            assert control(f,"SetBluetooth",True)
            fields=dict(s.split("=") for s in ctl.read_text().splitlines())
            token=fields["bt"]
            assert fields=={"bt":token,"route":"bluetooth","mute":"1"}
            assert props(f)["BluetoothRequested"] and not props(f)["BluetoothActive"]
            write(status,f"{int(token)+1} active\n")
            assert not props(f)["BluetoothActive"]
            write(status,f"{token} active\n")
            wait(lambda:props(f)["BluetoothActive"])
            assert control(f,"SetBluetooth",False)
            wait(lambda:ctl.is_file() and f"bt_release={token}\n" in ctl.read_text())
            assert not control(f,"SetBluetooth",True)
            write(status,f"{token} reverted\n")
            wait(lambda:ctl.read_bytes()==b"route=earpiece\nmute=1\n")
            assert control(f,"SetMute",False) and not ctl.exists()
            for bad in ("","_", "1"*4097):
                own(f,call,CALL,"SendDtmf",CORE+("TooMany" if len(bad)>4096 else "InvalidArgs"),"s",bad)
            n.quiet(.03)
            f.mm(call,CALL,"SendDtmf","s","1a")
            assert n.read(slot,"02080301")==b"1"
            assert not n.read(slot,"0208030200")
            assert n.read(slot,"02080301")==b"A"
            assert not n.read(slot,"0208030200")
            n.quiet(.05)
            f.mm(modem,VOICE,"DeleteCall","o",call)
            assert not n.read(slot,"hangup",False)
            wait(lambda:exited(root) and not pending())
            assert not ctl.exists() and not any(props(f).values())
        n.quiet()
        return n.count


if __name__=="__main__":
    if not __debug__:raise SystemExit(2)
    parser=argparse.ArgumentParser()
    parser.add_argument("--contract",type=Path,required=True)
    parser.add_argument("--callaudio-dir",type=Path,required=True)
    parser.add_argument("--arm-relay",type=Path,required=True)
    args=parser.parse_args()
    frames=check(args)
    barriers(args)
    print(json.dumps(dict(program=sha(PROGRAM),qemu=bool(SYSROOT),result="OFFLINE_PASS",
        physical="NOT_RUN",libcallaudio=3,slots=[1,2,1],stale_reverted=1,unexpected_exit=1,hotplug=1,restart_submissions=0,helpers="synthetic host",frames=frames),sort_keys=True))
