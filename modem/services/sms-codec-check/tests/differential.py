"""Checked pure Python oracle. Synthetic vectors stay in the local test pipe."""
import argparse
import ast
from collections import Counter
import hashlib
import json
from pathlib import Path
import random
import struct
import subprocess
from types import SimpleNamespace

SOURCE = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib/a22x-modem/a22x_sms.py"
SHA = "8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1"
FUNCTIONS = dict(S="septets", G="gsm", N="number", B="bcd", P="pack7", T="to7",
                 V="relative_validity", E="encode", D="decode")
raw = SOURCE.read_bytes()
if hashlib.sha256(raw).hexdigest() != SHA:
    raise RuntimeError("unverified SMS codec")
if {f.name for f in ast.parse(raw).body if isinstance(f, ast.FunctionDef)} != set(FUNCTIONS.values()):
    raise RuntimeError("uncovered helper")
scope = {}
exec(compile(raw, SOURCE, "exec"), scope)
sms = SimpleNamespace(**scope)
rng = random.Random(1903)
counts, stats = Counter(), Counter()
vectors = bytearray()


def u32(n):
    return struct.pack("<I", n)


def blob(value):
    data = value.encode() if isinstance(value, str) else bytes(value)
    return u32(len(data)) + data


def row(tag, *values):
    counts[FUNCTIONS.get(tag, "strict")] += 1
    vectors.extend(blob(tag.encode() + b"".join(values)))


def helpers():
    for code in range(128):
        for codes in ([code], [27, code], [code, 27], [27, 27, code]):
            row("G", blob(codes), blob(sms.gsm(codes)))
    for a in range(128):
        for b in range(128):
            row("G", blob([a, b]), blob(sms.gsm([a, b])))
    for fill in range(256):
        for n in (0, 1, 2, 7, 8, 9, 127, 153, 160, 182, 255):
            codes = [rng.randrange(128) for _ in range(n)]
            data = sms.pack7(codes, fill)
            row("P", bytes([fill]), blob(codes), blob(data))
            for packet in (data, data[:-1]):
                row("S", u32(n), u32(fill), blob(packet), blob(sms.septets(packet, n, fill)))
    for skip in range(97):
        data = rng.randbytes(210)
        for n in (0, 8, 160, 242):
            row("S", u32(n), u32(skip), blob(data), blob(sms.septets(data, n, skip)))
    alphabet = sms.GSM + "".join(sms.EXT.values())
    for text in ["", *alphabet, alphabet, alphabet.replace(chr(27), ""), "а", "漢", "😀",
                 "\x00", "a" * 153 + "€", "€" * 91, "€" * 92]:
        result = sms.to7(text)
        row("T", blob(text), bytes([result is not None]), b"" if result is None else blob(result))
    # Python int(pair, 16) accepts signed zero and surrounding whitespace.
    # Exercise all ASCII pairs separately from strict destination validation.
    raw_bcd = ["", "+", "++00", "aBcDeF", "+01f", "0-1"]
    raw_bcd.extend(chr(a) + chr(b) for a in range(128) for b in range(128))
    raw_bcd.extend(prefix + "01234567890123456789"[:n] for n in range(1, 21) for prefix in ("", "+"))
    for value in raw_bcd:
        try:
            result = sms.bcd(value)
        except ValueError:
            row("B", blob(value), bytes([0]))
        else:
            row("B", blob(value), bytes([1]), blob(result))
    for toa in range(256):
        for digits in (0, 1, 3, 8, 19, 20, 255):
            address = rng.randbytes((digits + 1) // 2)
            for data in (address, address[:-1]):
                row("N", bytes([digits, toa]), blob(data), blob(sms.number(digits, toa, data)))
    row("V", blob(bytes(map(sms.relative_validity, range(1, 635041)))))
    counts["relative_validity"] = 635040
    for bad in (0, 635041, 0xffffffff):
        try:
            sms.relative_validity(bad)
        except ValueError:
            counts["relative_validity"] += 1
        else:
            raise AssertionError("invalid validity accepted")


def wrap(pdu):
    return bytes([2, 1, 0, 0, 1, len(pdu)]) + pdu


def as_deliver(unit):
    # Synthetic loopback only. Reuse destination, PID, DCS, UDL and UD.
    end = 4 + (unit[2] + 1) // 2
    body = end + 2 + bool(unit[0] & 16)
    return wrap(bytes([1, 0x81, unit[0] & 64]) + unit[2:end+2]
                + bytes([0x62, 0x21, 0x51, 0x21, 0x43, 0x65, 0x21]) + unit[body:])


def encode(number, text, ref, validity=None, report=False, slot=0):
    args = [bytes([slot]), blob(number), blob(text), bytes([ref & 255]),
            u32(0xffffffff if validity is None else validity), bytes([report])]
    try:
        units = sms.encode(number, text, ref, validity=validity, report=report)
    except ValueError:
        row("E", *args, bytes([0]))
        stats["rejected"] += 1
        return
    stats["parts"] += len(units)
    stats["multipart"] += len(units) > 1
    args += [bytes([len(units)]), *(blob(u) for u in units)]
    if slot:
        assert ref == 1
        frames = [as_deliver(u) for u in units]
        messages = list(map(sms.decode, frames))
        assert all(m["kind"] == "SMS" and m["sender"] == number for m in messages)
        assert "".join(m["text"] for m in messages) == text
        args.extend(blob(frame) for frame in reversed(frames))
        stats[f"pipeline_sim{slot}"] += 1
        stats["pipeline_parts"] += len(units)
    row("E", *args)


def submissions():
    for value in ("", "+", "1.0", "++00", "0" * 21, "A", "１", "0*", "0-1", "1+", "8 "):
        encode(value, "a", 1)
    for value in (0, 635041):
        encode("00", "a", 1, value)
    for n in range(1, 21):
        for prefix in ("", "+"):
            for ref in (-1, 0, 1, 255, 256, 511):
                encode(prefix + "0" * n, "a" * 152 + "€" + "B" * 50, ref, 43_201, n % 2 == 0)
    alphabet = sms.GSM.replace(chr(27), "") + "".join(sms.EXT.values())
    for slot in (1, 2):
        for template in ("a", "€", "Ї", "😀", "😀b", alphabet):
            for n in (1, 32, 33, 34, 35, 36, 66, 67, 68, 70, 71, 76, 80, 81, 151, 152,
                      153, 154, 159, 160, 161, 305, 306, 307):
                text = (template * (n // len(template) + 1))[:n]
                encode("+000" if slot == 1 else "0000", text, 1, 720 if n % 2 else None,
                       n % 3 == 0, slot)
        for text in ("a" * 152 + "€" + "B" * 25, "Ї" * 66 + "😀" + "x" * 10, chr(27)):
            encode("000", text, 1, 721, True, slot)
        for template, limit in (("a", 153 * 255), ("€", 76 * 255),
                                ("Ї", 67 * 255), ("😀", 33 * 255)):
            encode("000", template * limit, 1, 635040, True, slot)
            encode("000", template * (limit + 1), 1)
    for text in ("", "\x00", "\x1b", "a" * 152 + "€" + "b" * 80, "Ї" * 66 + "😀" + "x" * 50):
        encode("0", text, 0)
    for i in range(512):
        chars = alphabet if i % 2 else alphabet + "漢Ї😀"
        text = "".join(rng.choices(chars, k=rng.randrange(1, 401)))
        encode("00", text, i, rng.randint(1, 635040), i % 3 == 0)


def incoming(data, binary=None):
    msg = sms.decode(data)
    if msg["kind"] != "SMS":
        assert msg == dict(kind="status report or other", sender="", time="", part="", text="")
        row("D", blob(data), bytes([0]))
        return
    group = msg["group"]
    pid, dcs, ports = msg["part_format"]
    row("D", blob(data), bytes([1]), blob(msg["sender"]), blob(msg["text"]), blob(msg["time"]),
        struct.pack("<h", msg["tz"]), blob(msg["part"]), bytes([group is not None]),
        u32(group[0]) + bytes(group[1:]) if group else b"", bytes([pid, dcs, len(ports)]),
        *(bytes([kind]) + blob(value) for kind, value in ports), bytes([binary is not None]),
        b"" if binary is None else blob(binary))


def delivery(payload, addr, dcs, ies, pid, zone, centre=b""):
    header = bytes([len(ies)]) + ies if ies else b""
    if dcs & 0xec in (4, 8) or dcs & 0xf0 == 0xe0 or dcs & 0xf4 == 0xf4:
        data, n = header + payload, len(header) + len(payload)
    else:
        fill = -len(header) * 8 % 7
        data = header + sms.pack7(payload, fill)
        n = len(payload) + (len(header) * 8 + fill) // 7
    stamp = bytes([0x62, 0x21, 0x51, 0x21, 0x43, 0x65, zone])
    return wrap(bytes([len(centre)]) + centre + bytes([0x40 if ies else 0]) +
                addr + bytes([pid, dcs]) + stamp + bytes([n]) + data)


def reception():
    for mti in (1, 2, 3):
        incoming(wrap(bytes([0, mti, 0])))
    addr = bytes([3, 0x91]) + sms.bcd("000")
    for value in (b"", b"\xd8", b"\xd8\0\0", b"\xdc\0\0", b"\xda\0", b"\xdc\0\xd8\0"):
        incoming(delivery(value, addr, 8, b"", 0, 0))
    for i in range(4096):
        dcs = i % 256
        if i % 4:
            n = i % 21
            address = bytes([n, 0x91 if i % 2 else 0x81]) + sms.bcd("0" * n)
        else:
            codes = sms.to7("Lab€" + "A" * (i % 7))
            address = bytes([(len(codes) * 7 + 3) // 4, 0xd0]) + sms.pack7(codes)
        binary = dcs & 0xec == 4 or dcs & 0xf4 == 0xf4
        if binary or dcs & 0xec == 8 or dcs & 0xf0 == 0xe0:
            payload = rng.randbytes(rng.randrange(141))
        else:
            payload = [rng.randrange(128) for _ in range(rng.randrange(161))]
        total = rng.randint(1, 255)
        index = rng.randint(1, total)
        ies = (b"", bytes([0, 3, i % 256, total, index]),
               bytes([8, 4, i // 256, i % 256, total, index]))[i % 3]
        if i % 5 == 0:
            ies += bytes([4, 2, 0, 1, 5, 4, 0, 2, 0, 3])
        if i % 7 == 0:
            ies += bytes([0x70, i % 8]) + rng.randbytes(i % 8)
        frame = delivery(payload, address, dcs, ies, rng.randrange(256), (i * 13) % 256,
                         rng.randbytes(i % 12))
        incoming(frame, payload if binary else None)

    # Count malformed frames independently. The native reader intentionally
    # never infers missing octets, pads damaged text or accepts broken UDH.
    good = delivery([65]*12, addr, 0, b"", 0, 0)
    malformed = [good[:i] for i in range(len(good))]
    malformed += [bytes([1])+good[1:], good+b"\0",
                  *(delivery([65]*12, addr, 0, bytes(h), 0, 0) for h in
                    ([0, 3, 9, 1, 0], [8, 1, 1], [4, 8, 0], [0, 3, 1, 2, 1] * 2))]
    for bad in malformed:
        try:
            sms.decode(bad)
        except (IndexError, ValueError):
            stats["malformed_both_reject"] += 1
        else:
            stats["malformed_stricter_rust"] += 1
        row("X", blob(bad))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test requires assertions")
    parser = argparse.ArgumentParser()
    parser.add_argument("program", type=Path)
    parser.add_argument("--sysroot", type=Path)
    args = parser.parse_args()
    helpers()
    submissions()
    reception()
    assert set(counts) == {*FUNCTIONS.values(), "strict"}
    vectors.extend(u32(0))
    program = args.program.resolve(strict=True)
    command = (["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []) + [str(program)]
    result = subprocess.run(command, input=vectors, stdout=subprocess.PIPE, timeout=90, check=True)
    assert int(result.stdout) == sum(counts.values()) - counts["relative_validity"] + 1
    print(json.dumps(dict(result="OFFLINE_PASS", physical="NOT_RUN", reference=SHA,
                          arch="arm64-qemu" if args.sysroot else "host", functions=counts,
                          vectors_sha256=hashlib.sha256(vectors).hexdigest(),
                          binary_sha256=hashlib.sha256(program.read_bytes()).hexdigest(),
                          stats=stats), sort_keys=True))
