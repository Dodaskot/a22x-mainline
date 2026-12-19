"""Observe two explicit client attempts after an indeterminate voice write.

The transport sink counts a request first and raises OSError afterwards.
No descriptor is opened. Calls are synthetic. The second method invocation
is deliberately sent by this private negative test, never by an adapter.
"""
import argparse
import hashlib
import json

import dbus

from external_ofono import OFONO_VOICE_ACK_SHA, process, wait
from ofono_bridge import (ERR, NUMBER, PROGRAM, Recipe, bridge, control, names, pair,
                          plan, properties, stats)
from reference import Source
from runner import SYSROOT



def failed(f,request):
    try:
        f.of(*request)
    except dbus.DBusException as error:
        name=error.get_dbus_name()
        assert name in (ERR+"Failed",ERR+"InProgress",ERR+"NotAvailable"),name
        return name
    raise AssertionError("an uncertain transaction was reported successful")


def attempt(program,rust,slot,kind):
    with pair(program) as (f,_,args):
        frontend=bridge(f,args) if rust else process(f,Source(program.reference,git_snapshot=True),expect_empty=False,
                                                    expected_sha=OFONO_VOICE_ACK_SHA)
        with frontend:
            return try_twice(f,slot,kind)


def try_twice(f,slot,kind):
    radio=wait(lambda:names(f).get(slot))
    if kind=="dial":
        request=(radio,"VoiceCallManager","Dial","ss",NUMBER,"default")
    else:
        current=control(f,"Incoming","ys",slot,"call")
        path=wait(lambda:f.of(radio,"VoiceCallManager","GetCalls"))[0][0]
        assert properties(f,path,"VoiceCall")["State"]=="incoming"
        if kind=="hangup":
            control(f,"Step","os",current,"active")
            wait(lambda:properties(f,path,"VoiceCall")["State"]=="active")
        request=(path,"VoiceCall",kind.capitalize())
    plan(f,"uncertain-"+kind)
    before=stats(f)
    first=failed(f,request)
    assert first==ERR+"Failed"
    after=stats(f)
    key=kind+str(slot)
    assert key not in before and after[key]==1
    second=failed(f,request)
    final=stats(f)
    assert kind+str(3-slot) not in final
    mm={"answer":"Accept","dial":"Start","hangup":"Hangup"}[kind]
    return dict(slot=slot,action=kind,first=first,second=second,
                mm_attempts=final[mm],transaction_attempts=final[key])


def main():
    if not __debug__:
        raise SystemExit("test requires assertions")
    parser=argparse.ArgumentParser()
    parser.add_argument("--reference",choices=("voice-ack","release-ack"),default="voice-ack")
    parser.add_argument("--require-single",action="store_true")
    args=parser.parse_args()
    digest=hashlib.sha256(PROGRAM.read_bytes()).hexdigest()
    program=Recipe(PROGRAM,args.reference)
    observed={name:[attempt(program,name=="rust",slot,kind)
                    for kind in ("dial","answer","hangup") for slot in (1,2)]
              for name in ("rust","python")}
    assert hashlib.sha256(PROGRAM.read_bytes()).hexdigest()==digest
    repeated={name:[(row["slot"],row["action"]) for row in rows
                        if row["transaction_attempts"]!=1] for name,rows in observed.items()}
    failed=bool(repeated["rust"]) or bool(args.require_single and repeated["python"])
    result="OFFLINE_FAIL" if failed else "OFFLINE_OBSERVED" if repeated["python"] else "OFFLINE_PASS"
    print(json.dumps(dict(result=result,qemu_user=bool(SYSROOT),program_sha256=digest,source=Source(args.reference,git_snapshot=True).evidence(),
          ofono_sha256=OFONO_VOICE_ACK_SHA,observed=observed,repeated=repeated,physical="NOT_RUN"),indent=2))
    if failed:
        raise SystemExit(1)


if __name__=="__main__":
    main()
