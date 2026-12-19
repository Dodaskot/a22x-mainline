"""Brief org.ofono publication over the exact target MM, without any Invoke."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import time

from ofono_owner import (ARCHIVE_SHA256, FDO, NUMBER, OFONO_VOICE_ACK_SHA, arguments, bridge,
                         bridge_ussd, clients, common, control, names, original, pair, plan,
                         properties, reference, refused, wait)
from owner_service import manager, owner
from private_fixture import MM, OF
from runner import SYSROOT, executable


def verify(options):
    data = options.program.read_bytes()
    for word in (b"Invoke", b"--service", b"--prepare", b"active.v1", b"prepared.v1", b"StartUnit",
                 b"StopUnit", b"/sys/kernel/debug", b"/dev/tty", b"org.a22x.Telephony1",
                 b"org.a22x.Replay1", b"ProviderFixture"):
        assert word not in data, word
    for word in (b"GetSnapshot", b"org.a22x.ModemAuthority1", b"RequestName", b"GetUnit",
                 b"MainPID", b"ActiveState", b"GetModems"):
        assert word in data, word
    return hashlib.sha256(data).hexdigest()


def exercise(f, args, scripts):
    before = f.bus.get_name_owner(MM)
    duration = 4
    with bridge(f, args + ["--publish-seconds", str(duration)]) as proc:
        start = time.monotonic()
        adapter = owner(f)
        radios = names(f)
        assert set(radios) == {1, 2}
        listing = common.client(f, scripts, "list-modems")
        for path in radios.values():
            assert path in listing
            fields = properties(f, path, "Modem")
            for interface in ("VoiceCallManager", "MessageManager", "SupplementaryServices"):
                assert OF + "." + interface in fields["Interfaces"]
            assert properties(f, path, "SimManager")["Present"]
            assert properties(f, path, "NetworkRegistration")["Technology"] == "lte"
            for call in (("VoiceCallManager", "Dial", "ss", NUMBER, "default"),
                         ("MessageManager", "SendMessage", "ss", NUMBER, "synthetic"),
                         ("SupplementaryServices", "Initiate", "s", "*123#"),
                         ("MessageManager", "GetMessages"), ("VoiceCallManager", "GetCalls")):
                refused(f, FDO + "AccessDenied", path, *call)
        assert proc.wait(timeout=duration + 5) == 0
        elapsed = time.monotonic() - start
        assert proc.stdout.read() == "RELEASED\n"
        assert duration - .25 <= elapsed < duration + 2
    wait(lambda: not owner(f))
    assert f.bus.get_name_owner(MM) == before
    return adapter, elapsed


def run(options, scripts):
    refusals = 0

    def reject(f, cli, expected):
        nonlocal refusals
        prior = owner(f)
        result = subprocess.run(cli, env=f.environment, capture_output=True, timeout=8, text=True)
        assert result.returncode and not result.stdout and result.stderr.strip() == "Error: " + expected, result
        assert owner(f) == prior and not bridge_ussd.actions(f)
        refusals += 1

    with pair(options, legacy=True) as (f, mm, args), manager(f, mm.pid):
        peer = f.bus.get_name_owner(MM)
        adapters = set()
        cli = args + ["--publish-seconds", "1"]
        with original(f):
            adapters.add(owner(f))
            assert set(names(f)) == {1, 2}
            reject(f, cli, "Conflict")
        wait(lambda: not owner(f))
        for value in ("0", "61", "01", "-1"):
            reject(f, cli[:-1] + [value], "Usage")
        reject(f, args, "Usage")
        # The trial now pins identity inside its name-conflict gate.
        reject(f, cli[:-5] + [str(mm.pid + 1)] + cli[-4:], "Conflict")
        plan(f, "during-check")
        reject(f, cli, "Stale")
        adapter, elapsed = exercise(f, args, scripts)
        adapters.add(adapter)
        with original(f):
            adapters.add(owner(f))
            assert set(names(f)) == {1, 2}
        wait(lambda: not owner(f))
        assert f.bus.get_name_owner(MM) == peer
        assert len(adapters) == 3 and not bridge_ussd.actions(f)
        assert not control(f, "Reads").get("Invoke")
        assert not (f.socket.parent / "run").exists() and not (f.socket.parent / "var").exists()
    for activatable in (MM, OF):
        with pair(options, activation=activatable) as (f, mm, args), manager(f, mm.pid):
            reject(f, args + ["--publish-seconds", "1"], "Conflict")
    with pair(options) as (f, mm, args), manager(f, mm.pid):
        with bridge(f, args[:-1] + [str(int(args[-1]) + 1), "--publish-seconds", "5"]) as proc:
            refused(f, FDO + "AccessDenied", "/", "Manager", "GetModems")
            assert not control(f, "Reads").get("Invoke")
            mm.terminate()
            mm.wait(timeout=5)
            assert proc.wait(timeout=5) != 0
        assert not owner(f)
    return dict(seconds=round(elapsed, 4), mm_connections=1, same_mm=True, adapters=3,
                acquisition_refusals=refusals, denied_requests=11, commands=0, invoke=0,
                rollback="python", wrong_uid_denied=True, owner_loss="released")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test assertions are required")
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("archive", type=Path)
    parser.add_argument("--program", type=Path, default=executable("a22x-ofono-trial"))
    options = parser.parse_args()
    source = reference(options)
    sha = verify(options)
    result = run(options, clients(options.archive))
    assert sha == verify(options)
    print(json.dumps(dict(result="OFFLINE_PASS", bus="private", manager="synthetic", physical="NOT_RUN",
                          qemu=bool(SYSROOT), authority=source.evidence(), upstream=ARCHIVE_SHA256,
                          python=OFONO_VOICE_ACK_SHA, program=sha, results=result), sort_keys=True))
