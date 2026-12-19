"""One private MM implementation, matched commands and observation windows."""
import argparse
import contextlib
import hashlib
import json
from pathlib import Path
import platform
import time

from external_ofono import OFONO_FILE, OFONO_VOICE_ACK_SHA
from measure_bridge import measure
from measure_bus import REPEATS, ROUNDS, WARMUP, medians
from ofono_bridge import Recipe
from ofono_owner import PROGRAM, arguments, pair, reference
from reference import Source
from runner import SYSROOT


def main():
    if SYSROOT or not __debug__:
        raise SystemExit("use native Python without -O")
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--program", type=Path, default=PROGRAM)
    parser.add_argument("--supervised", action="store_true")
    parser.add_argument("--masked", action="store_true")
    args = parser.parse_args()
    provider = reference(args)
    candidate = hashlib.sha256(args.program.read_bytes()).hexdigest()
    script = Source("release-ack", git_snapshot=True).read(OFONO_FILE, OFONO_VOICE_ACK_SHA)
    recipe = Recipe(args.program, "release-ack")

    def sample(variant):
        rust = variant != "python_adapter"
        preparation = {}

        @contextlib.contextmanager
        def start(_):
            if variant == "rust_masked":
                from owner_service_masked import pair as strict_pair, prepared
                from owner_service import manager
                with strict_pair(args) as (f, process, _, profile), manager(f, process.pid, activation="masked"):
                    begin = time.monotonic_ns()
                    prepared(profile)
                    preparation["operator_preparation_wall_ms"] = (time.monotonic_ns() - begin) / 1e6
                    yield f, process, profile.service
                    profile.check(profile.retire, "RETIRED")
                return
            with pair(args, legacy=not rust) as (f, process, cli):
                if variant != "rust_supervised":
                    yield f, process, cli
                    return
                from owner_service import Profile, manager
                profile = Profile(f, cli)
                profile.init()
                with manager(f, process.pid):
                    begin = time.monotonic_ns()
                    profile.check(profile.prepare, "PREPARED")
                    preparation["operator_preparation_wall_ms"] = (time.monotonic_ns() - begin) / 1e6
                    yield f, process, profile.service
                    profile.check(profile.retire, "RETIRED")

        result = measure(rust, script, recipe, True, pair_factory=start,
                         metadata=("GetSnapshot", "Invoke", "EmergencyNumbers"))
        assert result["metadata"]["Invoke"] == (18 if rust else 0)
        return {**result, **preparation}

    samples = {"rust_owner": [], "python_adapter": []}
    if args.supervised:
        samples["rust_supervised"] = []
    if args.masked:
        samples["rust_masked"] = []
    for iteration in range(REPEATS):
        for key in list(samples)[::1 if iteration % 2 == 0 else -1]:
            samples[key].append(sample(key))
    assert hashlib.sha256(args.program.read_bytes()).hexdigest() == candidate
    print(json.dumps(dict(profile="same D18 discovery, voice, SMS and USSD",
                          architecture=platform.machine(), python=platform.python_version(),
                          repeats=REPEATS, queries=13 * ROUNDS, warmup_queries=13 * WARMUP,
                          slots=2, transport_commands=14, mm_methods=18, program_sha256=candidate,
                          python_ofono_sha256=OFONO_VOICE_ACK_SHA, source=provider.evidence(),
                          medians={k: medians(v) for k, v in samples.items()}, raw=samples,
                          bus="private", physical="NOT_RUN", hardware_wakeups="NOT_RUN",
                          battery="NOT_RUN"), indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
