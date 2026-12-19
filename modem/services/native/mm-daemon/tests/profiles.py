"""HOME and a bound SIM2 APN on the selected owner. Synthetic files only."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import select
import struct
import time

from audio import pair
from data import Network, spin, counts
from staged import MM, M1, M2, PROGRAM, RUN, SYSROOT, sha, snapshot, secondary, refused

SOURCE = RUN + 41
CONTROL = 3
START = 51
EPOCH = 5
EVENT = 9


def update(path, data):
    # The synthetic root uses mode 0400 and preserves device/inode like debugfs.
    path.chmod(0o600)
    with path.open("wb") as file:
        os.fchmod(file.fileno(),0o400)
        file.write(data)


def dual(root):
    def row(ch,boundary,epoch):
        return (f"version=1 run_ns={RUN} channel={ch} boundary={boundary} card_event={boundary} "
                f"cs_event={boundary+1} ps_event={boundary+2} epoch={epoch} events={boundary+2} "
                "status=READY cs=6 ps=6 cs_act=33 ps_act=33 gaps=0 "
                f"card_ns={RUN} cs_ns={RUN} ps_ns={RUN}\n")
    update(root/"dual_v1",(row(193,2,1)+row(195,EVENT,EPOCH)).encode())


def receipts(root, phase=0):
    def row(ch, epoch, card_event, phase):
        event=START+1 if phase==3 else 0
        return (f"version=1 run_ns={RUN} channel={ch} epoch={epoch} card_event={card_event} "
                f"serial={int(phase>0)} phase={phase} event={event}\n")
    update(root/"home_v1",(row(193,1,2,0)+row(195,EPOCH,EVENT,phase)).encode())
    head=START+int(phase==3)
    update(root/"home_head_v1",
           f"version=1 run_ns={RUN} control={CONTROL} source={SOURCE} head={head} continuous=1\n".encode())


def inputs(root,*,failure=False):
    debug=root/"n084"
    state=debug/"state"
    update(state,state.read_bytes()+
           b"d17c_ready=1 d17c_uncertain=0 d17q_seq1=0 d17q_bad1=0 d17q_seq0=0 d17q_bad0=0\n"
           b"dpm_lost=0 irq_rc=0 sms_bad=0 sms_seen=0 sms_acked=0 d17d_flags=0 d17d_lost=0\n"+
           f"d17q_reg1={0 if failure else 1}\n".encode())
    dual(debug)
    receipts(debug)
    (debug/"sec").chmod(0o400)
    (root/"etc/a22x/data-sim").write_text("2\n")
    # Only the test root uses a regular file. Writing at offset zero
    # records the command while leaving the simulated source row intact.
    lane = root/"n084/data_lane"
    lane.write_bytes(b" "*48+lane.read_bytes())


def markers(root):
    return list((root/"var/lib/a22x-mm-native").glob("pending.*"))


def marker(root, name):
    return root/"run"/f"a22x-secondary-{name}-{RUN}-{EPOCH}-{EVENT}"


@contextlib.contextmanager
def isolated(options,*,failure=False,restore=False):
    with contextlib.ExitStack() as stack:
        fds=[]
        def setup(root):
            inputs(root,failure=failure)
            reader=os.open(root/"n084/home_request_v1", os.O_RDWR | os.O_NONBLOCK | os.O_CLOEXEC)
            stack.callback(os.close,reader)
            fds.append(reader)
            if restore:
                confirm(root/"n084")
                for name,raw in (("lookup",b""),("pair",struct.pack("<4Q",1,START+1,SOURCE,CONTROL))):
                    item=marker(root,name)
                    item.write_bytes(raw)
                    item.chmod(0o600)
        with pair(options,prepare_inputs=setup) as (f,n,root):
            nm=Network(f,1)
            try:
                yield f,n,root,nm,fds[0]
                assert not nm.writes and not counts(root)
                n.quiet(.01)
            finally:
                nm.close()


def confirm(root):
    path=root/"sec"
    # This body resolves only against the synthetic 00101 catalogue.
    update(path,path.read_bytes()+f"{START+1} 19 ipc1 0a02/2 06303031303130\n".encode())
    receipts(root,3)


def received(reader):
    return bool(select.select([reader],[],[],0)[0])


def observe(reader,root):
    spin(lambda: received(reader),7)
    body = os.read(reader,4096)
    assert len(body)==168
    words=struct.unpack("<21Q",body)
    assert words[:6]==(1,195,RUN,SOURCE,CONTROL,START)
    assert words[7]-words[6]==100_000_000 and words[8]==6
    assert words[9:]==(1,2,2,RUN,2,0,EPOCH,EVENT,EVENT,RUN,2,0)
    assert len(markers(root))==1 and not marker(root,"pair").exists()
    assert marker(root,"lookup").read_bytes()==b""
    assert marker(root,"lookup").with_suffix('.owner-v1').stat().st_size==40


def authorized(options):
    with isolated(options) as (f,n,root,nm,reader):
        before=snapshot(f)[0]
        observe(reader,root)
        confirm(root/"n084")
        spin(lambda:marker(root,"pair").exists() and not markers(root))
        assert marker(root,"pair").read_bytes()==struct.pack("<4Q",1,START+1,SOURCE,CONTROL)
        assert not marker(root,"attach").exists()
        assert marker(root,"pair").with_suffix('.owner-v1').stat().st_size==40
        assert snapshot(f)[0]==before
        assert not received(reader)
        secondary(root/"n084",epoch=6,boundary=12)
        spin(lambda:snapshot(f)[0][M2][2]>before[M2][2])
        assert snapshot(f)[0][M1]==before[M1]
        assert not received(reader) and not markers(root)
        assert not marker(root,"attach").exists()
        return dict(home=1,pair=1,retired=1,repeat=0)


def interrupted(options):
    with isolated(options) as (f,n,root,nm,reader):
        observe(reader,root)
        before={x.name:x.read_bytes() for x in markers(root)}
        assert len(before)==1
        # The request was written, but not confirmed. A different card
        # must neither consume its reply nor retry its reserved lookup.
        secondary(root/"n084",epoch=6,boundary=12)
        spin(lambda:f.service.poll() is not None,5)
        assert f.service.returncode==73
        f.shutdown()
        assert not f.bus.name_has_owner(MM)
        refused(f)
        assert {x.name:x.read_bytes() for x in markers(root)}==before
        assert not received(reader) and not marker(root,"pair").exists()
        return dict(sent=1,paired=0,fenced=1,repeat=0)


def restored(options):
    started=time.monotonic()
    with isolated(options,restore=True) as (f,n,root,nm,reader):
        lane=root/"n084/data_lane"
        before=snapshot(f)[0]
        spin(lambda: lane.read_bytes().startswith(b"1 ") or not f.bus.name_has_owner(MM), 18)
        assert f.bus.name_has_owner(MM) and not received(reader)
        assert time.monotonic()-started>=12
        assert lane.read_bytes().startswith(b"1 ipv4v6 data.test ")
        # There is no bearer or new address until a separate readback.
        assert not f.mm(M2,MM+".Modem","ListBearers")
        lane.write_bytes(b"lane=1 phase=5 want=0 step=0 fail=0 switches=1\n")
        spin(lambda:not markers(root))
        assert not marker(root,"attach").exists() and snapshot(f)[0]==before
        assert not f.mm(M2,MM+".Modem","ListBearers")
        return dict(restore=1,lookup=0,commands=1,unconfirmed_bearers=0)


def exchanged(options):
    with isolated(options,restore=True) as (f,n,root,nm,reader):
        lane=root/"n084/data_lane"
        before=lane.read_bytes()
        started=time.monotonic()
        # The restored pair has passed the quiet interval and independent
        # SEC check, but the network dwell has not elapsed yet.
        spin(lambda:time.monotonic()-started>4)
        pair_path=marker(root,"pair")
        replacement=pair_path.with_suffix(".replace")
        replacement.write_bytes(pair_path.read_bytes())
        replacement.chmod(0o600)
        assert replacement.stat().st_ino!=pair_path.stat().st_ino
        replacement.replace(pair_path)
        spin(lambda:time.monotonic()-started>14 or not f.bus.name_has_owner(MM),16)
        assert not received(reader) and lane.read_bytes()==before
        assert not marker(root,"attach").exists() and not markers(root)
        return dict(same_bytes=True,same_identity=False,commands=0)


def ineligible(options):
    with isolated(options,failure=True) as (f,n,root,nm,reader):
        until=time.monotonic()+2.55
        spin(lambda:time.monotonic()>until)
        assert not received(reader)
        assert not marker(root,"lookup").exists() and not markers(root)
        assert f.bus.name_has_owner(MM)
        return dict(home=0,markers=0)


if __name__=="__main__":
    if not __debug__:raise SystemExit(2)
    parser=argparse.ArgumentParser()
    parser.add_argument("--contract",type=Path,required=True)
    opt=parser.parse_args()
    print(json.dumps(dict(program=sha(PROGRAM),qemu=bool(SYSROOT),result="OFFLINE_PASS",
        exchanged=exchanged(opt),interrupted=interrupted(opt),restored=restored(opt),authorized=authorized(opt),ineligible=ineligible(opt),physical="NOT_RUN"),sort_keys=True))
