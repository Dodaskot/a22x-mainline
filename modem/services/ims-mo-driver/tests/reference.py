"""Read the sibling synthetic oracle. Use both original SDP answer functions too."""
import contextlib
import io
import runpy
import sys
from pathlib import Path
from types import SimpleNamespace as Record

base = Path(__file__).resolve().parents[2]
stream = io.StringIO()
with contextlib.redirect_stdout(stream):
    fixture = runpy.run_path(str(base / "ims-volte-call/tests/oracle.py"))


def early_offer(lane, version=2):
    load = fixture["load"]
    root = fixture["ROOT"] / lane
    worker = load(root / "a22x_ims.py", {"outgoing", "outgoing_command", "ENDED", "body_of", "_one",
                  "_tag", "_seq", "_outgoing_bye", "_outgoing_headers", "_unquoted_parts"})
    api = load(root / "ims.py", {"header", "headers", "status"})
    sys.modules["ims"] = Record(header=api["header"], headers=api["headers"], status=api["status"])
    codec = load(root / "call_out.py", {"audio_codec"})
    co = sys.modules["call_out"]
    co.audio_codec = codec["audio_codec"]
    incoming = load(root / "volte_in.py", {"answer_sdp"})
    incoming["co"] = co

    def negotiate(session, offer, ready):
        if not hasattr(session, "sdp_ver"):
            session.sdp_ver = version
        return incoming["answer_sdp"](session, offer, ready)

    sys.modules["volte_in"] = Record(answer_sdp=negotiate)
    return "\0".join(fixture["simulate"](worker, True, "early")).encode().hex()


for line in stream.getvalue().splitlines():
    fields = line.split("\t")
    if fields[1] == "persistent" and sys.argv[1:] != ["--errors"]:
        lane, _, case, data = fields
        if case == "early":
            data = early_offer(lane)
        print(lane, case, data, sep="\t")


def failed_call(lane, stage):
    """Trace the original command's finally and exception handling in memory."""
    root = fixture["ROOT"] / lane
    load = fixture["load"]
    worker = load(root / "a22x_ims.py", {"step", "outgoing", "outgoing_command", "body_of", "ENDED",
                  "_one", "_tag", "_seq", "_outgoing_headers", "_unquoted_parts"})
    api = load(root / "ims.py", {"header", "headers", "status"})
    events = []
    number = fixture["NUMBER"]
    noop = fixture["noop"]
    now = 0

    def advance(duration):
        nonlocal now
        now += duration

    def stop(label):
        events.append(label)
        if label == stage:
            raise RuntimeError("known synthetic refusal")

    reply = (fixture["response"](183, extra="RSeq: 11\r\n") if stage == "PRACK"
             else fixture["response"](200, fixture["SDP"]))
    replies = iter([reply])

    def modem(command, data, *args):
        if command == "1611":
            stop("prepare")
        if command == "1612" and data == "00":
            events.append("disable")

    ims = Record(imsi="", me="2001:db8::1", pc=4321, pcscf="2001:db8::2", p_ps=5060, routes=[],
                 identity="sip:caller@example.invalid", contact=lambda: "<sip:caller@[2001:db8::1]>",
                 server="synthetic", sdp_id=7, send=lambda packet: stop(packet.split()[0]))
    cmds = Record(poll=noop, drop=noop, take=lambda *keys: ("call", "@44 "+number) if "call" in keys else None)
    service = Record(ims=ims, cmds=cmds, stopping=False, usable=lambda: True, check_session=noop,
                     dialog_rejected=lambda _: False, binding_loss=False, ussi=Record(read=lambda *_: next(replies), control=noop),
                     multi_enabled=False, lost=lambda reason: events.append("unregistered "+reason))
    co = Record(RTP=1234, M={"call_info": "<local>"}, v6=lambda _: "", modem=modem, pani_header=lambda: "",
                call_list=lambda n, state: events.append(f"list {state}"),
                sdp_remote=lambda msg: ("2001:db8::8", 4568) if msg.endswith(fixture["SDP"]) else None)
    worker.update(say=lambda *args: events.append(" ".join(args)), I_=Record(**api), co=co, log=noop,
                  full_number=lambda n, _: n, SessionLost=type("SessionLost", (Exception,), {}),
                  elapsed=lambda: now, time=Record(sleep=advance, monotonic=lambda: now),
                  random=Record(getrandbits=lambda n: {64: 0xab, 32: 0xcd, 48: 0x123}[n]))
    service.outgoing = lambda n: worker["outgoing"](service, n)
    worker["step"](service)
    assert events[-2:] == ["out 44 ended failed:RuntimeError", "unregistered error"], events
    return events


if sys.argv[1:] == ["--errors"]:
    for lane in ["a22x-volte", "a22x-volte2"]:
        for stage in ["prepare", "INVITE", "ACK", "PRACK"]:
            print(lane, stage, *failed_call(lane, stage), sep="\t")
