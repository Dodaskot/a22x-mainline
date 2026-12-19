# SPDX-License-Identifier: GPL-2.0-or-later
"""Only call pure graph functions in the unmodified d16_select.py reference."""
import copy
import json
from pathlib import Path
import random
import runpy

root = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x"
reference = runpy.run_path(str(root / "libexec/a22x-hfp/d16_select.py"))


def node(index, kind, props):
    return {"type": "PipeWire:Interface:Node", "id": index,
            "info": {"props": {"media.class": kind, **props}}}


def port(index, direction, serial, **props):
    return {"type": "PipeWire:Interface:Port", "info": {"props": {
        "node.id": index, "port.direction": direction, "object.serial": serial,
        "audio.channel": "MONO", "format.dsp": "32 bit float mono audio", **props}}}


def link(out, inp):
    return {"type": "PipeWire:Interface:Link",
            "info": {"input-node-id": inp, "output-node-id": out}}


def cases():
    shared = {"api.bluez5.codec": "mSBC", "api.bluez5.profile": "headset-head-unit",
              "device.id": "10"}
    src = node(11, "Audio/Source/Internal", {**shared, "object.serial": 101})
    dst = node(12, "Audio/Sink", {**shared, "object.serial": "000103"})
    output = port(11, "out", 102)
    capture = port("12", "in", 104)
    virtual = node(13, "Audio/Source", {"node.name": "bluez_input.synthetic"})
    loopback = node(14, "Stream/Input/Audio/Internal",
                    {"node.name": "bluez_capture_internal.synthetic"})
    base = [src, dst, output, capture, virtual]
    yield []
    yield [virtual]
    yield [virtual, virtual]
    yield base
    yield base + [loopback, link(11, "14")]
    yield base + [loopback, link(11, "14"), link(14, 11)]
    yield base + [loopback, link(11, "14"), link(12, 14)]
    yield base + [loopback, link(13, "14"), link(14, 13)]
    yield base + [{"type": "PipeWire:Interface:Device", "id": 0,
                   "info": {"params": {"EnumFormat": [1.25, -5e9, None, {},
                                                      ["☃", "", "a\\", True, False]]}}}]
    # A missing required field later in the scan is a fatal error even
    # when the device or port count would otherwise only mean NoPair.
    second = copy.deepcopy(src)
    second["info"]["props"]["device.id"] = "51"
    del_device = copy.deepcopy(dst)
    del del_device["info"]["props"]["device.id"]
    yield base + [second, del_device]
    yield base + [output, {"type": "PipeWire:Interface:Port", "info": {"props": {}}}]
    for row in base:
        yield base + [row]
        yield [r for r in base if r is not row]
    for inp in [11, 12, 13, 14, None, 0]:
        for out in [11, 12, 13, "14", -1]:
            yield base + [loopback, link(out, inp)]
    for slot in (0, 1, 2, 3):
        for field in base[slot]["info"]["props"]:
            variant = copy.deepcopy(base)
            del variant[slot]["info"]["props"][field]
            yield variant
        for field in ("props", "state"):
            variant = copy.deepcopy(base)
            variant[slot]["info"][field] = "error"
            yield variant

    identifiers = [0, 1, -1, 11, 12, 13, 101, 102, 103, 104, 0.0, 1.0, 1.25,
                   2**64 - 2, 2**64 - 1, 2**64, 10**30, False, True, None, [], {},
                   "-1", "+1", "3 ", "１２", "", "١", "0123", "0" * 19 + "2",
                   "0" * 20 + "2", "18446744073709551614", "18446744073709551615"]
    for slot in range(5):
        for val in identifiers:
            variant = copy.deepcopy(base)
            variant[slot]["id"] = val
            yield variant

    fields = {
        "media.class": ["Audio/Source", "Audio/Source/Internal", "Audio/Sink",
                        "Stream/Input/Audio/Internal", "", None],
        "device.id": identifiers,
        "api.bluez5.codec": ["msbc", "MSBC", "cvsd", "mSbC", None, ""],
        "api.bluez5.profile": ["headset-head-unit-msbc", "a2dp", "hfp", None],
        "device.api": ["bluez5", "other", "", None],
        "audio.channels": [1, "1", 2, 0, "mono", None],
        "audio.rate": [16000, "16000", 48000, 0, None],
        "object.serial": identifiers,
        "node.id": identifiers,
        "port.direction": ["in", "out", None],
        "port.monitor": [True, False, "true", "false", 1, 0, 0.0, None, "False"],
        "port.control": [True, False, "true", "false", 1, 0, -0.0, None, "False"],
        "audio.channel": ["MONO", "FL", None],
        "format.dsp": ["32 bit float mono audio", "mono", None],
        "node.name": ["bluez_capture_internal.test", "ordinary", None],
    }
    rng = random.Random(16000)
    for slot in range(6):
        for field, values in fields.items():
            for val in values:
                variant = copy.deepcopy(base + [loopback, link(11, 14)])
                variant[slot]["info"]["props"][field] = val
                rng.shuffle(variant)
                yield variant
    for extra in ("", " ", "synth", "💡", "Звук", "é", "synth\\test", "'\"", "\n", "\t",
                  "\x00", "\x7f", "\u00a0", "\u200d", "\u2028", "\ue000", "e\u0301"):
        yield [node(15, "Audio/Source", {"node.name": "bluez_input." + extra})]
    for field in ("port.monitor", "port.control"):
        for val in [False, True, "false", "true", 1, 0]:
            yield base + [port(11, "out", 201, **{field: val})]
    for bad in [{"type": "PipeWire:Interface:" + t} for t in ("Node", "Port", "Link")]:
        yield base + [bad]


def expected(fn, graph):
    try:
        value = reference[fn](graph)
        return value.encode().hex() if isinstance(value, str) else ",".join(map(str, value))
    except reference["NoPair"]:
        return "N"
    except (KeyError, TypeError, AttributeError, ValueError):
        return "I"


for rows in cases():
    print(expected("pair", rows), expected("headset_input", rows),
          json.dumps(rows, separators=(",", ":")), sep="\t")
