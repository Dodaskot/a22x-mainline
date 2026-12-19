"""Black-box Python and C consumers on synthetic MM snapshots only."""
import argparse
from binascii import unhexlify
import hashlib
import itertools
import json
import random
from pathlib import Path
import struct
import subprocess
import sys

from baseline import COMMIT, SHA, library, make_snapshot, reference, same_reference


def cases():
    generator = random.Random(0x22_000_084)
    calls = b"9 4294967295 ABCDEF\n"
    sec = b"9 4294967295 ipc0 0c08/3 000002abcd\n"
    for voice, strict, seen in itertools.product((False, True), (False, True), (0, 8, 9, 0xffffffff)):
        good = calls if voice else sec
        for data in (b"", b"\n", b"\x00", good, good + good, good + good.strip() + b" \t\n",
                     good + b"\t\n", good + b"junk", b"bad\n" + good, good + b"bad\n",
                     good + b"10 10 bad\n", good + good.replace(b"9 ", b"09 ", 1),
                     b"9 99 \xff t\n9 99 \xfe t\n"):
            yield data, seen, voice, strict
        for index in range(len(good)):
            yield good[:index], seen, voice, strict
        for pos in (0, 1):
            for word in (b"", b"0", b"01", b"0000000000", b"00000000001", b"4294967295",
                         b"4294967296", b"-1", b"+0", b"\x00", b"\x7f", b"\xff", b"1.0", b"_1"):
                words = good.split()
                words[pos] = word
                yield b" ".join(words) + b"\n", seen, voice, strict
        for c in range(256):
            yield good.replace(b" ", bytes([c])), seen, voice, strict
            yield good[:-2] + bytes([c, 10]), seen, voice, strict
    for cmd in (b"0c08/3", b"0C08/3", b"8001/2", b"?", b"\x81"):
        for (n, actual), strict in itertools.product(
                ((0, 0), (1, 0), (1, 1), (255, 254), (255, 255), (254, 597)), (False, True)):
            yield (b"2 123 ipc1 " + cmd + b" 0000" + f"{n:02x}".encode() + b"AA"*actual + b"\n",
                   0, False, strict)
    for count, size, voice in [(32, 64, True), (8, 600, False), (64, 18, True)]:
        data = make_snapshot(voice, 13, count, size)
        for floor in range(12, count + 14):
            yield data, floor, voice, False
            yield data, floor, voice, True
    payloads = (b"", b"0", b"00", b"0011", b"00eeAC", b"000001AA", b"000002AA",
                b"ff", b"EE", b"\xff", b"abfd00e")
    for _ in range(10000):
        voice = bool(generator.randrange(2))
        strict = bool(generator.randrange(2))
        pieces = []
        for _ in range(generator.randrange(1, 10)):
            seq, ms = generator.randrange(1, 30), generator.randrange(2**32)
            fields = [str(seq).encode(), str(ms).encode()]
            if not voice:
                fields += [generator.choice([b"ipc0", b"ipc1", b"?", b"\x81"]),
                           generator.choice([b"0c08/3", b"0C08/3", b"0102/2"])]
            fields.append(generator.choice(payloads))
            row = bytearray(generator.choice([b" ", b"\t", b"  ", b"\x1f"]).join(fields))
            if generator.randrange(3) == 1:
                row[generator.randrange(len(row))] = generator.randrange(256)
            pieces.append(bytes(row) + b"\n")
        data = b"".join(pieces)
        if generator.randrange(6) == 1:
            data = data[:-generator.randrange(1, 8)]
        yield data, generator.randrange(12), voice, strict


def expected(function, raw, seen, calls, strict):
    try:
        return function(raw, seen, calls=calls, boundary=strict)
    except OSError as error:
        assert str(error) == "incomplete SEC boundary", error
        return None


def replay(command, data, checks):
    result = subprocess.run(command, input=data, capture_output=True, timeout=90, check=True)
    assert not result.stderr
    output = result.stdout
    assert struct.unpack_from("=I", output)[0] == 0x10000
    at = 4
    for i, (raw, calls, prior) in enumerate(checks):
        n, = struct.unpack_from("=i", output, at)
        at += 4
        if prior is None:
            assert n == -3, i
            continue
        assert n == len(prior), i
        for ref in prior:
            sequence, ticks, start, size = struct.unpack_from("=4I", output, at)
            at += 16
            assert raw[start+size] == 10 and (not start or raw[start-1] == 10)
            fields = raw[start:start + size].decode("ascii", "replace").split()
            payload = unhexlify(fields[2]) if calls else (unhexlify(fields[4]) if len(fields) == 5 else b"")
            assert (sequence, fields, payload) == ref and ticks == int(fields[1]), i
    assert at == len(output)
    return hashlib.sha256(output).hexdigest()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--dest", type=Path, required=True)
    parser.add_argument("--sysroot", type=Path, required=True)
    args = parser.parse_args()
    original = reference()
    native, _, sha = library()
    frames = bytearray()
    checks = []
    accepted = failed = 0
    for raw, seen, calls, strict in cases():
        original_result = expected(original, raw, seen, calls, strict)
        candidate_result = expected(native.select, raw, seen, calls, strict)
        assert candidate_result == original_result, (len(checks), seen, calls, strict)
        checks.append((raw, calls, original_result))
        if original_result is None:
            failed += 1
        else:
            accepted += len(original_result)
        frames.extend(struct.pack("=III", len(raw), seen, calls | (strict << 1)))
        frames.extend(raw)
    over = (b"1 0 010203\n" * 32768, make_snapshot(True, 1, 64, 3) + b"65 1 010203\n")
    for raw, seen in [(x,0) for x in over] + [(b"", item) for item in (-1, 2**32, True, None)]:
        try:
            native.select(raw, seen, calls=True)
        except OSError:
            pass
        else:
            raise AssertionError("excessive input or invalid cursor accepted")
    binary = args.dest / "consumer"
    guest = args.dest / "arm64/consumer"
    x86 = replay([binary], frames, checks)
    arm = replay(["qemu-aarch64", "-L", str(args.sysroot), guest], frames, checks)
    assert x86 == arm
    def digest(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()
    assert sha == digest(args.dest / "liba22x_mm_core.so")
    print(json.dumps(dict(result="OFFLINE_PASS", source=COMMIT, daemon=SHA, same_function=same_reference(), samples=len(checks),
                          rows=accepted, boundary_errors=failed, limit_or_invalid=6,
                          corpus_sha256=hashlib.sha256(frames).hexdigest(), reply_sha256=arm,
                          python_abi_x86=True, c_abi=["x86_64", "arm64 QEMU user"],
                          x86_library=sha, arm64_library=digest(args.dest / "arm64/liba22x_mm_core.so"),
                          hardware="NOT_RUN", input="synthetic", differences=0), sort_keys=True))


if __name__ == "__main__":
    if not __debug__ or sys.byteorder != "little":
        raise SystemExit("test requires assertions and little endian")
    main()
