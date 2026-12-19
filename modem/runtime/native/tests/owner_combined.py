"""Independent check against a complete external, synthetic MM publisher.

The exact A fixture and daemon revisions must be provided. No hardware
or host bus is used. This is separate from tests/authority_provider.py.
"""
import argparse
import contextlib
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time

from ofono_owner import AUTHORITY, PROGRAM, owner_args
from ofono_bridge import (ERR, NUMBER, bridge, names, properties, refused, sent_events, take, wait)
from private_fixture import CALL, MM, MROOT, MSG, OF, SMS, VOICE
from reference import DAEMON, RELATIVE
from runner import SYSROOT, command


COMBINE_SHA256 = "4eacdc220a2a9df6dd77ad0fc601fbaac2098247a263a648616d1c6ad0f6573c"
SYNTHETIC = "org.a22x.Synthetic"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


@contextlib.contextmanager
def publish(f, args, profile, *, uncertain=False):
    if profile is None:
        with bridge(f, args) as adapter:
            yield adapter
        return
    profile.check(profile.prepare, "PREPARED")
    with bridge(f, profile.service) as adapter:
        yield adapter
    wait(lambda: not f.bus.name_has_owner(OF))
    if uncertain:
        profile.blocked()
    else:
        profile.blocked(retire=None)
        profile.check(profile.retire, "RETIRED")


def check(f, program, checker=None, profile=None):
    name = str(f.bus.get_name_owner(MM))
    args = owner_args(f, program)
    def synthetic(verb, sig="", *args):
        return f.mm(MROOT, SYNTHETIC, verb, sig, *args)
    def snapshot():
        version, lines, children = f.call(name, MROOT, AUTHORITY, "GetSnapshot")
        assert version == 1
        return lines, children
    def extras():
        return [list(map(int, row)) for row in synthetic("ExtraStats")]
    def incoming():
        return [(p, str(data[0])) for p, _, event, _, data in take(f) if event == "IncomingMessage"]
    def step(path, state):
        synthetic("Step", "os", path, state)

    observations = []
    def observe(voice=0, ussd=0):
        if checker is None:
            return
        before = f.counters() + extras()
        cli = command(checker) + args[-8:-2] + ["--observe"]
        run = subprocess.run(cli, env=f.environment, capture_output=True, timeout=10,
                             check=True, text=True)
        assert not run.stderr and before == f.counters() + extras()
        row = json.loads(run.stdout)
        assert row["result"] == "OBSERVED" and row["read_only"] and not row["published"]
        assert row["ofono_present"] == f.bus.name_has_owner(OF)
        assert row["slot_mask"] == 3 and row["voice_work_mask"] == voice
        assert row["ussd_work_mask"] == ussd
        assert not row["sms_work_mask"] and not row["uncertain_mask"]
        observations.append(row)

    timing = []
    observe()
    with publish(f, args, profile):
        observe()
        radios = names(f)
        assert set(radios) == {1, 2}
        for slot, radio in sorted(radios.items()):
            other = radios[3-slot]
            modem = f.paths[slot-1]
            assert snapshot()[0][modem][1] == slot
            for behavior in ("ok", "reject"):
                synthetic("Behavior", "s", behavior)
                take(f)
                start = time.monotonic()
                path = f.of(radio, "MessageManager", "SendMessage", "ss", NUMBER, "synthetic")
                assert properties(f, path, "Message")["State"] == "pending"
                assert not f.of(other, "MessageManager", "GetMessages")
                wait(lambda: not f.of(radio, "MessageManager", "GetMessages"))
                timing.append(round(time.monotonic() - start, 3))
                assert timing[-1] >= .15
                sent_events(f, radio, path, "sent" if behavior == "ok" else "failed")
                draft = f.mm(modem, MSG, "List")[-1]
                assert f.get(draft, SMS, "State") == (5 if behavior == "ok" else 0)
                assert f.get(draft, SMS, "DeliveryState") == 0x100

            dial = f.of(radio, "VoiceCallManager", "Dial", "ss", NUMBER, "default")
            assert properties(f, dial, "VoiceCall")["State"] == "dialing"
            observe(voice=slot)
            refused(f, ERR + "NotAvailable", dial, "VoiceCall", "Answer")
            assert not f.of(other, "VoiceCallManager", "GetCalls")
            f.of(dial, "VoiceCall", "Hangup")
            assert not f.of(radio, "VoiceCallManager", "GetCalls")
            ring = synthetic("Incoming", "ys", slot, "call")
            call = wait(lambda: f.of(radio, "VoiceCallManager", "GetCalls"))[0][0]
            assert properties(f, call, "VoiceCall")["State"] == "incoming"
            f.of(call, "VoiceCall", "Answer")
            refused(f, ERR + "InProgress", call, "VoiceCall", "Answer")
            step(ring, "active")
            wait(lambda: properties(f, call, "VoiceCall")["State"] == "active")
            observe(voice=slot)
            f.of(radio, "VoiceCallManager", "HangupAll")
            assert f.get(ring, CALL, "State") == 7

            take(f)
            unbound = synthetic("Incoming", "ys", slot, "history")
            assert unbound not in snapshot()[1]
            ready = synthetic("Incoming", "ys", slot, "sms")
            assert ready in snapshot()[1]
            assert wait(incoming) == [(radio, "Fixture")]
            partial = synthetic("Incoming", "ys", slot, "sms-pending")
            assert f.get(partial, SMS, "State") == 2 and not incoming()
            step(partial, "received")
            assert wait(incoming) == [(radio, "Fixture")]
            assert not incoming()

            sup = "SupplementaryServices"
            refused(f, ERR + "Failed", radio, sup, "Initiate", "s", "*101#")
            assert properties(f, radio, sup)["State"] == "idle"
            synthetic("Behavior", "s", "ok")
            for end in ("Respond", "Cancel"):
                assert f.of(radio, sup, "Initiate", "s", "*101#") == ("USSD", "Menu")
                assert snapshot()[0][modem][3] & 8
                assert properties(f, radio, sup)["State"] == "user-response"
                observe(ussd=slot)
                refused(f, ERR + "NotActive", other, sup, "Respond", "s", "1")
                if end == "Respond":
                    assert f.of(radio, sup, end, "s", "1") == "Done"
                else:
                    f.of(radio, sup, end)
                assert properties(f, radio, sup)["State"] == "idle"
                assert not snapshot()[0][modem][3] & 8

        assert f.counters() == [[2, 2], [1, 1], [1, 1]], f.counters()
        assert extras() == [[1, 1], [2, 2], [3, 3], [1, 1], [1, 1]], extras()
    wait(lambda: not f.bus.name_has_owner(OF))
    assert f.bus.get_name_owner(MM) == name
    before = f.counters() + extras()
    with publish(f, args, profile):
        for radio in names(f).values():
            assert not f.of(radio, "VoiceCallManager", "GetCalls")
            assert not f.of(radio, "MessageManager", "GetMessages")
        assert not incoming()
    assert before == f.counters() + extras()
    return dict(sms_attempts_smsc_dials=f.counters(), answer_hangup_initiate_respond_cancel=extras(),
                unbound_history_projected=0, new_incoming=4, duplicate_answers=0, restart_resubmissions=0,
                resolution_seconds=timing, passive_checks=len(observations),
                checker=digest(checker) if checker else None)


def main(exercise=check):
    if not __debug__:
        raise SystemExit("test assertions are required")
    parser = argparse.ArgumentParser()
    parser.add_argument("--clients", type=Path, required=True)
    parser.add_argument("--daemon-sha256", required=True)
    parser.add_argument("--fixture-sha256", required=True)
    parser.add_argument("--program", type=Path, default=PROGRAM)
    parser.add_argument("--checker", type=Path)
    parser.add_argument("--supervised", action="store_true")
    args = parser.parse_args()
    base = args.clients.resolve(strict=True)
    files = {base / "combine.py": COMBINE_SHA256, base / "fixture.py": args.fixture_sha256,
             base.parents[1] / "src" / RELATIVE / DAEMON: args.daemon_sha256}
    assert all(digest(path) == expected for path, expected in files.items())
    sys.path.insert(0, str(base))
    from combine import run
    with run() as f:
        if args.supervised:
            from owner_service import Profile, manager

            class CombinedProfile(Profile):
                def activity(self):
                    extra = self.f.mm(MROOT, SYNTHETIC, "ExtraStats")
                    return self.f.counters() + [list(map(int, row)) for row in extra]

            opts = owner_args(f, args.program)
            profile = CombinedProfile(f, opts)
            profile.init()
            with manager(f, int(opts[-3])):
                results = exercise(f, args.program, args.checker, profile)
            results.update(service=True, refusals=profile.denied,
                           restart_guard=profile.active.exists())
        else:
            results = exercise(f, args.program, args.checker)
    assert all(digest(path) == expected for path, expected in files.items())
    print(json.dumps(dict(result="OFFLINE_PASS", bus="private", physical="NOT_RUN", qemu=bool(SYSROOT),
                          inputs={path.name: sha for path, sha in files.items()},
                          program=digest(args.program), results=results), sort_keys=True))


if __name__ == "__main__":
    main()
