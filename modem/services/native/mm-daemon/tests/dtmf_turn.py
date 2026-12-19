"""Advance a synthetic private MM's event queue ahead of a due DTMF timer."""
import argparse
import json
import os
from pathlib import Path
import select
import signal
import time

from n084 import CALL
from staged import M1, M2, PROGRAM, SYSROOT, sha, wait
from voice_fixture import row
from voice_selected import grant, one, pair, table


def trial(options, slot, modem, phase, after_stop):
    with pair(options, prepare_inputs=grant) as (f, n, root):
        call = one(f, n, root, slot, modem)
        child = f.service
        args = child.args
        assert args[args.index("--private-socket")+1] == str(f.socket)
        assert f.socket.as_posix().startswith("/tmp/a22x-v5-bus-")
        assert root == f.socket.parent and "--selected-run-ns" in args
        assert child.poll() is None
        f.mm(call, CALL, "SendDtmf", "s", "12")
        assert n.read(slot, "02080301") == b"1"
        if after_stop:
            assert not n.read(slot, "0208030200")
        # Only suspend this test's own synthetic MM child. The corresponding
        # input already exists when the process wakes after the 100 ms gap.
        child.send_signal(signal.SIGSTOP)
        try:
            stopped, status = os.waitpid(child.pid, os.WUNTRACED)
            assert stopped == child.pid and os.WIFSTOPPED(status)
            n.quiet(.01)
            table(n, slot, row(1, 1, phase))
            time.sleep(.22)
        finally:
            child.send_signal(signal.SIGCONT)
        if not after_stop:
            # Even a hold must terminate the already-started continuous tone.
            assert not n.read(slot, "0208030200")
        wait(lambda: f.get(call, CALL, "State") == (5 if phase == 2 else 4))
        sent = bool(select.select([n.reader], [], [], .28)[0])
        if sent:
            assert n.read(slot, "02080301") == b"2"
            assert not n.read(slot, "0208030200")
        n.quiet(.1)
        assert sent == (phase == 1), (slot, phase, after_stop, sent)
        return int(sent)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    inputs = parser.parse_args()
    counts = [trial(inputs, slot, modem, phase, after_stop)
              for slot, modem in ((1, M1), (2, M2))
              for phase, after_stop in ((2, True), (2, False), (1, True))]
    assert counts == [0, 0, 1, 0, 0, 1]
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), slots=2,
                          result="OFFLINE_PASS", physical="NOT_RUN",
                          withheld_after_hold=4, completed_unchanged=2,
                          stops=6 + sum(counts), duplicate_commands=0), sort_keys=True))
