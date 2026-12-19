"""Replay generated inputs against the SHA-bound D18 methods and Rust binary."""
import argparse
from collections import Counter
import hashlib
import itertools
import json
from pathlib import Path
import random
import subprocess

from reference import options, oracle, replay, selection
from runner import command, executable

BINARY = executable("a22x-replay")
SECOND = 1_000_000_000


def frame(**changes):
    # D18 REG2 layout, synthetic driver clock. No subscriber data.
    row = dict(version=2, run_ns=58, channel=195, boundary=9, card_event=9,
               cs_event=16, ps_event=19, epoch=5, events=19, status="READY",
               cs=6, ps=6, cs_act=33, ps_act=33)
    row.update(changes)
    return (" ".join(f"{key}={value}" for key, value in row.items()) + "\n").encode()


def cases():
    packet = frame()
    circuit = frame(ps=1, cs_act=3, ps_act=1)
    yield [(0, circuit), (20*SECOND - 1, circuit), (20*SECOND, circuit),
           (21*SECOND, frame(events=20, ps_event=20, cs_act=3))]
    for n in range(len(packet)-1):
        yield [(0, packet[:n]+b"\n")]
    for n in range(len(packet)-1):
        for byte in (0x00, 0x20, 0x30, 0x39, 0x7f, 0x80, 0xff):
            yield [(0, packet[:n]+bytes([byte])+packet[n+1:])]
    for key in ("run_ns", "boundary", "card_event", "cs_event", "ps_event", "epoch",
                "events", "cs", "ps", "cs_act", "ps_act", "status"):
        for bad in ("0", "00", "-0", " 1", "1 ", "1\t", "7.0", "1e2", "+2", "02", "",
                    "-1", "-2", "255", "256", "999", "1000", 2**64-2, 2**64-1, 2**64,
                    "1"*32, "A"*24, "UNKNOWN", "LOCKED", "LOCK_SC", "ERROR"):
            yield [(0, frame(**{key: bad}))]
    for cs, ps, cs_act, ps_act in itertools.product((0, 1, 2, 6, 8, 255), repeat=4):
        row = frame(cs=cs, ps=ps, cs_act=cs_act, ps_act=ps_act)
        yield [(0, row), (20*SECOND, row)]
    for status in ("NO_REPORT", "UNKNOWN", "READY", "CARD_ERROR", "PIN_REQUIRED",
                   "PUK_REQUIRED", "LOCKED", "CARD_NOT_PRESENT", "CARD_BLOCKED"):
        for card in (0, 9, 10):
            yield [(0, frame(status=status, card_event=card, cs_event=0, ps_event=0,
                             cs=-1, ps=-1, cs_act=-1, ps_act=-1))]
    rng = random.Random(16609)
    for _ in range(5000):
        events = rng.randint(18, 30)
        boundary = rng.choice([9, 20, 21, 22])
        card = rng.choice([boundary, 17, 20, 22])
        cs = rng.choice([0, 16, 20, 22, 23])
        ps = rng.choice([0, 19, 20, 22, 23, 24])
        row = frame(events=events, boundary=boundary, epoch=rng.choice([5, 6, 7]),
                    card_event=card, cs_event=cs, ps_event=ps, cs=6 if cs else -1,
                    cs_act=33 if cs else -1, ps=6 if ps else -1, ps_act=33 if ps else -1)
        yield [(0, packet), (1, row)]
    for i in range(15, 23):
        for j in range(15, 23):
            for domain in ("cs", "ps"):
                row = frame(events=23, cs_event=i, ps_event=j, **{domain: 2})
                yield [(0, packet), (1, row)]


def stream(vectors):
    for case in vectors:
        yield b"reset\n"
        for timestamp, row in case:
            yield str(timestamp).encode()+b" "+row


def run(rows, binary=BINARY):
    return subprocess.run(command(binary), input=b"".join(rows), check=True, stdout=subprocess.PIPE,
                          timeout=20).stdout.splitlines(keepends=True)


def transitions():
    for codes in itertools.product((1,2,6), repeat=5):
        for packet in (0,1,2,6):
            yield [(time*SECOND, frame(events=event+1, cs_event=event, ps_event=event+1,
                    cs=code, ps=packet if time == 19 else 1, cs_act=3, ps_act=1))
                   for time,code,event in zip((0,19,20,39,40), codes, (16,20,22,24,26))]


def main():
    parser = options(argparse.ArgumentParser())
    parser.add_argument("binary", nargs="?", type=Path, default=BINARY)
    args = parser.parse_args()
    selected = selection(args)
    source = oracle(selected)
    digest = hashlib.sha256(args.binary.read_bytes()).hexdigest()
    rows = list(stream(cases()))
    expected = list(replay(rows, *source))
    actual = run(rows,args.binary)
    if actual != expected:
        diffs = [(i, a, b) for i, (a, b) in enumerate(itertools.zip_longest(expected, actual)) if a != b]
        raise AssertionError(f"{len(diffs)} mismatches: {diffs[:5]}")
    # Deliberate stricter rule. Observing service loss must break the 20 s CS window.
    def cs(event, code):
        return frame(events=event+1, cs_event=event, ps_event=event+1,
                     cs=code, ps=1, cs_act=3, ps_act=1)
    gap = list(stream([[(0, cs(16, 6)), (19*SECOND, cs(20, 1)),
                        (20*SECOND, cs(22, 6)), (40*SECOND, cs(22, 6))]]))
    before = b"".join(replay(gap, *source)).decode().splitlines()
    after = b"".join(run(gap,args.binary)).decode().splitlines()
    legacy = ["wait", "wait", "cs", "cs"]
    target = ["wait", "wait", "wait", "cs"]
    if before != (legacy if selected.name=="baseline" else target) or after != target:
        raise AssertionError((before, after))
    added = list(stream(transitions()))
    transition_rust = run(added,args.binary)
    transition_python = list(replay(added,*source))
    changed = sum(a!=b for a,b in itertools.zip_longest(transition_rust,transition_python))
    if changed != (1392 if selected.name=="baseline" else 0):
        raise AssertionError(f"unexpected transitions difference count {changed}")
    if hashlib.sha256(args.binary.read_bytes()).hexdigest() != digest:
        raise RuntimeError("Rust executable changed during test")
    print(json.dumps({**selected.evidence(), "parity": len(actual),
                      "rust_binary": digest, "rows_sha256":hashlib.sha256(b"".join(rows)).hexdigest(),
                      "outcomes": Counter(x.decode().strip() for x in actual),
                      "cs_interruption_s": [0,19,20,40], "python": before, "rust": after,
                      "transitions": len(transition_rust), "transition_differences": changed,
                      "transitions_sha256":hashlib.sha256(b"".join(added)).hexdigest()}, sort_keys=True))


if __name__ == "__main__":
    main()
