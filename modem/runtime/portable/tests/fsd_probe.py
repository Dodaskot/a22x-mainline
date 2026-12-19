# SPDX-License-Identifier: GPL-2.0-or-later
"""Synthetic CCCI requests for the isolated file-worker tests."""
import struct

PACK = struct.Struct("<I").pack


def transaction(channel, number, *arguments, slot=0, stats=None):
    data = PACK(len(arguments))
    for arg in arguments:
        if isinstance(arg, int):
            arg = PACK(arg)
        elif isinstance(arg, str):
            arg = (arg + "\0").encode("utf-16le")
        data += PACK(len(arg)) + arg + bytes(-len(arg) % 4)
    assert 0 <= slot < 5 and len(data) <= 3456
    channel.sendall(struct.pack("<5I", 0, len(data)+20, 14, slot, number) + data)
    reply = bytearray()
    for fragments in range(1, 6):
        frame = channel.recv(4096)
        assert 20 <= len(frame) <= 3476
        flag, length, ch, idx, op = struct.unpack_from("<5I", frame)
        assert (length, ch, idx, op) == (len(frame), 15, slot, 0xffff0000 | number)
        assert flag in (0, 0x80000000)
        reply += frame[20:]
        if not flag:
            break
    else:
        raise AssertionError("excessive CCCI fragments")
    if stats is not None:
        stats["fragments"] += fragments
        stats["requests"] += 1
    offset = 4
    parts = []
    for _ in range(struct.unpack_from("<I", reply)[0]):
        size = struct.unpack_from("<I", reply, offset)[0]
        offset += 4
        parts.append(bytes(reply[offset:offset+size]))
        offset += (size+3) & ~3
    assert offset == len(reply)
    return parts
