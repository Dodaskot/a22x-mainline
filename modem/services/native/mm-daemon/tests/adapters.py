"""Exercise the five MM owner adapters on the selected, private fixture."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import select
import struct
import time

from audio import pair
from data import BEARER, BEARERS, Network, cli, spin, counts
from profiles import CONTROL, SOURCE, START, inputs, markers, received
from modes import update
from staged import M1, M2, MM, MODEM, PROGRAM, RUN, SYSROOT, card, refused, sha, snapshot, secondary, write


@contextlib.contextmanager
def joined(options, *, adapters=True, link=False):
    with contextlib.ExitStack() as stack:
        fds=[]
        def setup(root):
            inputs(root, failure=True)  # independently inhibit SIM2 lookup
            (root/"run").chmod(0o700)
            (root/"etc/a22x/data-sim").write_text("1\n")
            fd=os.open(root/"n084/home_request_v1", os.O_RDWR | os.O_NONBLOCK | os.O_CLOEXEC)
            stack.callback(os.close,fd)
            fds.append(fd)
        with pair(options,prepare_inputs=setup,adapters=adapters) as (f,n,root):
            nm=Network(f,0)
            try:
                yield f,n,root,fds[0],nm
                assert not nm.writes
                if link:
                    assert set(counts(root))=={"ip","iptables","ip6tables"}
                else:
                    assert not counts(root)
                n.quiet(.01)
            finally:
                nm.close()


def primary_reply(root):
    path=root/"sec"
    update(path,path.read_bytes()+f"{START+1} 19 ipc0 0a02/2 06303031303130\n".encode())
    path=root/"home_v1"
    update(path,path.read_bytes().replace(b"serial=0 phase=0 event=0\n",
           f"serial=1 phase=3 event={START+1}\n".encode(),1))
    path=root/"home_head_v1"
    update(path,path.read_bytes().replace(f"head={START} ".encode(),f"head={START+1} ".encode()))


def check(options):
    with joined(options) as (f,n,root,reader,nm):
        before=snapshot(f)[0]
        spin(lambda: received(reader),7)
        packet=os.read(reader,4096)
        assert len(packet)==168
        words=struct.unpack("<21Q",packet)
        assert words[:6]==(1,193,RUN,SOURCE,CONTROL,START)
        assert words[7]-words[6]==100_000_000 and words[8]==6
        assert words[9:]==(1,2,2,RUN,2,0,5,9,9,RUN,2,0)
        assert len(markers(root))==1
        primary_reply(root/"n084")
        spin(lambda:not markers(root),6)
        assert snapshot(f)[0]==before
        assert not received(reader)
        secondary(root/"n084",epoch=6,boundary=12)
        spin(lambda:snapshot(f)[0][M2][2]>before[M2][2])
        assert snapshot(f)[0][M1]==before[M1]
        assert not received(reader) and not markers(root)


def dormant(options):
    with joined(options,adapters=False) as (f,n,root,reader,nm):
        before=snapshot(f)[0]
        spin(lambda:"ListConnections" in nm.calls)
        end=time.monotonic()+.45
        spin(lambda:time.monotonic()>end)
        assert not received(reader) and not markers(root) and snapshot(f)[0]==before


def interrupted(options):
    with joined(options) as (f,n,root,reader,nm):
        spin(lambda:received(reader),7)
        packet=os.read(reader,4096)
        assert len(packet)==168 and struct.unpack_from("<Q",packet,8)==(193,)
        before={x.name:x.read_bytes() for x in markers(root)}
        assert len(before)==1
        card(root/"n084",status="CARD_NOT_PRESENT",event=3)
        spin(lambda:f.service.poll() is not None,5)
        assert f.service.returncode==73
        f.shutdown()
        assert not f.bus.name_has_owner(MM)
        refused(f)
        assert before=={x.name:x.read_bytes() for x in markers(root)}
        assert not received(reader)


def watch(options, *, change=False):
    with joined(options,link=True) as (f,n,root,reader,nm):
        spin(lambda:received(reader),7)
        assert len(os.read(reader,4096))==168
        primary_reply(root/"n084")
        spin(lambda:not markers(root),6)
        spin(lambda:"GetSettings" in nm.calls)
        if change:
            # Keep the same READY, generation and event count while the NM
            # read is in flight. An independent query token must still revoke it.
            def changed():
                node=root/"n084/sim-card-status"
                before=node.read_text("ascii")
                after=before.replace("query=READY","query=OTHER",1)
                assert before!=after
                write(node,after)
            nm.on_read=changed
        nm.state=100
        before=len(nm.calls)
        cli(f,"-m","0","--simple-connect=ip-type=ipv4v6")
        assert f.get(BEARERS[0],BEARER,"Connected")
        assert not f.get(M2,MODEM,"Bearers")
        try:
            spin(lambda:select.select([f.service.stdout],[],[],0)[0],6)
        except RuntimeError as err:
            raise AssertionError(nm.calls[before:]) from err
        result=f.service.stdout.readline().strip()
        assert result==("WATCH_REFUSED" if change else "WATCH_CONFIRMED"),(result,nm.calls[before:])
        calls=nm.calls[before:]
        assert calls.count("GetSettings")>=2 and not nm.writes,calls
        assert not markers(root) and not received(reader)
        assert not select.select([f.service.stdout],[],[],.15)[0]
        cli(f,"-m","0","--simple-disconnect")
        assert not f.get(BEARERS[0],BEARER,"Connected")
        assert not markers(root)
        return len(calls)


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--contract",type=Path,required=True)
    opt=parser.parse_args()
    assert __debug__
    dormant(opt)
    check(opt)
    interrupted(opt)
    reads=watch(opt)
    stale=watch(opt,change=True)
    print(json.dumps({"result":"OFFLINE_PASS","qemu":bool(SYSROOT),"program":sha(PROGRAM),
                      "physical":"NOT_RUN","primary_home":1,"control_writes":0,"default_queries":0,
                      "primary_interrupted":1,"retries":0,"network_reads":reads,"stale_reads":stale,"nm_writes":0},sort_keys=True))
