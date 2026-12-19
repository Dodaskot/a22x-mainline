"""Verify the frontend's actual, independent 31-second USSD deadline.

Run only on the synthetic private bus. The MM stub deliberately withholds
its own timeout until after the client observes the frontend's deadline.
"""
import argparse
import hashlib
import json
from pathlib import Path
import time

from bridge_ussd import SUP, actions, awaiting, event, finish, interactive, signals, state
from ofono_bridge import ERR, PROGRAM, Recipe, bridge, clients, names, pair, refused, take, wait
from reference import Source
from runner import SYSROOT


def main():
    if not __debug__:
        raise SystemExit("test requires assertions")
    parser=argparse.ArgumentParser()
    parser.add_argument("archive",type=Path)
    args=parser.parse_args()
    scripts=clients(args.archive,ussd=True)
    recipe=Recipe(PROGRAM,"voice-ack")
    digest=hashlib.sha256(PROGRAM.read_bytes()).hexdigest()
    with pair(recipe) as (f,_,args),bridge(f,args):
        radio=names(f)[1]
        start=time.monotonic_ns()
        with interactive(f,scripts,"initiate-ussd",radio,"*123#") as proc:
            awaiting(f,1,radio,"initiate")
            take(f)
            finish(proc,ERR+"Timedout",timeout=42)
            elapsed=(time.monotonic_ns()-start)/1e9
            assert 31<=elapsed<=42,elapsed
        assert state(f,radio)=="active"
        refused(f,ERR+"InProgress",radio,SUP,"Initiate","s","*123#")
        event(f,1,"end")
        wait(lambda:state(f,radio)=="idle")
        assert signals(f,radio)==[("PropertyChanged","sv",["State","idle"])]
        assert actions(f)=={"Initiate":1,"initiate1":1}
    assert hashlib.sha256(PROGRAM.read_bytes()).hexdigest()==digest
    print(json.dumps(dict(result="OFFLINE_PASS",source=Source(recipe.reference,git_snapshot=True).evidence(),
        program_sha256=digest,qemu_user=bool(SYSROOT),client_deadline_s=elapsed,
        frontend_error=ERR+"Timedout",automatic_resubmissions=0,stale_replies_forwarded=0,
        physical="NOT_RUN"),indent=2))


if __name__=="__main__":
    main()
