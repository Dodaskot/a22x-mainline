"""Host-only synthetic oracle, no module-level application code or I/O adapters."""

import ast
import itertools
from pathlib import Path
import re
import sys
from types import SimpleNamespace


def extract(path, names, scope, cls=None):
    nodes = ast.parse(path.read_text(encoding="utf-8")).body
    if cls:
        nodes = next(node for node in nodes if isinstance(node, ast.ClassDef)
                     and node.name == cls).body
    chosen = [node for node in nodes if isinstance(node, ast.FunctionDef)
              and node.name in names]
    assert len(chosen) == len(names)
    exec(compile(ast.Module(body=chosen, type_ignores=[]), str(path), "exec"), scope)


def reference(base):
    media = base / "call_out.py"
    source = ast.parse(media.read_text(encoding="utf-8")).body
    rtp = next(ast.literal_eval(node.value) for node in source
               if isinstance(node, ast.Assign) and node.targets[0].id == "RTP")
    co = SimpleNamespace(RTP=rtp)
    scope = dict(re=re, co=co)
    extract(media, {"audio_codec"}, scope)
    co.audio_codec = scope["audio_codec"]
    extract(base / "volte_in.py", {"answer_sdp"}, scope)
    return scope


def answers(scope, lane):
    ims = SimpleNamespace(me=f"2001:db8::{lane}", sdp_id=42 + lane, sdp_ver=1)
    for ids, newline, ready, qos, bandwidth in itertools.product(
        ("96 116 111 110", "116 96 110 111", "111 115 96 116 110", "116 110",
         "96 111", "0 127 119", "096 101", "129 -1 junk 096", "128 0", "122"),
        ("\n", "\r\n"), (False, True), ("absent", "pending", "ready"), (False, True)
    ):
        lines = [
            "v=0", f"m=audio 2304 RTP/AVP {ids}", "a=rtpmap:96 PCMU/8000",
            "A=RTPMAP:96 amr/8000/1", "a=rtpmap:116 AMR-WB/16000",
            "a=rtpmap:111 telephone-event/16000", "a=rtpmap:115 Telephone-Event/16000",
            "a=rtpmap:110 TELEPHONE-EVENT/8000", "a=rtpmap:101 telephone-event/8000",
            "a=rtpmap:127 AmR-WB/16000/1", "a=rtpmap:096 AmR/8000",
            "a=rtpmap:128 AMR/8000", "a=rtpmap:122 AMR/8000/2",
            "a=fmtp:116 mode-set=0,3", "a=fmtp:116 mode-set=1,3;octet-align=1",
            "a=fmtp:96 max-red=0", "a=fmtp:111 0-16", "a=fmtp:110 0-16",
        ]
        if bandwidth:
            lines += ["b=AS:049", "b=AS:50"]
        if qos != "absent":
            lines += ["a=des:qos mandatory local sendrecv"]
        if qos == "ready":
            lines += ["a=curr:qos local sendrecv"]
        offer = newline.join(lines) + newline
        try:
            expected = scope["answer_sdp"](ims, offer, ready).encode().hex()
        except ValueError:
            expected = "-"
        print(int(ready), offer.encode().hex(), expected, ims.sdp_ver)


def request(method, seq, body="", extra="", call_id="example"):
    branch = 1 if method == "CANCEL" else seq
    local_tag = "" if method in ("INVITE", "CANCEL") else ";tag=a22x1"
    if body and "Content-Type" not in extra:
        extra += "Content-Type: application/sdp\r\n"
    return (f"{method} sip:local@example.invalid SIP/2.0\r\n"
            f"Via: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{branch}\r\n"
            "Record-Route: <sip:a.invalid;lr>, <sip:b.invalid;lr>\r\n"
            "From: <sip:123@example.invalid>;tag=peer\r\n"
            f"To: <sip:local@example.invalid>{local_tag}\r\n"
            "Contact: <sip:contact@example.invalid>\r\n"
            f"Call-ID: {call_id}\r\nCSeq: {seq} {method}\r\n{extra}"
            f"Content-Length: {len(body)}\r\n\r\n{body}")


def scenarios():
    base = ("v=0\r\nc=IN IP6 2001:db8::8\r\nm=audio 2304 RTP/AVP 116 111\r\n"
            "a=rtpmap:116 AMR-WB/16000/1\r\na=rtpmap:111 telephone-event/16000\r\n")
    qos = base + "a=des:qos mandatory local sendrecv\r\n"
    update = qos.replace("2304", "2306") + "a=curr:qos local sendrecv\r\n"
    invite = request("INVITE", 1, base)
    reliable = request("INVITE", 1, base, "Require: 100rel\r\n")
    early = request("INVITE", 1, qos, "Supported: 100rel,precondition\r\n")

    def prack(seq, rack, body=""):
        return request("PRACK", seq, body, f"RAck: {rack} 1 INVITE\r\n")

    ack = request("ACK", 1)
    cancel = request("CANCEL", 1)
    bye = request("BYE", 10)
    refresh = request("UPDATE", 3, update)
    active = ["answer", ack, bye]
    yield "codec", invite.replace("AMR-WB", "XMR-WB"), []
    yield "endpoint", invite.replace("2304", "0000"), []
    yield "refuse-prepare", invite, []
    yield "cancel-prepare", invite, []
    yield "refuse-start", invite, ["answer"]
    yield "cancel-start", invite, ["answer"]
    yield "decline", invite, ["hangup"]
    yield "busy", invite, ["busy"]
    yield "cancel", invite, [cancel]
    yield "cancel-after-answer", invite, ["answer", cancel, ack, bye]
    yield "active", invite, active
    yield "local-bye", invite, ["answer", ack, "hangup"]
    yield "collision", invite, [invite, request("INVITE", 2, base, call_id="other"), *active]
    yield "reliable", reliable, [prack(2, 1), prack(2, 1), *active]
    yield "wrong-rack", reliable, [prack(2, 2), prack(3, 1, base), prack(4, 1), *active]
    yield "preconditions", early, [prack(2, 1), refresh, prack(4, 2), *active]
    yield "early-update", early, [refresh, prack(4, 1), prack(5, 2), *active]
    yield "early-prack", early, [prack(2, 1, update), prack(3, 2), *active]
    yield "held", invite, ["answer", ack, request("UPDATE", 2, base + "a=inactive\r\n"),
                           request("UPDATE", 3, base + "a=sendonly\r\n"), request("UPDATE", 4, update), bye]
    yield "update-refusal", invite, [
        request("UPDATE", 2, base, "Content-Type: text/plain\r\n"),
        request("UPDATE", 3, base.replace("2304", "0000")), *active]
    yield "rejected", invite, ["rejected"]
    yield "no-ack", invite, ["answer", 500, 1500, 3500, 7500, 15500, 31500]
    yield "ring-expired", invite, [120001]
    yield "qos-expired", early, [30001]


def dialog_case(scope, lane, name, invite, commands):
    """Run the original synchronous code against in-memory event collectors."""
    commands = list(commands)
    transcript, actions = [], []
    now = 0
    me = f"2001:db8::{lane}"
    co = scope["co"]
    contact = "<sip:local@example.invalid>"
    class FakeSession(SimpleNamespace):
        pass

    ims = FakeSession(
        me=me, sdp_id=42 + lane, sdp_ver=1, pc=5060, server="example",
        contact=lambda: contact, answer=lambda body: transcript.append("sip " + body),
        request=lambda text, timeout: transcript.append("bye " + text),
    )

    def noop(*args, **kwargs):
        pass

    def clock():
        return now / 1000

    # The one deliberate difference: Python answered a peer's hold with
    # sendrecv. An answered call now mirrors the direction (RFC 3264 6.1).
    def answered(ims, offer, ready):
        body = scope["answer_sdp"](ims, offer, ready)
        if name == "held":
            for ours, theirs in (("sendonly", "recvonly"), ("inactive", "inactive")):
                if f"a={ours}\r\n" in offer:
                    body = body.replace("a=sendrecv\r\n", f"a={theirs}\r\n")
        return body

    def prepare(_):
        transcript.append("prepare")
        if name == "cancel-prepare":
            return
        refused = name == "refuse-prepare"
        actions.append("refused" if refused else "prepared")
        if refused:
            raise co.MediaRefused()

    def start(_, remote, port, body, incoming):
        assert incoming is True
        transcript.append(f"start {remote} {port} {body}")
        if name == "cancel-start":
            return
        refused = name == "refuse-start"
        actions.append("failed" if refused else "started")
        if refused:
            raise co.MediaRefused()

    def queued_cancel(_, original):
        if (name == "cancel-prepare" or
                (name == "cancel-start" and transcript[-1].startswith("start "))):
            cancel = request("CANCEL", 1)
            actions.append("sip:" + cancel.encode().hex())
            return cancel

    FakeSession.queued_cancel = queued_cancel

    def rejected(_):
        if commands and commands[0] == "rejected":
            actions.append(commands.pop(0))
            return True
        return False

    def take(*kinds):
        if commands and commands[0] in kinds:
            action = commands.pop(0)
            actions.append(action)
            return (action, "")

    budget = 64

    def read(_, timeout):
        nonlocal now, budget
        budget -= 1
        assert budget > 0, name
        assert commands, name
        next_event = commands[0]
        if isinstance(next_event, int):
            now = commands.pop(0)
            actions.append(f"tick:{now}")
            return None
        if next_event in ("answer", "busy", "hangup", "rejected"):
            return None
        actions.append("sip:" + next_event.encode().hex())
        return commands.pop(0)

    def call_list(number, state, incoming=False):
        transcript.append("clear" if state is None else f"list {state} {number}")

    co.call_list = call_list
    co.incoming_prepare = prepare
    co.media_start = start
    co.media_stop = lambda: transcript.append("stop")
    co.modem = lambda *args: transcript.append("reset")
    co.MediaRefused = type("Refused", (Exception,), {})
    scope.update(
        random=SimpleNamespace(getrandbits=lambda bits: 1, randint=lambda a, b: 101),
        time=SimpleNamespace(monotonic_ns=lambda: now * 1_000_000, monotonic=clock, time=clock),
        log=noop, mt_clock=clock, elapsed=clock, say=lambda text: transcript.append("say " + text),
        report_offer=noop, report_mt_timing=noop, arrival=noop,
        cancel_codes=lambda request: (None, None), cancel_relation=noop, RING_MAX=120,
        vi=SimpleNamespace(answer_sdp=answered),
        I_=SimpleNamespace(header=scope["header"], headers=scope["headers"]),
    )
    service = type("Service", (), {k: scope[k] for k in ("reply", "bye", "incoming")})()
    service.ims = ims
    service.cmds = SimpleNamespace(poll=noop, take=take)
    service.ussi = SimpleNamespace(read=read)
    service.stopping = service.multi_enabled = False
    service.registered = True
    service.check_session = noop
    service.dialog_rejected = rejected
    service.incoming(invite)
    assert not commands, name
    print(name, invite.encode().hex(), ",".join(actions) or "-",
          ",".join(item.encode().hex() for item in transcript), ims.sdp_ver)


def dialogs(base, scope, lane):
    from ipaddress import IPv6Address

    scope["v6"] = IPv6Address
    extract(base / "call_out.py", {"sdp_remote"}, scope)
    scope["co"].sdp_remote = scope["sdp_remote"]
    extract(base / "ims.py", {"header", "headers"}, scope)
    extract(base / "a22x_ims.py", {"body_of"}, scope)
    extract(base / "a22x_ims.py", {"incoming", "reply", "bye"}, scope, cls="Service")
    for case in scenarios():
        dialog_case(scope, lane, *case)


if __name__ == "__main__":
    base = Path(sys.argv[1])
    lane = int(sys.argv[2])
    scope = reference(base)
    if sys.argv[3] == "sdp":
        answers(scope, lane)
    elif sys.argv[3] == "dialog":
        dialogs(base, scope, lane)
