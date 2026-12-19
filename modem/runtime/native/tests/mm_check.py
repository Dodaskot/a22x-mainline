"""Read-only preflight. Compare owner identity and command counters before/after."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess

from ofono_owner import (PROGRAM, arguments, bridge, bridge_ussd, common, control, names, original,
                         pair, plan, properties, reference, wait)
from private_fixture import MM, OF
from runner import SYSROOT, command, executable


CHECKER = executable("a22x-mm-check")


def identity(f):
    return tuple(str(f.bus.get_name_owner(name)) if f.bus.name_has_owner(name) else None
                 for name in (MM, OF))


def run(options):
    observed, rejected = [], []

    def inspect(f, args, *, error=None, **expected):
        before = identity(f)
        writes = bridge_ussd.actions(f)
        queries = control(f, "Reads")
        result = subprocess.run(args, capture_output=True, timeout=10, text=True, env=f.environment)
        assert before == identity(f) and writes == bridge_ussd.actions(f)
        after = control(f, "Reads")
        assert after.get("Invoke") == queries.get("Invoke")
        if error is not None:
            assert result.returncode and not result.stdout and result.stderr.strip() == "Error: " + error, result
            rejected.append(error)
            return
        # A concurrent owner may inspect its own delayed signals here.
        # Count only the new one-shot connection, not unrelated reads.
        peer_reads = [after[k] for k in after if k.startswith("Reader") and k not in queries]
        assert peer_reads == [2], peer_reads
        assert not result.returncode and not result.stderr, result
        data = json.loads(result.stdout)
        known = dict(contract=1, result="OBSERVED", read_only=True, published=False,
                     slot_mask=3, voice_mask=3, release_mask=3, ussd_mask=3, sms_mask=3,
                     voice_work_mask=0, ussd_work_mask=0, sms_work_mask=0, uncertain_mask=0,
                     unbound_calls=0, pending_children=0, ofono_present=bool(before[1]), activatable=False)
        known.update(expected)
        assert set(data) == set(known) | {"rss_kib", "pss_kib", "elapsed_us", "process_cpu_ns"}
        assert all(data[k] == v for k, v in known.items()), (data, known)
        assert data["process_cpu_ns"] > 0 and data["elapsed_us"] > 0
        if not SYSROOT:
            assert data["rss_kib"] >= data["pss_kib"] > 0
        observed.append(data)

    def cli(args):
        return command(options.checker) + args[-8:-2] + ["--observe"]

    with pair(options, legacy=True) as (f, proc, args):
        probe = cli(args)
        inspect(f, probe)
        with original(f):
            inspect(f, probe)
        with bridge(f, args):
            inspect(f, probe)
            radios = names(f)
            call = control(f, "Incoming", "ys", 2, "call")
            ring = wait(lambda: f.of(radios[2], "VoiceCallManager", "GetCalls"))[0][0]
            inspect(f, probe, voice_work_mask=2)
            f.of(ring, "VoiceCall", "Answer")
            inspect(f, probe, voice_work_mask=2, pending_children=1)
            control(f, "Step", "os", call, "active")
            wait(lambda: properties(f, ring, "VoiceCall")["State"] == "active")
            inspect(f, probe, voice_work_mask=2, pending_children=1)
            f.of(ring, "VoiceCall", "Hangup")
            inspect(f, probe)
            bridge_ussd.event(f, 2, "network-request")
            inspect(f, probe, ussd_work_mask=2)
            f.of(radios[2], "SupplementaryServices", "Cancel")
            f.of(radios[1], "MessageManager", "SendMessage", "ss", common.NUMBER, "synthetic")
            common.submitted(f, 1, 1)
            inspect(f, probe, sms_work_mask=1, pending_children=1)
            common.resolve(f, "timeout")
            inspect(f, probe, uncertain_mask=1)
        plan(f, "primary-pin")
        inspect(f, probe, slot_mask=1, voice_mask=1, sms_mask=1, ussd_mask=1, release_mask=1,
                uncertain_mask=1)
        plan(f, "unlocked")
        inspect(f, probe[:-1], error="Usage")
        inspect(f, probe + ["extra"], error="Usage")
        inspect(f, probe[:-2] + [str(proc.pid + 1), "--observe"], error="Owner")
        for reason in ("bad-slot", "bad-card", "bad-flag", "wrong-version", "zero-generation"):
            plan(f, reason)
            inspect(f, probe, error="Shape")
        plan(f, "during-check")
        inspect(f, probe, error="Stale")
        plan(f, "bad-uid")
        inspect(f, probe, error="Read")
    for named in (MM, OF):
        with pair(options, activation=named) as (f, _, args):
            inspect(f, cli(args), activatable=True)
    with common.pair(common.Recipe(reference="release-ack")) as (f, _, _):
        from ofono_owner import owner_args
        inspect(f, cli(owner_args(f)), error="Read")
    return dict(observed=len(observed), refused=len(rejected), observation=observed[0],
                commands=0, acquired_names=0, physical="NOT_RUN")


def main():
    if not __debug__:
        raise SystemExit("test assertions are required")
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--checker", type=Path, default=CHECKER)
    parser.add_argument("--program", type=Path, default=PROGRAM)
    args = parser.parse_args()
    source = reference(args)
    data = args.checker.read_bytes()
    for word in (b"Invoke", b"GetManagedObjects", b"GetAll", b"RequestName", b"CreateCall", b"SendMessage",
                 b"dbus_bus_request_name", b"org.a22x.Telephony1", b"org.a22x.Replay1", b"/sys/kernel/debug"):
        assert word not in data, word
    assert b"org.a22x.ModemAuthority1" in data and b"GetSnapshot" in data
    print(json.dumps(dict(result="OFFLINE_PASS", bus="private", qemu=bool(SYSROOT),
                          source=source.evidence(), checker=hashlib.sha256(data).hexdigest(),
                          results=run(args)), sort_keys=True))


if __name__ == "__main__":
    main()
