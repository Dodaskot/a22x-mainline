"""Same public oFono workload, first built-in and then Python over Rust MM.

Measure only processes spawned inside this test. Never include a real service,
a subscriber operation, a different modem implementation, or the test bus.
"""
import contextlib
import hashlib
import json
from pathlib import Path
import platform
import statistics
import time

from external_ofono import OFONO_FILE,OFONO_SHA,enumerate_radios,exercise,process,wait
from private_fixture import PROGRAM,fixture
from reference import Source
from runner import SYSROOT

REPEATS = 3
ROUNDS = 100
WARMUP = 8
IDLE_SECONDS = 1.0


def snapshot(pids):
    result={name:0 for name in ("cpu_ns","voluntary","involuntary","rss_kib","pss_kib")}
    for pid in pids:
        path=Path("/proc")/str(pid)
        result["cpu_ns"]+=int((path/"schedstat").read_text().split()[0])
        for file,items in [("status",{"voluntary_ctxt_switches:":"voluntary",
                                      "nonvoluntary_ctxt_switches:":"involuntary"}),
                           ("smaps_rollup",{"Pss:":"pss_kib","Rss:":"rss_kib"})]:
            used=set()
            for row in (path/file).read_text().splitlines():
                field=row.split()[0]
                if field in items:
                    result[items[field]] += int(row.split()[1])
                    used.add(field)
            assert used==set(items)
    return result


def delta(before,after,start):
    return dict(cpu_ms=(after["cpu_ns"]-before["cpu_ns"])/1e6,
                voluntary=after["voluntary"]-before["voluntary"],
                involuntary=after["involuntary"]-before["involuntary"],
                wall_ms=(time.monotonic_ns()-start)/1e6)


def query(f,radios):
    # Discovery plus registration for both paths is three method calls.
    assert enumerate_radios(f)==radios
    for radio in radios.values():
        assert f.of(radio,"Modem","GetProperties")["Online"]
        assert f.of(radio,"SimManager","GetProperties")["Present"]
        assert not f.of(radio,"VoiceCallManager","GetCalls")
        assert not f.of(radio,"MessageManager","GetMessages")


def measure(external,script):
    with fixture(start=False) as f, contextlib.ExitStack() as stack:
        path=f.socket.parent/"adapter.py"
        path.write_bytes(script)
        start=time.monotonic_ns()
        peers=None
        pids=[]
        if external:
            peers=stack.enter_context(process(f,None,path))
            pids.append(peers[0].pid)
            f.command+=["--mm-for-ofono",peers[1],str(peers[0].pid)]
        f.start()
        stack.callback(f.shutdown)
        pids.append(f.service.pid)
        f.line(1,8,"home")
        f.line(2,14,"roaming")
        radios=wait(lambda:enumerate_radios(f))
        ready=(time.monotonic_ns()-start)/1e6
        assert set(radios)=={"registered","roaming"}
        for _ in range(WARMUP):
            query(f,radios)
        warm=snapshot(pids)
        start=time.monotonic_ns()
        for _ in range(ROUNDS):
            query(f,radios)
        after=snapshot(pids)
        reads=delta(warm,after,start)
        start=time.monotonic_ns()
        exercise(f,peers)
        final=snapshot(pids)
        operations=delta(after,final,start)
        time.sleep(.1)
        settled=snapshot(pids)
        start=time.monotonic_ns()
        time.sleep(IDLE_SECONDS)
        idle=delta(settled,snapshot(pids),start)
        return dict(ready_ms=ready,processes=len(pids),rss_kib=after["rss_kib"],
                    pss_kib=after["pss_kib"],reads=reads,operations=operations,idle=idle)


def medians(rows):
    if isinstance(rows[0],dict):
        return {key:medians([r[key] for r in rows]) for key in rows[0]}
    return round(statistics.median(rows),3)


def main():
    if SYSROOT or not __debug__:
        raise SystemExit("use native Python without -O")
    digest=hashlib.sha256(PROGRAM.read_bytes()).hexdigest()
    script=Source("candidate",git_snapshot=True).read(OFONO_FILE,OFONO_SHA)
    raw={"rust_combined":[],"rust_mm_python_ofono":[]}
    for i in range(REPEATS):
        for key in list(raw)[::1 if i%2==0 else -1]:
            raw[key].append(measure(key=="rust_mm_python_ofono",script))
    assert hashlib.sha256(PROGRAM.read_bytes()).hexdigest()==digest
    print(json.dumps(dict(profile="same API subset, private bus, hardware absent",
        architecture=platform.machine(),python=platform.python_version(),repeats=REPEATS,
        queries=11*ROUNDS,warmup_queries=11*WARMUP,slots=2,submitted_operations=6,
        program_sha256=digest,python_ofono_sha256=OFONO_SHA,
        medians={k:medians(v) for k,v in raw.items()},raw=raw,physical="NOT_RUN",
        hardware_wakeups="NOT_RUN",battery="NOT_RUN"),indent=2,sort_keys=True))


if __name__=="__main__":
    main()
