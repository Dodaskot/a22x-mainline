"""Synthetic n084 producer, durable inbox and independent ModemManager clients."""
import argparse
import contextlib
import fcntl
import json
import os
from pathlib import Path
import select
import time

from staged import M1,M2,MM,MROOT,OM,PROGRAM,SYSROOT,refused,secondary,sha,snapshot,wait,write
from audio import pair
from io_fixture import Deferred,pump
from private_fixture import MSG,PROPS,SMS
from n084 import own,CORE

def row(seq,slot,letter):
    return f"{seq} {slot-1} 02010000001100000281000008622151214365000200{ord(letter):02x}\n"

def part(seq,slot,i):
    return f"{seq} {slot-1} 02010000{seq:02x}170040028100000862215121436500080500030702{i:02x}00{64+i:02x}\n"

def clean(root):
    return (not any((root/"var/lib/a22x-mm-native").rglob("pending.*"))
            and not (root/"var/lib/a22x-sms/confirming.v1").exists()
            and not (root/"var/lib/a22x-sms/archive-pending.v1").exists())

@contextlib.contextmanager
def run(options, pause=False):
    with pair(options,unit_kind="store-pause" if pause else "ok") as (f,n,root):
        fd=os.open(n.root/"inbox",os.O_NONBLOCK|os.O_CLOEXEC|os.O_RDWR)
        try:
            yield f,n,root,fd
        finally:
            os.close(fd)

def quiet(fd,duration=.06):
    assert not select.select([fd],[],[],duration)[0],"duplicate ACK"

def push(n,fd,batch):
    items=list(batch)
    write(n.root/"inbox2","".join(items))
    pending=b""
    while items:
        if b"\n" not in pending:
            assert select.select([fd],[],[],7)[0],"missing ACK"
            pending+=os.read(fd,4096)
        ack,pending=pending.split(b"\n",1)
        seq,lane,hexdata=items.pop(0).strip().split(" ")
        assert ack==seq.encode()
        # The file must have been published before the confirmation.
        files=(n.root.parent/"var/lib/a22x-sms/inbox").glob(f"*.sim{int(lane)+1}.hex")
        assert any(p.read_bytes()==hexdata.encode()+b"\n" for p in files)
        write(n.root/"inbox2","".join(items))
    assert not pending
    quiet(fd,.03)

def listing(f,modem):
    paths=f.mm(modem,MSG,"List")
    assert f.get(modem,MSG,"Messages")==paths
    props=f.mm(modem,PROPS,"GetAll","s",MSG)
    assert props["DefaultStorage"]==2 and props["SupportedStorages"]==[2]
    managed=f.mm(MROOT,OM,"GetManagedObjects")[modem][MSG]
    assert managed["DefaultStorage"]==2 and managed["SupportedStorages"]==[2]
    return paths

def read(f,modem,slot,want):
    wait(lambda:len(f.mm(modem,MSG,"List"))==1)
    target,=listing(f,modem)
    props=f.mm(target,PROPS,"GetAll","s",SMS)
    assert (props["PduType"],props["State"],props["Text"],props["Number"])==(1,3,want,"00")
    assert props["Storage"]==2
    assert props["Timestamp"]=="2026-12-15T12:34:56+00:00"
    assert props["DeliveryState"]==256 and not props["Data"]
    links,children=snapshot(f)
    assert children[target]==(slot,links[modem][2],False)
    text=f.cli("-s",target,"-K")
    fields=dict(tuple(part.strip() for part in line.split(":",1)) for line in text.splitlines() if ":" in line)
    assert fields["sms.content.text"]==want and fields["sms.properties.state"]=="received"
    assert fields["sms.properties.pdu-type"]=="deliver"
    assert fields["sms.properties.storage"]=="me", fields.get("sms.properties.storage")
    assert fields["sms.properties.timestamp"]==props["Timestamp"]
    return target

def requests(f,pairs):
    calls=[Deferred(f,modem,MSG,"Delete","o",obj) for modem,obj in pairs]
    for call in calls:
        call.end()

def success(options):
    with run(options) as (f,n,root,fd):
        spool=root/"var/lib/a22x-sms"
        for path in [root/"run/a22x-sms-writer.lock",spool,spool/"inbox",root/"var/lib/a22x-mm-native/inbox.v1"]:
            other=os.open(path,os.O_RDONLY|os.O_CLOEXEC|os.O_NOFOLLOW)
            try:
                try:
                    fcntl.flock(other,fcntl.LOCK_EX|fcntl.LOCK_NB)
                except BlockingIOError:
                    pass
                else:
                    raise AssertionError("unlocked writer")
            finally:
                os.close(other)
        push(n,fd,[row(2**32-1,2,"B"),row(0,1,"A")])
        a=read(f,M1,1,"A")
        b=read(f,M2,2,"B")
        assert a!=b
        pump()
        added=[(path,args[0],bool(args[1])) for path,iface,key,sig,args in f.signals
                if iface==MSG and key=="Added" and sig=="ob"]
        assert sorted(added)==sorted([(M2,b,True),(M1,a,True)])
        own(f,M2,MSG,"Delete",CORE+"InvalidArgs","o",a)
        requests(f,[(M1,a),(M2,b)])
        assert not listing(f,M1) and not listing(f,M2)
        for modem,target in [(M1,a),(M2,b)]:
            own(f,modem,MSG,"Delete",CORE+"NotFound","o",target)
        pump()
        deleted=[(path,args[0]) for path,iface,key,sig,args in f.signals
                 if iface==MSG and key=="Deleted" and sig=="o"]
        assert sorted(deleted)==sorted([(M1,a),(M2,b)])
        for modem in [M1,M2]:
            result=f.cli("-m",modem,"--messaging-create-sms=number='00000001',text='local'")
            draft,=listing(f,modem)
            assert str(draft) in result and f.get(draft,SMS,"Storage")==0
            assert f.get(draft,SMS,"Text")=="local"
            assert f.get(draft,SMS,"State")==0 and f.get(draft,SMS,"PduType")==2
            f.cli("-m",modem,"--messaging-delete-sms="+draft)
            assert not listing(f,modem)
            own(f,modem,MSG,"Delete",CORE+"NotFound","o",draft)
        n.quiet(.03)
        assert not list((spool/"inbox").iterdir()) and len(list((spool/"read").iterdir()))==2
        push(n,fd,[row(1,1,"A")])
        wait(lambda:not list((spool/"inbox").iterdir()) and clean(root))
        assert not listing(f,M1)
        push(n,fd,[part(2,1,2),part(4,2,2),part(3,2,1),part(5,1,1)])
        a=read(f,M1,1,"AB")
        b=read(f,M2,2,"AB")
        requests(f,[(M2,b),(M1,a)])
        assert len(list((spool/"read").iterdir()))==6 and clean(root)
        assert not listing(f,M1) and not listing(f,M2)
        # Withdraw the card while the original unread file remains on disk.
        push(n,fd,[row(6,2,"C")])
        old=read(f,M2,2,"C")
        old_generation=snapshot(f)[0][M2][2]
        secondary(n.root,epoch=6,boundary=20)
        wait(lambda:snapshot(f)[0][M2][2]>old_generation)
        assert not listing(f,M2) and old not in snapshot(f)[1]
        own(f,M2,MSG,"Delete",CORE+"NotFound","o",old)
        assert len(list((spool/"inbox").iterdir()))==1
        wait(lambda:clean(root))
        n.quiet(.03)
        f.shutdown()
        # A conflicting lease blocks even after systemd reported an inactive service.
        for path in [root/"run/a22x-sms-writer.lock",spool,spool/"inbox",root/"var/lib/a22x-mm-native/inbox.v1"]:
            other=os.open(path,os.O_RDONLY|os.O_CLOEXEC|os.O_NOFOLLOW)
            try:
                fcntl.flock(other,fcntl.LOCK_EX|fcntl.LOCK_NB)
                refused(f)
            finally:
                os.close(other)
        f.start()
        quiet(fd,.24)
        assert not listing(f,M2) and not snapshot(f)[1]
        assert len(list((spool/"inbox").iterdir()))==1
        n.quiet(.02)

def pause(options,change):
    with run(options,True) as (f,n,root,fd):
        batch=row(42,2,"D")
        (root/"hold").touch()
        write(n.root/"inbox2",batch)
        wait(lambda:(root/"rechecking").is_file())
        spool=root/"var/lib/a22x-sms"
        journal=root/"var/lib/a22x-mm-native"
        assert (spool/"confirming.v1").read_bytes()==b"pending-v1\n"
        assert (journal/"inbox.v1/pending.inbox").stat().st_size==32
        marker,=journal.glob("pending.*")
        assert marker.stat().st_size==32
        assert len(list((spool/"inbox").iterdir()))==1
        quiet(fd,.02)
        if change=="row":
            write(n.root/"inbox2",row(42,2,"E"))
        if change=="sim":
            secondary(n.root,epoch=6,boundary=20)
        if change=="lock":
            write(root/"run/a22x-sms-writer.lock","")
        if change=="missing":
            write(n.root/"inbox2","")
        if change=="crash":
            f.shutdown()
        (root/"hold").unlink()
        if change!="crash":
            wait(lambda:f.service.poll() is not None)
            assert f.service.returncode==73
            f.shutdown()
        assert marker.exists() and (spool/"confirming.v1").is_file()
        assert (journal/"inbox.v1/pending.inbox").stat().st_size==32
        refused(f)
        quiet(fd,.10)
        n.quiet(.02)

def full(options):
    with run(options) as (f,n,root,fd):
        total=0
        while True:
            try:total+=os.write(fd,b"@"*4096)
            except BlockingIOError:break
        assert total>0
        write(n.root/"inbox2",row(100,1,"K"))
        wait(lambda:f.service.poll() is not None)
        assert f.service.returncode==73
        f.shutdown()
        assert not clean(root)
        assert os.read(fd,total+1)==b"@"*total
        refused(f)
        quiet(fd,.12)

def pressure(options):
    # Both sixteen-entry snapshot capacity and per-line ordering matter:
    # each successful ACK causes an independent read of the shrinking table.
    with run(options) as (f,n,root,fd):
        batch=[row(120+i,1+i%2,chr(ord("A")+i)) for i in range(16)]
        push(n,fd,batch)
        wait(lambda:len(f.mm(M1,MSG,"List"))+len(f.mm(M2,MSG,"List"))==16,timeout=10)
        deleting=[]
        for index,modem in enumerate((M1,M2)):
            paths=listing(f,modem)
            assert len(paths)==8 and len(set(paths))==8
            observed={f.get(p,SMS,"Text") for p in paths}
            assert observed=={chr(ord("A")+i) for i in range(index,16,2)}
            deleting.extend((modem,p) for p in paths)
        requests(f,deleting)
        wait(lambda:clean(root))
        assert not listing(f,M1) and not listing(f,M2)
        assert len(list((root/"var/lib/a22x-sms/read").iterdir()))==16
        quiet(fd,.20)

def idle(options):
    with run(options) as (f,n,root,fd):
        push(n,fd,[row(78,2,"M")])
        wait(lambda:len(f.mm(M2,MSG,"List"))==1)
        journal=root/"var/lib/a22x-mm-native/inbox.v1"
        assert not list(journal.iterdir())
        stamp=journal.stat().st_mtime_ns
        # The following empty inbox retires sequence 78, without touching
        # the crash journal or generating a second ACK.
        quiet(fd,.40)
        assert not list(journal.iterdir()) and journal.stat().st_mtime_ns==stamp
        push(n,fd,[row(78,1,"N")])
        wait(lambda:len(f.mm(M1,MSG,"List"))==1)
        assert [f.get(listing(f,m)[0],SMS,"Text") for m in (M1,M2)]==["N","M"]
        quiet(fd,.20)
        assert clean(root)

def archive_refused(options):
    with run(options) as (f,n,root,fd):
        push(n,fd,[row(31,1,"R")])
        path=read(f,M1,1,"R")
        spool=root/"var/lib/a22x-sms"
        (spool/"read").mkdir(mode=0o700)
        own(f,M1,MSG,"Delete",CORE+"WrongState","o",path)
        assert listing(f,M1)==[path] and clean(root)
        (spool/"read").rmdir()
        quiet(fd,.32)
        assert not (spool/"read").exists() and listing(f,M1)==[path]

if __name__=="__main__":
    if not __debug__:raise SystemExit(2)
    parser=argparse.ArgumentParser()
    parser.add_argument("--contract",type=Path,required=True)
    opt=parser.parse_args()
    success(opt)
    pressure(opt)
    idle(opt)
    archive_refused(opt)
    for reason in ("row","sim","lock","missing","crash"):
        pause(opt,reason)
    full(opt)
    print(json.dumps(dict(program=sha(PROGRAM),qemu=bool(SYSROOT),result="OFFLINE_PASS",
        physical="NOT_RUN",mmcli=10,storage_me=6,drafts=2,repeat_not_found=4,ack=27,empty_writes=0,burst=16,slots=2,concurrent_deletes=20,archive_denied=1,
        blocked_locks=4,unknown=1,pre_ack_faults=5,hotplug=1,history_exposed=0,
        restart_submissions=0,source="synthetic n084 Inbox2 + FIFO"),sort_keys=True))
