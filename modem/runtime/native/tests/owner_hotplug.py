"""Post-admission, read-only hotplug races on an isolated Authority1."""
import argparse
import hashlib
import json
from pathlib import Path

from ofono_owner import (OF, FDO, PROGRAM, SYSROOT, arguments, bridge, control, names, pair,
                         plan, reference, refused, wait)


def run(options):
    reference(options)
    with pair(options) as (f, _, args), bridge(f, args) as worker:
        peer = f.bus.get_name_owner(OF)
        for transition in ("hotplug-active", "hotplug-gate"):
            old = names(f)
            plan(f, transition)
            wait(lambda: names(f).get(2, old[2]) != old[2])
            assert names(f)[1] == old[1]
            assert peer == f.bus.get_name_owner(OF)
            refused(f, FDO + "UnknownObject", old[2], "MessageManager", "GetProperties")
            assert not control(f, "Reads").get("Invoke")
        assert control(f, "Reads")["MissingActive"] == 1
        plan(f, "permanent-active")
        assert worker.wait(timeout=5) != 0
        wait(lambda: not f.bus.name_has_owner(OF))
        reads = control(f, "Reads")
        assert reads["MissingActive"] == 3 and not reads.get("Invoke")
    return dict(renewed=2, stale_paths_refused=2, permanent_fault_reads=2,
                lost_owner=True, commands=0, physical="NOT_RUN", result="OFFLINE_PASS",
                qemu=bool(SYSROOT), daemon=options.daemon_sha256,
                program=hashlib.sha256(options.program.read_bytes()).hexdigest())


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--program", type=Path, default=PROGRAM)
    print(json.dumps(run(parser.parse_args()), sort_keys=True))
