"""An isolated MM owner and mmcli consume both independent NR indications."""
import json
import os
import time

from staged import (M1,M2,MM,MODEM,MROOT,OM,PROGRAM,REG,SIMPLE,SYSROOT,
                    fixture,prepare,secondary,sha,snapshot,state,write)
from private_fixture import PROPS
from io_fixture import pump

LTE, NR = 1 << 14, 1 << 15


def indication(root, scg, *, now=None):
    raw = (root/"sim2_v2").read_text("ascii")
    assert raw.startswith("version=2 ") and raw.endswith("\n")
    now = time.clock_gettime_ns(time.CLOCK_BOOTTIME) if now is None else now
    return raw[0:8]+"1"+raw[9:-1]+f" observed_boot_ns={now} scg={scg}\n"


def refresh(root,scg,**kwargs):
    # The optional node keeps its inode. Replace only in the stale-path trial.
    node=root/"sim2_nr_v1"
    with node.open("w",encoding="ascii") as output:
        os.fchmod(output.fileno(),0o600)
        output.write(indication(root,scg,**kwargs))


def access(f,one,two,*,cli=False):
    lines,children=snapshot(f)
    assert set(lines)=={M1,M2} and not children
    managed=f.mm(MROOT,OM,"GetManagedObjects")
    for slot,(modem,nr) in enumerate([(M1,one),(M2,two)],start=1):
        mask=(LTE|NR) if nr else LTE
        assert managed[modem][MODEM]["AccessTechnologies"]==mask
        assert f.get(modem,MODEM,"AccessTechnologies")==mask
        assert f.mm(modem,SIMPLE,"GetStatus")["access-technologies"]==mask
        assert f.get(modem,REG,"RegistrationState")== (1 if slot==1 else 5)
        assert f.get(modem,MODEM,"CurrentModes")==(0,0)
        if cli:
            keys=[s.split(":",1)[1].strip() for s in f.cli("-m",modem,"-K").splitlines()
                  if s.startswith("modem.generic.access-technologies.value[")]
            assert keys==(["lte","5gnr"] if nr else ["lte"]),keys
    assert f.get(M2,MODEM,"SignalQuality")== (0,False)
    return (int(lines[M1][2]),int(lines[M2][2]))


def main():
    with fixture(start=False) as f:
        root=prepare(f)
        refresh(root,0)
        f.start()
        uid=f.bus.get_name_owner(MM)
        generation=access(f,0,0)
        assert generation==(1,1)
        pump()
        f.signals.clear()
        for one,two in ((0,1),(1,1),(1,0),(0,0)):
            state(root,scg=one)
            refresh(root,two)
            assert access(f,one,two,cli=True)==generation
        pump()
        actual=[(str(path),int(fields[1]["AccessTechnologies"])) for path,iface,method,sig,fields in f.signals
                if iface==PROPS and method=="PropertiesChanged" and sig=="sa{sv}as"
                and fields[0]==MODEM and "AccessTechnologies" in fields[1]]
        assert actual==[(M2,LTE|NR),(M1,LTE|NR),(M2,LTE),(M1,LTE)],actual
        for stamp in (1,2**64-1):
            refresh(root,1,now=stamp)
            assert access(f,0,0)==generation
        refresh(root,1)
        assert access(f,0,1)==generation
        # The old NR sample loses authority on the next generation even
        # when both new domains report the same LTE registration.
        secondary(root,epoch=6,boundary=12)
        replacement=access(f,0,0)
        assert replacement[0]==1 and replacement[1]>1
        refresh(root,1)
        assert access(f,0,1)==replacement
        node=root/"sim2_nr_v1"
        old=node.stat().st_ino
        write(node,node.read_text("ascii"))
        assert node.stat().st_ino!=old
        assert access(f,0,0)==replacement and f.bus.get_name_owner(MM)==uid
    with fixture(start=False) as f:
        root=prepare(f)
        state(root,scg=1)
        f.start()
        refresh(root,1)
        assert access(f,1,0)==(1,1)
    print(json.dumps(dict(program=sha(PROGRAM),qemu=bool(SYSROOT),result="OFFLINE_PASS",
                          slots=2,mmcli=8,changes=4,swap=1,stale=2,replaced_node=1,
                          missing_at_start=1,commands=0,physical="NOT_RUN"),sort_keys=True))


if __name__=="__main__":
    main()
