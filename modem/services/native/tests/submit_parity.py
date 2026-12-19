"""Bit-exact comparison against the qualified, unmodified SMS codec.

The corpus contains generated strings only. Emit counts, hashes and lookup
indices, never raw submitted text, addresses or PDUs in diagnostics.
"""
import argparse
from collections import Counter
import hashlib
import json
import random
import struct
import subprocess

from reference import Source
from runner import SYSROOT, command, executable

PROGRAM=executable("examples/submit_oracle")
SOURCES=("sms-ack","voice-ack","release-ack")
RECORD=struct.Struct("<BBBII")


def module(source):
    path,digest=source.files()["a22x_sms"]
    code=source.read(path,digest)
    namespace={}
    exec(compile(code,str(path),"exec"),namespace)
    return namespace


def frame(items):
    output=bytearray(struct.pack("<H",len(items)))
    for number,text,ref,validity,report in items:
        address=number.encode()
        body=text.encode()
        minutes=0xffffffff if validity is None else validity
        output.extend(RECORD.pack(len(address),ref,int(report),len(body),minutes))
        output.extend(address)
        output.extend(body)
    return output


def cases(sms):
    default=sms["GSM"].replace("\x1b","")
    extended="".join(sms["EXT"].values())
    intl="їЄґКнязь💬🍁🌄文नमस्तेشَ🇺🇦\u0301"
    for letter in default+extended+intl+"\x00\x1b":
        yield ("0",letter,0,None,False)
        yield ("+000",letter,255,1,True)
    boundaries=(None,0,1,4,5,6,719,720,721,749,750,751,1439,1440,1441,
                2879,2880,2881,43199,43200,43201,50399,50400,50401,635039,635040,635041)
    for count in range(1,21):
        for validity in boundaries:
            for report in (False,True):
                yield (("+" if report else "")+("0123456789"*2)[:count],"test",count,validity,report)
    for number in ("","+","++123","1+23","123 ","+ 123","*123#","１２３","0"*21,"+1"*16):
        yield (number,"text",1,720,True)
    for code,limit in (("x",153),("€",76),("ї",67),("🍁",33)):
        for length in (0,1,limit-1,limit,limit+1,2*limit-1,2*limit,2*limit+1,
                       255*limit-1,255*limit,255*limit+1,255*153+1):
            yield ("00001",code*length,255,635040,True)
    for length in range(0,315):
        yield ("+01","x"*length+"€"*199,0,1440,False)
        yield ("01","ї"*length+"🌄"*71,254,None,True)
    rng=random.Random(20261215)
    for i in range(8192):
        alphabet=(default,extended,default+extended,intl,default+intl)[i%5]
        length=rng.choice((1,34,65,66,67,68,70,71,79,80,81,151,152,153,154,159,160,161,308,451))
        text="".join(rng.choices(alphabet,k=length))
        number=("+" if i%2 else "")+"0"*(1+i%20)
        yield (number,text,rng.randrange(256),rng.randrange(1,635041) if i%4 else None,bool(i%3))


def compare(source):
    digest=hashlib.sha256(PROGRAM.read_bytes()).hexdigest()
    sms=module(source)
    raw=subprocess.run(command(PROGRAM)+["--validity-v1"],check=True,capture_output=True,timeout=30)
    assert raw.stdout==bytes(sms["relative_validity"](n) for n in range(1,635041))
    assert not raw.stderr
    records=list(cases(sms))
    payload=frame(records)
    result=subprocess.run(command(PROGRAM)+["--compare-v1"],input=payload,capture_output=True,
                          timeout=90,check=True)
    assert not result.stderr
    counts=Counter()
    offset=0
    for index,(number,text,ref,minutes,report) in enumerate(records):
        try:
            expected=sms["encode"](number,text,ref,validity=minutes,report=report)
        except ValueError:
            expected=[]
        if result.stdout[offset]!=len(expected):
            raise AssertionError(("part count differs",index))
        offset+=1
        counts["valid" if expected else "invalid"]+=1
        if len(expected)>1:
            counts["multipart"]+=1
        if len(expected)==255:
            counts["maximum_parts"]+=1
        for seq,unit in enumerate(expected):
            length=result.stdout[offset]
            offset+=1
            if result.stdout[offset:offset+length]!=unit:
                raise AssertionError(("TPDU differs",index,seq))
            counts["units"]+=1
            counts["tpdu_bytes"]+=length
            offset+=length
    assert offset==len(result.stdout)
    assert hashlib.sha256(PROGRAM.read_bytes()).hexdigest()==digest
    for bad in (payload[:1],payload[:7],payload+b"\x00"):
        negative=subprocess.run(command(PROGRAM)+["--compare-v1"],input=bad,
                                stdout=subprocess.DEVNULL,stderr=subprocess.PIPE,timeout=25)
        assert negative.returncode!=0 and len(negative.stderr)<256
    return dict(result="OFFLINE_PASS",source=source.evidence(),qemu_user=bool(SYSROOT),
        program_sha256=digest,program_bytes=PROGRAM.stat().st_size,counts=counts,records=len(records),
        payload_sha256=hashlib.sha256(payload).hexdigest(),
        result_sha256=hashlib.sha256(result.stdout).hexdigest(),
        validity_checked=len(raw.stdout),validity_sha256=hashlib.sha256(raw.stdout).hexdigest(),
        bad_framing=3,transport="NOT_RUN",physical="NOT_RUN")


def main():
    if not __debug__:
        raise SystemExit("test requires assertions")
    parser=argparse.ArgumentParser()
    parser.add_argument("--reference",choices=SOURCES,default="release-ack")
    args=parser.parse_args()
    print(json.dumps(compare(Source(args.reference,git_snapshot=True)),indent=2))


if __name__=="__main__":
    main()
