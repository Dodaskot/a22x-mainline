"""Wait for real production USSD deadlines on six isolated synthetic MM instances."""
from contextlib import ExitStack
import json
import time

from staged import PROGRAM, SYSROOT, sha, snapshot, wait
from io_fixture import USSD, pair, pump
from n084 import pair as wire_pair
from refusals import own, closed
from ussd import SLOTS, CORE, Invocation, check_frame


def confirm(channel, slot, modem, f):
    check_frame(channel.read(6, slot), "Initiate")
    channel.ack()
    wait(lambda: f.get(modem, USSD, "State") == 2)


def main():
    start = time.monotonic()
    with ExitStack() as stack:
        cases = []
        missing = []
        for slot, modem, peer in SLOTS:
            f, nodes = stack.enter_context(wire_pair())
            first = Invocation(f, modem, False, "Initiate", "*123#", timeout=52)
            check_frame(nodes.read(slot,"0c0801"), "Initiate")
            wait(lambda: f.get(modem, USSD, "State") == 2)
            (nodes.root/"sec").rename(nodes.root/"absent")
            missing.append((f, nodes, modem, first))
            for cancel in (False, True):
                f, channel, _ = stack.enter_context(pair())
                first = Invocation(f, modem, False, "Initiate", "*123#", timeout=52)
                confirm(channel, slot, modem, f)
                stop = None
                if cancel:
                    stop = Invocation(f, modem, False, "Cancel", timeout=52)
                    check_frame(channel.read(6, slot), "Cancel")
                    # No tagged write receipt. A transport timeout is
                    # ambiguous even when this particular peer stayed silent.
                cases.append((f, channel, modem, peer, first, stop))

        def complete():
            pump()
            return (all(first.rows and (stop is None or stop.rows) for _, _, _, _, first, stop in cases)
                    and all(first.rows for _, _, _, first in missing))

        wait(complete, timeout=46)
        elapsed = time.monotonic() - start
        assert elapsed >= 30
        for f, nodes, modem, first in missing:
            first.end(CORE+"Failed", "USSD: no answer from the network")
            assert f.get(modem, USSD, "State") == 1 and not nodes.marker()
            own(f, modem, USSD, "Initiate", CORE+"Failed", "s", "*123#")
            assert nodes.count == 1 and not nodes.marker()
            (nodes.root/"absent").rename(nodes.root/"sec")
            nodes.quiet()
        for f, channel, modem, peer, first, stop in cases:
            assert f.get(modem, USSD, "State") == 1
            assert not snapshot(f)[0][modem][3] & 8
            if stop is not None:
                first.end(CORE+"Failed", "USSD transport outcome unknown")
                stop.end(CORE+"Failed")
                channel.ack()
                own(f, peer, USSD, "Initiate", CORE+"InProgress", "s", "*123#")
                assert len(channel.log) == 2
                closed(f, channel, count=2)
            else:
                first.end(CORE+"Failed", "USSD: no answer from the network")
                assert not channel.markers() and len(channel.log) == 1
                channel.quiet()
        return int(elapsed*1000)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), slots=2, result="OFFLINE_PASS",
                          elapsed_ms=main(), network=2, missing_sec=2, missing_cancel_receipt=2, refused_restarts=2,
                          physical="NOT_RUN", retries=0), sort_keys=True))
