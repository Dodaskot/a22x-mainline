"""Isolated codec comparison. Use the same binary fixtures and count output bytes.

The Python peer contains only the pinned codec and this test loop. The
Rust peer is the example executable. Neither peer opens a service or
prepares a transport. Only the test's own child processes are measured.
"""
import hashlib
import json
from pathlib import Path
import platform
import select
import statistics
import struct
import subprocess
import sys
import tempfile
import time

from measure_bus import snapshot
from reference import Source
from runner import SYSROOT
from submit_parity import PROGRAM, frame, module

SOURCE=Source("release-ack",git_snapshot=True)
REPEATS=5
ROUNDS=512
WARMUP=16

PYTHON_LOOP=r"""
import struct,sys
source,target=sys.stdin.buffer,sys.stdout.buffer
def read(fmt):
    return struct.unpack(fmt,source.read(struct.calcsize(fmt)))
def run():
    corpus=[]
    for _ in range(read("<H")[0]):
        n,ref,report,size,minutes=read("<BBBII")
        address=source.read(n).decode()
        text=source.read(size).decode()
        corpus.append((address,text,ref,None if minutes==0xffffffff else minutes,bool(report)))
    target.write(b"READY\n")
    target.flush()
    while True:
        rounds,=read("<H")
        if not rounds:
            return
        count=total=0
        for _ in range(rounds):
            for address,text,ref,minutes,report in corpus:
                parts=encode(address,text,ref,validity=minutes,report=report)
                count+=len(parts)
                total+=sum(map(len,parts))
        target.write(struct.pack("<QQ",count,total))
        target.flush()
run()
"""


def corpus():
    templates=("A","abc","€","Г","𐍈","ש","ä","{}","ö€","ήΩ","0123456789","a😀")
    for idx,template in enumerate(templates):
        for size in (1,70,160,301):
            msg=(template*size)[:size]
            yield (("+" if idx%2 else "")+"0"*(idx+1),msg,idx*20,
                   (None,1,720,635040)[idx%4],bool((idx+size)%2))


def response(process,n):
    if not select.select([process.stdout],[],[],20)[0]:
        raise TimeoutError("offline test peer")
    data=process.stdout.read(n)
    if len(data)!=n:
        raise RuntimeError("offline test peer closed")
    return data


def measure(cmd,raw,counts):
    begin=time.monotonic_ns()
    with subprocess.Popen(cmd,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE) as proc:
        try:
            proc.stdin.write(raw)
            proc.stdin.flush()
            assert response(proc,6)==b"READY\n"
            ready_ms=(time.monotonic_ns()-begin)/1_000_000
            def batch(n):
                proc.stdin.write(struct.pack("<H",n))
                proc.stdin.flush()
                got=struct.unpack("<QQ",response(proc,16))
                assert got==tuple(n*x for x in counts),got
            batch(WARMUP)
            before=snapshot([proc.pid])
            start=time.monotonic_ns()
            batch(ROUNDS)
            elapsed=(time.monotonic_ns()-start)/1_000_000
            after=snapshot([proc.pid])
            proc.stdin.write(b"\x00\x00")
            proc.stdin.flush()
            assert proc.wait(timeout=10)==0
            assert not proc.stdout.read() and not proc.stderr.read()
        finally:
            if proc.poll() is None:
                proc.kill()
    return dict(ready_ms=ready_ms,cpu_ms=(after["cpu_ns"]-before["cpu_ns"])/1_000_000,
                wall_ms=elapsed,pss_kib=after["pss_kib"],rss_kib=after["rss_kib"])


def main():
    if SYSROOT or not __debug__:
        raise SystemExit("use native Python without -O")
    rows=list(corpus())
    raw=frame(rows)
    codec=module(SOURCE)
    encoded=[codec["encode"](number,text,ref,validity=minutes,report=report)
             for number,text,ref,minutes,report in rows]
    counts=(sum(map(len,encoded)),sum(len(part) for parts in encoded for part in parts))
    digest=hashlib.sha256(PROGRAM.read_bytes()).hexdigest()
    data={"rust":[],"python":[]}
    with tempfile.TemporaryDirectory(prefix="a22x-codec-") as directory:
        peer=Path(directory)/"peer.py"
        py=SOURCE.read(*SOURCE.files()["a22x_sms"])+b"\n"+PYTHON_LOOP.encode()
        peer.write_bytes(py)
        commands={"rust":[PROGRAM,"--benchmark-v1"],
                  "python":[sys.executable,"-I","-S","-B",peer]}
        for n in range(REPEATS):
            assert peer.read_bytes()==py
            for key in list(data)[::1 if n%2==0 else -1]:
                data[key].append(measure(commands[key],raw,counts))
    assert hashlib.sha256(PROGRAM.read_bytes()).hexdigest()==digest
    medians={k:{field:statistics.median(r[field] for r in results) for field in results[0]}
             for k,results in data.items()}
    print(json.dumps(dict(result="OFFLINE_PASS",source=SOURCE.evidence(),program_sha256=digest,
                          profile="standalone text SMS-SUBMIT encoders, no daemon",
                          machine=platform.machine(),python=platform.python_version(),
                          corpus_sha256=hashlib.sha256(raw).hexdigest(),
                          repeats=REPEATS,rounds=ROUNDS,warmup_messages=WARMUP*len(rows),
                          messages_per_run=ROUNDS*len(rows),units_per_run=ROUNDS*counts[0],
                          tpdu_bytes_per_run=ROUNDS*counts[1],medians=medians,runs=data,
                          physical="NOT_RUN",transport="NOT_RUN"),indent=2))


if __name__=="__main__":
    main()
