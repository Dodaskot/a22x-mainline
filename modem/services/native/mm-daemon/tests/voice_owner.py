"""Two pinned Rust daemons. Every command uses a private bus and a datagram."""
import argparse
import json
from pathlib import Path

from voice_fixture import row, waiter
from operations import (CALL, M1, M2, MM, NUMBER, OF, PROGRAM, SYSROOT, VOICE,
                        Deferred, pair, pump, sha, snapshot, wait)
from ofono_owner import bridge, names, owner_args, properties, refused, ERR

PIN = ("5698eb7dd73528adb1e2181063dae31a20145d1b38febce281781b1cc4d908c5",
       "9d644d4885d971a3d15b76c5977276d02a64454fc484569e9a0f76c77f020e11")
MANAGER = "VoiceCallManager"


def exercise(binary, slot, release, legacy=False, failed=False):
    modem = (M1,M2)[slot-1]
    with pair(voice=not legacy) as (f,p,_), bridge(f,owner_args(f,binary)) as frontend:
        uuid = f.bus.get_name_owner(MM)
        radio = names(f)[slot]
        def call(method,signature="",*args):
            return Deferred(f,radio,OF+"."+MANAGER,method,signature,*args,name=OF)
        def states():
            return sorted(str(props["State"]) for _,props in f.of(radio,MANAGER,"GetCalls"))
        dial = call("Dial","ss",NUMBER,"default")
        assert p.read(1,slot)==NUMBER.encode()
        p.ack()
        wait(lambda:pump() or dial.rows)
        assert len(dial.rows)==1 and isinstance(dial.rows[0],tuple)
        path,=dial.rows[0]
        active,=f.mm(modem,VOICE,"ListCalls")
        assert snapshot(f)[1][active]==(slot,1,True)
        p.event(2,0x0206,b"\x01"+row(1,1,1),seq=1,tag=0)
        wait(lambda:properties(f,path,"VoiceCall")["State"]=="active")
        assert snapshot(f)[1][active]==(slot,1,False)
        if legacy:
            refused(f,ERR+"NotImplemented",radio,MANAGER,"SendTones","s","a")
            p.quiet()
            return
        tones=call("SendTones","s","a#")
        for key in b"A#":
            assert p.read(8,slot)==bytes([2,8,3,1,key])
            assert p.read(8,slot)==bytes([2,8,3,2,0])
        tones.end()
        waiting=waiter(f,p,slot,modem,active)
        wait(lambda:states()==["active","waiting"])
        request=call("ReleaseAndAnswer" if release else "HoldAndAnswer")
        assert p.read(9,slot)==bytes([2 if release else 4,255])+bytes(83)
        assert all(snapshot(f)[1][obj]==(slot,1,True) for obj in [active,waiting])
        if failed:
            p.ack(3)
            wait(lambda:pump() or request.rows)
            assert len(request.rows)==1 and str(request.rows[0]).startswith(ERR)
            assert len(p.markers())==2
        else:
            p.ack()
            request.end()
            rows=b"\x01" if release else b"\x02"+row(1,1,2)
            p.event(2,0x0206,rows+row(2,0,1,b"00000002"),seq=4,tag=0)
            wait(lambda:states()==(["active"] if release else ["active","held"]))
            assert f.get(waiting,CALL,"State")==4
            assert snapshot(f)[1][waiting]==(slot,1,False)
            assert p.markers()
        p.quiet()
        assert f.bus.get_name_owner(MM)==uuid and frontend.poll() is None
        assert [x[0] for x in p.log]==[1,8,8,8,8,7,9]


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("--owner-dir",required=True,type=Path)
    binary=parser.parse_args().owner_dir/("arm64" if SYSROOT else "")/"a22x-ofono-owner"
    assert __debug__ and sha(binary)==PIN[int(bool(SYSROOT))]
    for slot in (1,2):
        exercise(binary,slot,False,legacy=True)
        for release in (False,True):
            exercise(binary,slot,release)
        exercise(binary,slot,False,failed=True)
    print(json.dumps(dict(result="OFFLINE_PASS",physical="NOT_RUN",qemu=bool(SYSROOT),
                          mm=sha(PROGRAM),ofono=sha(binary),slots=2,legacy=2,pairs=4,
                          unknown=2,tones=12,retries=0),sort_keys=True))


if __name__=="__main__":
    main()
