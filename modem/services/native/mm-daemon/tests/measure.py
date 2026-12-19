"""Time the same eight queries to two private MM processes on native Linux.

The pinned D18 fixture imports SHA-checked handlers without constructing its
hardware owner. Rust includes the full selected profile, file-backed synthetic
n084 and the inactive audio executor. No caller sends any commands. These
numbers compare request workloads, not whole-device energy or boot times.
"""
import argparse
import contextlib
import json
from pathlib import Path
import platform
import statistics
import time

from staged import M1,M2,MROOT,MM,MODEM,OM,PROGRAM,SIM,SYSROOT,fixture,sha,snapshot
from private_fixture import PROPS
from authority_provider import arguments,reference
from ofono_owner import provider
from ofono_bridge import stats
from callaudio_relay import sample
from audio import pair

REPEATS=3
ROUNDS=80
IDLE=2.0


def read(f):
    links,children=snapshot(f)
    objects=f.mm(MROOT,OM,"GetManagedObjects")
    assert set(objects)==set(links)=={M1,M2} and not children
    for i,modem in enumerate((M1,M2)):
        current=objects[modem][MODEM]
        card,slot,generation,_=links[modem]
        assert current["Sim"]==card and slot==i+1 and generation
        props=f.mm(card,PROPS,"GetAll","s",SIM)
        assert f.get(card,SIM,"Active")==props["Active"] and props["Active"]
    assert not f.mm(M1,MM+".Modem.Voice","ListCalls")
    assert not f.mm(M2,MM+".Modem.Voice","ListCalls")


@contextlib.contextmanager
def process(args,rust):
    if rust:
        with pair(args) as (f,n,_):
            yield f,f.service
            n.quiet(.03)
    else:
        with fixture(start=False) as f,provider(f,args) as (child,_):
            before=stats(f)
            yield f,child
            after=stats(f)
            assert all(v==before.get(k,0) for k,v in after.items() if not k.startswith("List")),after


def run(args,rust):
    with process(args,rust) as (f,child):
        for _ in range(5):read(f)
        initial=sample(child.pid)
        start=time.monotonic_ns()
        time.sleep(IDLE)
        wall_idle=time.monotonic_ns()-start
        first=sample(child.pid)
        start=time.monotonic_ns()
        for _ in range(ROUNDS):read(f)
        wall=time.monotonic_ns()-start
        end=sample(child.pid)
        assert child.poll() is None
        return dict(rss_kib=end["Rss"],pss_kib=end["Pss"],
                    idle_cpu_ms_s=round((first["cpu_ns"]-initial["cpu_ns"])*1000/wall_idle,3),
                    cpu_us_query=round((end["cpu_ns"]-first["cpu_ns"])/(ROUNDS*8*1000),2),
                    wall_us_query=round(wall/(ROUNDS*8*1000),2))


if __name__=="__main__":
    if not __debug__ or SYSROOT:raise SystemExit("native process only")
    parser=arguments(argparse.ArgumentParser())
    parser.add_argument("--contract",type=Path,required=True)
    args=parser.parse_args()
    args.program=PROGRAM
    source=reference(args)
    results={"python_fixture":[],"rust_selected":[]}
    for i in range(REPEATS):
        for k in list(results)[::1 if i%2==0 else -1]:
            results[k].append(run(args,k=="rust_selected"))
    # No NetworkManager is present during this comparison. An absent service
    # once caused a continuous GetNameOwner loop at ~780 ms/s. Keep a wide
    # margin over idle costs to avoid encoding one host's CPU performance.
    idle=statistics.median(r["idle_cpu_ms_s"] for r in results["rust_selected"])
    assert idle < 150, ("active polling with absent NetworkManager",idle)
    medians={k:{field:statistics.median(s[field] for s in rows) for field in rows[0]} for k,rows in results.items()}
    print(json.dumps(dict(program=sha(PROGRAM),source=source.evidence(),host=platform.machine(),
          result="OFFLINE_PASS",physical="NOT_RUN",commands=0,queries=8*ROUNDS,repeats=REPEATS,
          idle_s=IDLE,median=medians,samples=results),sort_keys=True))
