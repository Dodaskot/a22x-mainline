"""A real MM process with n084 file ABI, a FIFO sink and a private dbus-daemon."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import select
import time

from staged import (M1,M2,MODEM,MM,PROGRAM,SYSROOT,fixture,prepare,secondary,write,
                    adapter,client,script_output,sha,snapshot,wait,refused)
from operations import (CALL,CORE,MSG,NUMBER,SMS,USSD,VOICE,Deferred,clients,draft,own,process,finish)


def mono():
    return (time.monotonic_ns()//1000000) & 0xFFFFFFFF


class Nodes:
    def __init__(self,root,reader,*,stable_events=False):
        self.stable_events = stable_events
        self.root,self.reader = root,reader
        self.count=0
        self.seq={"calls":30,"calls1":30,"sec":50}
        self.call(1,"020203")
        self.call(2,"020203")
        self.sec(1,"0c08/3","0244044d656e75")
        self.quality(77)

    def quality(self,percent,age=0):
        v2=(self.root/"sim2_v2").read_text().strip().replace("version=2","version=1",1)
        stamp=time.clock_gettime_ns(time.CLOCK_BOOTTIME)-age
        write(self.root/"sim2_signal_v1",
              f"{v2} observed_boot_ns={stamp} metric=lte_rsrp quality={percent}\n")

    def add(self,node,text,advance=1):
        path=self.root/node
        old=path.read_text().splitlines() if path.exists() else []
        self.seq[node]+=advance
        old.append(f"{self.seq[node]} {mono()} {text}")
        self.publish(node, old[-8:])

    def publish(self, node, lines):
        assert node in self.seq
        path = self.root/node
        if not self.stable_events:
            write(path, "\n".join(lines)+"\n")
            return
        # The kernel reuses a single inode for each snapshot. A rename can
        # turn a synthetic read into a legitimate stale-descriptor refusal.
        # Keep each small table in one page with the same ASCII fields.
        body = "\n".join(line.rstrip(" ") for line in lines).encode("ascii")
        assert 0 < len(body) < 4096
        snapshot = body.ljust(4095, b" ") + b"\n"
        fd = os.open(path, os.O_CREAT | os.O_WRONLY | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
        try:
            meta = os.fstat(fd)
            assert meta.st_nlink == 1 and meta.st_size in (0, len(snapshot))
            assert os.pwrite(fd, snapshot, 0) == len(snapshot)
        finally:
            os.close(fd)

    def call(self,slot,text,advance=1):
        self.add("calls1" if slot==2 else "calls",text,advance)

    def sec(self,slot,command,data):
        self.add("sec",f"ipc{slot-1} {command} {data}")

    def marker(self):
        return list(self.root.parent.glob("pending.*"))

    def read(self,slot,command,binary=True):
        assert select.select([self.reader],[],[],4)[0],"no command"
        data=os.read(self.reader,4096)
        self.count+=1
        suffix="1" if slot==2 else ""
        if binary:
            prefix=f"raw{suffix} {command}".encode()
        else:
            prefix=f"{command}{suffix}".encode()
        assert data.startswith(prefix),"wrong channel or operation"
        rest=data[len(prefix):]
        if binary:
            assert len(rest)%2==0 and set(rest)<=set(b"0123456789abcdef")
            return bytes.fromhex(rest.decode())
        return rest

    def quiet(self,seconds=.1):
        assert not select.select([self.reader],[],[],seconds)[0],"unexpected extra command"


@contextlib.contextmanager
def pair(*, stable_events=False):
    with fixture(start=False) as f:
        root=prepare(f)
        path=root/"command"
        os.mkfifo(path,0o600)
        fd=os.open(path,os.O_RDWR|os.O_NONBLOCK|os.O_CLOEXEC)
        try:
            n=Nodes(root,fd,stable_events=stable_events)
            f.command.append("--n084-fixture")
            f.start()
            assert f.bus.name_has_owner(MM)
            yield f,n
        finally:
            os.close(fd)


def check_direct():
    with pair(stable_events=True) as (f,n):
        n.quiet(.23)
        assert not snapshot(f)[1]  # pre-existing calls and menu were skipped
        assert f.get(M1,MODEM,"SignalQuality")==(70,True)
        assert f.get(M2,MODEM,"SignalQuality")==(77,True)
        n.quality(88,16_000_000_000)
        wait(lambda:f.get(M2,MODEM,"SignalQuality")== (0,False))
        n.quality(0)
        wait(lambda:f.get(M2,MODEM,"SignalQuality")== (0,True))
        for slot,m in [(1,M1),(2,M2)]:
            # Number is a test string. The fresh command and passive files
            # are different descriptors in this private fixture.
            path=f.mm(m,VOICE,"CreateCall","a{sv}",{"number":NUMBER})
            n.quiet()
            f.mm(path,CALL,"Start")
            assert n.read(slot,"dial",False)==b" "+NUMBER.encode()
            n.call(slot,"02050300000103")
            wait(lambda:f.get(path,CALL,"State")==4)
            f.mm(m,VOICE,"DeleteCall","o",path)
            assert n.read(slot,"hangup",False)==b"" and not n.marker()
            n.call(slot,"020203")
            assert n.read(slot,"020602")==b""
            row=bytes([1,0,0,1,0,5,0,len(NUMBER),0])+NUMBER.encode()
            n.call(slot,"020602"+row.hex())
            wait(lambda:f.mm(m,VOICE,"ListCalls"))
            path,=f.mm(m,VOICE,"ListCalls")
            wait(lambda:f.get(path,CALL,"Number")==NUMBER)
            f.mm(path,CALL,"Accept")
            assert n.read(slot,"answer",False)==b""
            own(f,path,CALL,"Accept",CORE+"InProgress")
            assert f.get(path,CALL,"State")==3
            n.call(slot,"02050300000103")
            wait(lambda:f.get(path,CALL,"State")==4)
            f.mm(path,CALL,"Hangup")
            assert n.read(slot,"hangup",False)==b""
            f.mm(m,VOICE,"DeleteCall","o",path)
            assert not n.marker()
            # A stale submit result, one put on the opposite SIM, and one
            # in the same passive snapshot as the centre cannot finish Send.
            n.call(slot,"04010300000033")
            mid=draft(f,m,"a"*161)
            n.quiet()
            pending=Deferred(f,mid,SMS,"Send")
            assert not n.read(slot,"040a02")
            n.call(3-slot,"04010300000033")
            n.call(slot,"040a02039121f3"+"00"*8)
            data=n.read(slot,"040101")
            assert data[:3]==bytes([2,1,2]) and data[3]==len(data)-4
            assert data[4:8]==bytes.fromhex("039121f3")
            n.quiet()
            pending.waiting()
            n.call(slot,"0401030000002a")
            last=n.read(slot,"040101")
            assert last[:3]==bytes([2,2,2]) and last[3]==len(last)-4
            assert f.get(mid,SMS,"State")==4
            n.call(slot,"0401030000002b")
            pending.end()
            assert f.get(mid,SMS,"State")==5 and f.get(mid,SMS,"MessageReference")==43
            f.mm(m,MSG,"Delete","o",mid)
            assert not n.marker()
            a=Deferred(f,m,USSD,"Initiate","s","*123#")
            assert len(n.read(slot,"0c0801"))==185
            wait(lambda:f.get(m,USSD,"State")==2)
            n.sec(slot,"0c08/3","0244044d656e75")
            a.end(("Menu",))
            r=Deferred(f,m,USSD,"Respond","s","1")
            assert n.read(slot,"0c0801")[0]==2
            n.sec(slot,"0c08/3","014404446f6e65")
            r.end(("Done",))
            assert not n.marker()
            n.quiet()
        return n.count


def check_peer(options):
    scripts=clients(options.ofono,ussd=True)
    with pair(stable_events=True) as (f,n),adapter(f,options.owner_dir) as owner:
        listing=client(f,scripts,"list-modems")
        assert listing.count("[ org.ofono.MessageManager ]")==2
        for slot,m in [(1,M1),(2,M2)]:
            radio=script_output(f)[f"A22x SIM {slot}"]
            with process(f,scripts,"dial-number",radio,NUMBER,"default") as proc:
                assert n.read(slot,"dial",False)==b" "+NUMBER.encode()
                call=finish(proc).splitlines()[-1]
            n.call(slot,"02050300000103")
            wait(lambda:f.of(call,"VoiceCall","GetProperties")["State"]=="active")
            with process(f,scripts,"hangup-call",call) as proc:
                assert not n.read(slot,"hangup",False)
                finish(proc)
            sms=client(f,scripts,"send-sms",radio,NUMBER,"synthetic","0").splitlines()[-1]
            assert not n.read(slot,"040a02")
            n.call(slot,"040a02039121f3"+"00"*8)
            data=n.read(slot,"040101")
            assert data[:3]==bytes([2,2,2])
            assert sms in client(f,scripts,"list-messages")
            n.call(slot,"04010300000000")
            wait(lambda:not f.of(radio,"MessageManager","GetMessages"))
            mid=f.mm(m,MSG,"List")[-1]
            assert f.get(mid,SMS,"State")==5 and not n.marker()
            assert owner.poll() is None
            n.quiet()
        return n.count


def check_lost():
    with pair(stable_events=True) as (f,n):
        mid=draft(f,M2)
        d=Deferred(f,mid,SMS,"Send")
        assert not n.read(2,"040a02")
        n.call(2,"040a02039121f3"+"00"*8)
        assert n.read(2,"040101")
        secondary(n.root,epoch=8,boundary=21)
        n.call(2,"0401030000001a")
        d.end(CORE+"WrongState")
        n.quiet()
        assert n.count==2 and len(n.marker())==1
        f.shutdown()
        refused(f)
        n.quiet()
    with pair(stable_events=True) as (f,n):
        # A discontinuity must not confer a successful receipt.
        path=f.mm(M1,VOICE,"CreateCall","a{sv}",{"number":NUMBER})
        f.mm(path,CALL,"Start")
        assert n.read(1,"dial",False)==b" "+NUMBER.encode()
        n.call(1,"02050300000103",advance=2)
        wait(lambda:f.service.poll() is not None)
        assert f.service.returncode==73 and len(n.marker())==1
        refused(f)
        n.quiet()


if __name__=="__main__":
    if not __debug__: raise SystemExit(2)
    parser=argparse.ArgumentParser()
    parser.add_argument("--owner-dir",type=Path,required=True)
    parser.add_argument("--ofono",type=Path,required=True)
    options=parser.parse_args()
    direct=check_direct()
    peer=check_peer(options)
    check_lost()
    print(json.dumps(dict(program=sha(PROGRAM),qemu=bool(SYSROOT),result="OFFLINE_PASS",
        direct=direct,via_owner=peer,source="n084 synthetic+FIFO",physical="NOT_RUN",
        stale_generation=1,sequence_gap=1,restart_submissions=0),sort_keys=True))
