"""Black-box, offline-only exact-target voice profile. No real modem or media."""
import argparse
import contextlib
import hashlib
import json
from pathlib import Path
import sys

from ofono_owner import (ERR, FDO, PROGRAM, SYSROOT, arguments, bridge, control, fixture,
                         launch, names, owner_args, plan, reference, refused, stats, stop, wait)


PROVIDER = Path(__file__).with_name("owner_voice_provider.py")
VOICE = "VoiceCallManager"
TONES, HOLD, RELEASE = "SendTones", "HoldAndAnswer", "ReleaseAndAnswer"
METHODS = TONES, HOLD, RELEASE
TOTAL = []


@contextlib.contextmanager
def pair(options, profile="supported"):
    with fixture(start=False) as f:
        args = [sys.executable, "-B", PROVIDER, "--private-socket", str(f.socket),
                "--profile", profile, "--daemon-sha256", options.daemon_sha256]
        args += ["--commit", options.commit] if options.commit else ["--tree", options.tree]
        proc, ready = launch(args, f.environment)
        try:
            assert ready == "READY"
            params = owner_args(f, options.program)
            assert int(params[-3]) == proc.pid
            with bridge(f, params) as owner:
                radios = names(f)
                assert set(radios) == {1, 2}
                assert not reads(f, "VoiceOperations") and not reads(f, "Invoke")
                yield f, radios
                assert owner.poll() is None
                assert not stats(f).get("disallowed") and not stats(f).get("unsupported")
                assert proc.poll() is None
        finally:
            stop(proc)


def reads(f, field):
    return int(control(f, "Reads").get(field, 0))


def states(f, radio):
    return sorted(str(p["State"]) for _, p in f.of(radio, VOICE, "GetCalls"))


def active(f, radios, slot):
    path = control(f, "Incoming", "ys", slot, "call")
    control(f, "Step", "os", path, "active")
    wait(lambda: states(f, radios[slot]) == ["active"])
    return path


def waiting(f, radios, slot):
    path = control(f, "Incoming", "ys", slot, "waiting")
    wait(lambda: "waiting" in states(f, radios[slot]))
    return path


def request(f, radio, method, result=None, *, text="123aB#*d", invoke=0, transport=0):
    before = reads(f, "VoiceOperations"), reads(f, "Invoke"), stats(f).get("transport", 0)
    args = [radio, VOICE, method]
    if method == TONES:
        args.extend(["s", text])
    if result:
        refused(f, ERR + result, *args)
    else:
        assert invoke == transport == 1
        assert f.of(*args) is None
    after = reads(f, "VoiceOperations"), reads(f, "Invoke"), stats(f).get("transport", 0)
    delta = tuple(new - old for new, old in zip(after, before, strict=True))
    assert delta == (1, invoke, transport), (method, result, delta)
    TOTAL.append((method, result or "ok", invoke, transport))


def accepted(options, slot):
    for method, bit, member in ((HOLD, "hold-only", "HoldAndAccept"),
                                (RELEASE, "release-only", "HangupAndAccept")):
        with pair(options) as (f, radios):
            radio = radios[slot]
            # Terminated objects must not affect live call selection.
            old = active(f, radios, slot)
            control(f, "Step", "os", old, "ended")
            wait(lambda: not states(f, radio))
            first = active(f, radios, slot)
            plan(f, "tone-only")
            request(f, radio, TONES, invoke=1, transport=1)
            request(f, radio, TONES, text="d" * 4096, invoke=1, transport=1)
            assert stats(f)["tones" + str(slot)] == 4104 and stats(f)["SendDtmf"] == 2
            plan(f, "denied")
            request(f, radio, TONES, "NotImplemented")
            plan(f, "tone-only")
            request(f, radios[3 - slot], TONES, "NotAvailable")
            for text in ("", "5" * 4097, "+", "é", "1w2", "Ａ"):
                request(f, radio, TONES, "InvalidFormat", text=text)
            other = waiting(f, radios, slot)
            request(f, radio, TONES, "NotAvailable")
            request(f, radio, method, "NotImplemented")
            plan(f, bit)
            request(f, radio, TONES, "NotImplemented")
            request(f, radio, RELEASE if method == HOLD else HOLD, "NotImplemented")
            request(f, radio, method, invoke=1, transport=1)
            request(f, radio, method, "InProgress")
            assert states(f, radio) == ["active", "waiting"]
            assert stats(f)[member] == stats(f)[f"{member}Sim{slot}"] == 1
            # The acknowledgement is not proof of a state transition.
            control(f, "Step", "os", first, "ended")
            control(f, "Step", "os", other, "active")
            wait(lambda: states(f, radio) == ["active"])
            assert reads(f, "Invoke") == stats(f)["transport"] == 3


def unavailable(options):
    for profile in ("none", "version", "flags", "split", "wide", "trailing"):
        with pair(options, profile) as (f, radios):
            active(f, radios, 2)
            request(f, radios[2], TONES, "NotImplemented")
            waiting(f, radios, 2)
            for method in (HOLD, RELEASE):
                request(f, radios[2], method, "NotImplemented")


def topology(options):
    # Call.State can arrive before the operation receipt. A stale public
    # marker for the old request must not suppress a later, distinct one,
    # and a new voice command must never clear the old submission guard.
    with pair(options) as (f, radios):
        plan(f, "pending")
        active(f, radios, 2)
        request(f, radios[2], TONES, "InProgress")
        plan(f, "")
        request(f, radios[2], TONES, invoke=1, transport=1)
        plan(f, "pending")
        request(f, radios[2], TONES, "InProgress")
        assert reads(f, "Invoke") == 1
    with pair(options) as (f, radios):
        for method in METHODS:
            request(f, radios[2], method, "NotAvailable")
        active(f, radios, 2)
        request(f, radios[2], HOLD, "NotAvailable")
        plan(f, "pending")
        request(f, radios[2], TONES, "InProgress")
        plan(f, "")
        waiting(f, radios, 1)
        for method in METHODS:
            request(f, radios[2], method, "NotAvailable")
    for mode in ("multiparty", "outgoing-waiting", "late-child"):
        with pair(options) as (f, radios):
            active(f, radios, 2)
            waiting(f, radios, 2)
            plan(f, mode)
            for method in (HOLD, RELEASE):
                request(f, radios[2], method, "NotAvailable")
    for kind in ("held", "extra", "three", "dual-pending"):
        with pair(options) as (f, radios):
            active(f, radios, 2)
            if kind in ("three", "dual-pending"):
                waiting(f, radios, 2)
            if kind == "dual-pending":
                plan(f, kind)
            else:
                control(f, "Incoming", "ys", 2, "extra" if kind == "three" else kind)
                wait(lambda: len(states(f, radios[2])) == (3 if kind == "three" else 2))
            for method in (HOLD, RELEASE):
                request(f, radios[2], method, "InProgress" if kind == "dual-pending" else "NotAvailable")


def single_control(options):
    # A draft is visible to MM but has no corresponding oFono call.
    # A single-target action must not become an implicit paired action.
    checked = 0
    for slot in (1, 2):
        for lane in (slot, 3 - slot):
            for method in ("Answer", "Hangup"):
                with pair(options) as (f, radios):
                    active_path = control(f, "Incoming", "ys", slot, "call")
                    wait(lambda: states(f, radios[slot]) == ["incoming"])
                    (path, _), = f.of(radios[slot], VOICE, "GetCalls")
                    draft = control(f, "Incoming", "ys", lane, "draft")
                    assert states(f, radios[slot]) == ["incoming"]
                    assert not states(f, radios[3 - slot])
                    before = reads(f, "Invoke")
                    refused(f, ERR + "NotImplemented", path, "VoiceCall", method)
                    assert reads(f, "Invoke") == before
                    control(f, "Step", "os", draft, "ended")
                    control(f, "Step", "os", active_path, "active")
                    wait(lambda: states(f, radios[slot]) == ["active"])
                    request(f, radios[slot], TONES, invoke=1, transport=1)
                    checked += 1
    return checked


def uncertainty(options):
    for method in METHODS:
        for mode, error, count in (("reject", "InProgress", 0), ("timeout", "Timedout", 1),
                                   ("unacknowledged", "Failed", 1), ("invalid-ack", "NotAvailable", 1)):
            with pair(options) as (f, radios):
                active(f, radios, 2)
                if method != TONES:
                    waiting(f, radios, 2)
                plan(f, mode)
                request(f, radios[2], method, error, invoke=1, transport=count)
                request(f, radios[2], method, "InProgress")
                assert reads(f, "Invoke") == 1
        for mode in ("before-invoke", "replace-after"):
            with pair(options) as (f, old):
                active(f, old, 2)
                if method != TONES:
                    waiting(f, old, 2)
                plan(f, mode)
                request(f, old[2], method, "NotAvailable", invoke=1, transport=int(mode == "replace-after"))
                wait(lambda: names(f).get(2, old[2]) != old[2])
                refused(f, FDO + "UnknownObject", old[2], VOICE, "GetCalls")
                assert not states(f, names(f)[2]) and names(f)[1] == old[1]
                assert reads(f, "Invoke") == 1
    for method in (HOLD, RELEASE):
        with pair(options) as (f, radios):
            active(f, radios, 2)
            waiting(f, radios, 2)
            plan(f, "waiting-replaced")
            request(f, radios[2], method, "NotAvailable", invoke=1)
            assert stats(f)["replacement"] == 1 and not stats(f).get("transport")
            assert reads(f, "Invoke") == 1


def run(options):
    reference(options)
    for slot in (1, 2):
        accepted(options, slot)
    unavailable(options)
    topology(options)
    uncertainty(options)
    drafts = single_control(options)
    return dict(result="OFFLINE_PASS", physical="NOT_RUN", native_mm_extension="NOT_RUN",
                draft_cases=drafts,
                bus="private dbus-daemon", provider="synthetic profile + SHA-bound D18 handlers",
                qemu=bool(SYSROOT), program=hashlib.sha256(options.program.read_bytes()).hexdigest(),
                daemon=options.daemon_sha256, attempts=len(TOTAL), outcomes={
                    method: dict(accepted=sum(row[1] == "ok" for row in TOTAL if row[0] == method),
                                 refused=sum(row[1] != "ok" for row in TOTAL if row[0] == method),
                                 invokes=sum(row[2] for row in TOTAL if row[0] == method),
                                 transport=sum(row[3] for row in TOTAL if row[0] == method))
                    for method in METHODS})


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--program", type=Path, default=PROGRAM)
    print(json.dumps(run(parser.parse_args()), sort_keys=True))
