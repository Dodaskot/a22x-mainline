"""Host only. Execute the original functions against synthetic, in-memory peers.

The fixtures do not load a service, modem module, environment or signal handler.
AST selection omits module initializers and imports. The selected function bodies
and the two source trees are unchanged.
"""
import ast
import re
import sys
from pathlib import Path
from types import SimpleNamespace as Record

ROOT = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
NUMBER = "+12025550123"
SDP = "v=0\r\nc=IN IP6 2001:db8::8\r\nm=audio 4568 RTP/AVP 96\r\na=rtpmap:96 AMR/8000/1\r\na=sendrecv\r\n"


def noop(*args, **kwargs):
    pass


def load(path, names):
    nodes = []
    for node in ast.parse(path.read_text()).body:
        if isinstance(node, ast.FunctionDef) and node.name in names:
            nodes.append(node)
        if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name) and node.targets[0].id in names:
            nodes.append(node)
        if isinstance(node, ast.ClassDef) and node.name == "Service":
            nodes.extend(n for n in node.body if isinstance(n, ast.FunctionDef) and n.name in names)
    data = {"re": re, "print": noop}
    exec(compile(ast.Module(body=nodes, type_ignores=[]), str(path), "exec"), data)
    return data


def response(status, body="", extra=""):
    tag = ";tag=ef" if status != 100 else ""
    return (f"SIP/2.0 {status} Example\r\nCall-ID: ab@a22x\r\nCSeq: 1 INVITE\r\n"
            f"From: <sip:caller@example.invalid>;tag=cd\r\nTo: <tel:{NUMBER}>{tag}\r\n"
            "Via: SIP/2.0/UDP [2001:db8::1]:4321;branch=z9hG4bK123;rport\r\n"
            "Contact: <sip:peer@example.invalid>\r\nRecord-Route: <sip:a.invalid;lr>, <sip:b.invalid;lr>\r\n"
            f"{extra}Content-Length: {len(body)}\r\n\r\n{body}")


def request(method, seq, body="", extra=""):
    return (f"{method} sip:caller@example.invalid SIP/2.0\r\n"
            "Via: SIP/2.0/UDP peer.invalid;branch=z9hG4bKfoo\r\nVia: SIP/2.0/UDP hop.invalid\r\n"
            "From: <sip:peer@example.invalid>;tag=ef\r\nTo: <sip:caller@example.invalid>;tag=cd\r\n"
            f"Call-ID: ab@a22x\r\nCSeq: {seq} {method}\r\n{extra}Content-Length: {len(body)}\r\n\r\n{body}")


def simulate(scope, persistent, case):
    events = []
    detailed = not case[0].isdigit()
    clock = 0.0
    queue = []
    if not detailed:
        code, ring = (int(s) for s in case.split("-"))
        if ring:
            queue.append(response(180))
        queue.append(response(code))
    elif case == "refusal":
        queue = [response(183, extra="RSeq: 11\r\n"), response(180), response(486)]
    elif case == "no-media":
        queue = [response(200)]
    elif case == "normal":
        ok = response(200, SDP, "Session-Expires: 90;refresher=uac\r\n")
        queue = [response(183, extra="RSeq: 11\r\n"), response(180), ok, ok,
                 request("OPTIONS", 5), request("ACK", 6), request("BYE", 2)]
    elif case == "early":
        queue = [request("UPDATE", 3, SDP), response(200),
                 request("INVITE", 4, SDP, "Session-Expires: 90;refresher=uas\r\n"),
                 request("BYE", 2)]
    elif case == "refresh":
        queue = [response(200, SDP, "Session-Expires: 90;refresher=uac\r\n"), 46, request("BYE", 2)]
    elif case == "padded-refresh":
        queue = [response(200, SDP, "Session-Expires: 0091;refresher=uac\r\n"), 46, request("BYE", 2)]
    elif case == "reject-reliable":
        provisional = response(183, extra="RSeq: 11\r\n")
        queue = [provisional, provisional, response(487)]
    elif case == "cancel":
        queue = [response(100), 11, response(487)]
    elif case == "stalled":
        queue = [response(100), 11, 33]
    elif case == "unanswered":
        queue = [2, 2, 2, 2]
    else:
        raise AssertionError(case)

    def advance(delta):
        nonlocal clock
        clock += delta

    def recv(*_):
        if not queue:
            raise AssertionError(f"unplanned receive {case}")
        item = queue.pop(0)
        if isinstance(item, int):
            advance(item)
            return None
        return item

    def emit(s):
        if detailed:
            events.append(s)

    def say(*args):
        events.append(" ".join(args))

    ims = Record(imsi="", me="2001:db8::1", pc=4321, pcscf="2001:db8::2", p_ps=5060,
                 routes=["<sip:initial.invalid;lr>"], identity="sip:caller@example.invalid",
                 contact=lambda: "<sip:caller@[2001:db8::1]>", server="synthetic", sdp_id=7,
                 send=emit, answer=emit, receive=recv, register=lambda: emit("register"),
                 deregister=lambda: emit("deregister") or True)
    api = sys.modules["ims"]
    api.Ims = lambda: ims
    co = sys.modules["call_out"]
    co.call_list = lambda number, state: emit(f"list {state}")
    co.ims_state = lambda on: emit(f"state {on}")
    co.media_start = lambda *args, **kwargs: emit("media start")
    co.media_stop = lambda: emit("media stop")
    scope.update(say=say, I_=api, co=co, vi=sys.modules["volte_in"],
                 idle_observation=noop, log=noop, mark=lambda on: emit(f"mark {on}"),
                 Hangup=lambda: False, os=Record(path=Record(exists=lambda p: True)),
                 elapsed=lambda: clock, time=Record(time=lambda: clock, sleep=advance, monotonic=lambda: clock),
                 random=Record(getrandbits=lambda n: {31: 7, 64: 0xab, 32: 0xcd, 48: 0x123}[n]))
    if persistent:
        scope["full_number"] = lambda n, _: n  # already normalized input
        service = Record(ims=ims, cmds=Record(poll=noop, drop=noop, take=noop), stopping=False,
                         usable=lambda: True, check_session=noop, dialog_rejected=lambda _: case == "reject-reliable",
                         binding_loss=False, ussi=Record(read=recv), multi_enabled=False)
        scope["outgoing"](service, NUMBER)
    else:
        rc = scope["call"](NUMBER)
        events.append(f"exit {rc}")
    assert not queue
    return events


def run(lane):
    path = ROOT / lane
    src = load(path / "volte_call.py", {"call", "COUNTRY", "ENDED", "RETRY", "full_number", "body_codec"})
    worker = load(path / "a22x_ims.py", {"outgoing", "outgoing_command", "ENDED", "body_of", "_one",
                  "_tag", "_seq", "_outgoing_bye", "_outgoing_headers", "_unquoted_parts"})
    api = load(path / "ims.py", {"header", "headers", "status"})
    sys.modules["ims"] = Record(header=api["header"], headers=api["headers"], status=api["status"])
    sys.modules["volte_in"] = Record(answer_sdp=lambda *_: SDP)
    sys.modules["call_out"] = Record(
        RTP=1234, M={"call_info": "<local>"}, v6=lambda _: "", modem=noop, pani=lambda: "example",
        pani_header=lambda: "P-Access-Network-Info: example\r\n",
        sdp_remote=lambda msg: ("2001:db8::8", 4568) if msg.endswith(SDP) else None)
    for mcc in [*src["COUNTRY"], "", "999"]:
        for number in ["", "+1234567", "+12345678", "001234567", "0012345678", "0123456", "012345",
                       "++12345678", "+123 45678", "123456789", "*123#", "0１２３４５６", "0+12345678"]:
            print(lane, "number", mcc, number, src["full_number"](number, mcc) or "", sep="\t")
    for body in ["", SDP, SDP.replace("96", "97"), SDP.replace("96", "00"), "a=rtpmap:x X\r\n",
                 "m=audio 0 RTP/AVP 116 96\na=rtpmap:96 AMR/8000\n", SDP.replace(" 4568", " bad")]:
        pt, codec = src["body_codec"](body)
        print(lane, "codec", body.encode().hex(), pt or "", codec or "", sep="\t")
    for persistent, scope in [(False, src), (True, worker)]:
        cases = [f"{code}-{ring}" for code in range(300, 700) for ring in range(2)]
        cases += ["refusal", "normal", "early", "no-media", "refresh", "cancel", "stalled", "unanswered"]
        cases.append("padded-refresh")
        if persistent:
            cases.append("reject-reliable")
        for case in cases:
            trace = simulate(scope, persistent, case)
            print(lane, "persistent" if persistent else "standalone", case,
                  "\0".join(trace).encode().hex(), sep="\t")


for sim in ["a22x-volte", "a22x-volte2"]:
    run(sim)
