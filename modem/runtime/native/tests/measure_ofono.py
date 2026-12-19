"""One D18 provider, two oFono implementations, identical read workload.

The Python adapter also implements active functions. Benchmark only the
common discovery API, excluding the fixture, the bus and all clients.
"""
import contextlib
import hashlib
import json
import platform
import time

from external_ofono import OFONO_FILE, OFONO_SHA, process, wait
from measure_bus import IDLE_SECONDS, REPEATS, ROUNDS, WARMUP, delta, medians, snapshot
from ofono_view import BINARY, SIM1, SIM2, change, modems, properties, provider, published, stats
from private_fixture import fixture
from reference import Source
from runner import SYSROOT

SOURCE = Source("sms-ack", git_snapshot=True)


@contextlib.contextmanager
def frontend(f, args, rust, script):
    if rust:
        with published(f,args) as view:
            yield view
    else:
        with process(f,None,script,expect_empty=False) as (proc,_):
            yield proc


def query(f):
    radios=modems(f)
    if len(radios)!=2:
        return False
    assert set(radios)=={SIM1,SIM2}
    for path in (SIM1,SIM2):
        modem=properties(f,path,"Modem")
        assert radios[path]==modem and modem["Online"] and modem["Powered"]
        sim=properties(f,path,"SimManager")
        assert sim["Present"] and sim["PinRequired"]=="none"
        network=properties(f,path,"NetworkRegistration")
        assert network["Status"]==("registered" if path==SIM1 else "roaming")
        assert network["Technology"]=="lte"
        if path==SIM1:
            assert network["Strength"]==64
    return True


def measure(rust, script):
    with fixture(start=False) as f, provider(f,SOURCE) as (_,args):
        path=f.socket.parent/"adapter.py"
        path.write_bytes(script)
        start=time.monotonic_ns()
        with frontend(f,args,rust,path) as proc:
            wait(lambda:query(f))
            ready_ms=(time.monotonic_ns()-start)/1e6
            pids=[proc.pid]
            for _ in range(WARMUP):
                assert query(f)
            warm=snapshot(pids)
            start=time.monotonic_ns()
            for _ in range(ROUNDS):
                assert query(f)
            after=snapshot(pids)
            reads=delta(warm,after,start)
            time.sleep(.1)
            settled=snapshot(pids)
            start=time.monotonic_ns()
            time.sleep(IDLE_SECONDS)
            idle=delta(settled,snapshot(pids),start)
            counters=stats(f)
            assert counters==((1,2,0,0) if rust else (1,0,2,0)), counters
            return dict(ready_ms=ready_ms,rss_kib=after["rss_kib"],pss_kib=after["pss_kib"],
                        reads=reads,idle=idle,managed=counters[0],active_only=counters[1],
                        all_sim_properties=counters[2],other_reads=counters[3])


def locked(rust, script):
    with fixture(start=False) as f, provider(f,SOURCE) as (_,args):
        path=f.socket.parent/"adapter.py"
        path.write_bytes(script)
        change(f,"locked")
        with frontend(f,args,rust,path):
            wait(lambda:len(modems(f))==2)
            fields=properties(f,SIM2,"SimManager")
            result=dict(present=bool(fields["Present"]),pin_required=fields.get("PinRequired"))
            if rust:
                assert result==dict(present=True,pin_required="pin")
            else:
                assert result==dict(present=False,pin_required=None)
            return result


def main():
    if SYSROOT or not __debug__:
        raise SystemExit("use native Python without -O")
    digest=hashlib.sha256(BINARY.read_bytes()).hexdigest()
    script=SOURCE.read(OFONO_FILE,OFONO_SHA)
    raw={"rust_view":[],"python_adapter":[]}
    pins={key:locked(key=="rust_view",script) for key in raw}
    for i in range(REPEATS):
        for key in list(raw)[::1 if i%2==0 else -1]:
            raw[key].append(measure(key=="rust_view",script))
    assert hashlib.sha256(BINARY.read_bytes()).hexdigest()==digest
    print(json.dumps(dict(profile="same discovery API, single frontend, D18 provider excluded",
        architecture=platform.machine(),python=platform.python_version(),repeats=REPEATS,
        queries=7*ROUNDS,warmup_queries=7*WARMUP,slots=2,submitted_operations=0,
        program_sha256=digest,python_ofono_sha256=OFONO_SHA,source=SOURCE.evidence(),
        medians={k:medians(v) for k,v in raw.items()},raw=raw,locked_pin_fixture=pins,
        physical="NOT_RUN",hardware_wakeups="NOT_RUN",battery="NOT_RUN"),indent=2,sort_keys=True))


if __name__=="__main__":
    main()
