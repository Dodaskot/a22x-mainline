"""Replay selected SHA-pinned D18 handlers in memory.

Use the actual creation, dispatch and completion code. Do not initialize a
modem, a service, a system bus, a filesystem spool or a transport.
"""
import argparse
import contextlib
import io
import json
from types import SimpleNamespace
from unittest.mock import patch

from reference import Source, options, oracle, selection

FIXTURE = "00000001"


def scenario(lane, source=Source()):
    m, _ = oracle(source)
    d = object.__new__(m.Modemd)
    d.calls, d.sms, d.outbox, d.objects = {}, {}, [], {}
    d.announced, d.cs_closing = set(), set()
    d.multi_paths, d.n, d.ref, d.call_lane, d.dtmf_path = {}, 0, 0, 0, None
    d.ims_proc_lane, d.ims_registered = 0, False
    d.ims_owns_voice = lambda: False
    d.volte_start = lambda _: False
    d.cs_hold_capabilities = d.audio = lambda: None
    d.export = lambda *_: 1
    d.centre = d.centre2 = b"\x00"
    with patch.dict("os.environ", {"A22X_PERSIM_LEGACY_SMS": ""}):
        d.persim = m.PerSim(d)
    d.persim.exported = lambda: True
    generation = [11, 12]
    d.persim.card_now = lambda n: (generation[n], SimpleNamespace(sample=SimpleNamespace(cs=6)))
    acknowledged = source.name in ("sms-ack","voice-ack","release-ack")
    if acknowledged:
        d.owns_bus_name, d.present, d.blocked = True, True, False
        d.sms_pending, d.sms_uncertain, d.sms_lane = None, set(), 0
        d.sms_centres = dict(enumerate(generation))
        d.sms_floor = lambda lane: 100  # Never read the physical event ring.
        d.sms_clock = lambda: 5.0
    modem = (m.MODEM, m.MODEM2)[lane]
    events, commands = [], []

    def update(path, iface, **data):
        m.PROPS[path][iface].update(data)

    def signal(path, iface, member, args):
        events.append((path, member))

    def observe(cmd):
        # Record kind and lane only. No raw payload is retained or transmitted.
        word = cmd.split(" ", 1)[0]
        if word not in ("dial", "dial1", "raw", "raw1"):
            raise AssertionError("unexpected command family")
        commands.append(("call" if word.startswith("dial") else "sms", int(word.endswith("1"))+1))

    d.update, d.emit, d.command = update, signal, observe
    params = ({"number": FIXTURE},)
    call, = d.persim.voice_modem(modem, "CreateCall", params).unpack()
    assert not commands and (modem, "CallAdded") in events
    state = lambda path, kind: m.PROPS[path][m.I+"."+kind]["State"].unpack()
    assert state(call, "Call") == 0
    d.voice_call(call, m.I+".Call", "Start", ())
    d.voice_call(call, m.I+".Call", "Start", ())
    assert commands == [("call", lane+1)] and state(call, "Call") == 1
    d.call_state(call, 7, 4)
    sms, = d.message_call(modem, d.persim.MSG, "Create",
                          ({"number": FIXTURE, "text": "test"},)).unpack()
    assert len(commands) == 1 and state(sms, "Sms") == 0
    has_added = (modem, "Added") in events
    d.message_call(sms, m.I+".Sms", "Send", ())
    assert commands[-1] == ("sms", lane+1) and state(sms, "Sms") == 4
    d.sent(False)
    failed = state(sms, "Sms")
    try:
        d.message_call(sms, m.I+".Sms", "Send", ())
    except m.PerSimRefused as refusal:
        assert refusal.error == "WrongState"
    else:
        raise AssertionError("repeat Send passed")
    assert len(commands) == 2
    if acknowledged:
        assert has_added and failed==0
        assert d.sms_pending is None and not d.outbox
    else:
        assert not has_added and failed == 3  # Historical D18 behavior.
    return {"slot": lane+1, "commands": commands, "starts": 2, "dials": 1,
            "created_sms_added": has_added, "failed_submit_mm_state": failed,
            "repeat_send": "WrongState"}


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("use Python without -O")
    source = selection(options(argparse.ArgumentParser()).parse_args())
    with contextlib.redirect_stdout(io.StringIO()):
        results = [scenario(lane,source) for lane in (0,1)]
    print(json.dumps(dict(**source.evidence(), results=results), sort_keys=True))
