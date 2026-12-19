"""Load only pure parser and controller definitions, without running module
imports or startup. All messages and time samples below are synthetic."""
import ast
import ipaddress
from pathlib import Path
import re
import sys
from types import SimpleNamespace as Record

assert sys.argv[1] in ("1", "2")
LANE = "a22x-volte" + ("" if sys.argv[1] == "1" else "2")
ROOT = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib" / LANE


def definitions(filename, names, context, method=None):
    source = ast.parse((ROOT / filename).read_text(encoding="utf-8"))
    nodes = source.body
    if method:
        nodes = next(node.body for node in nodes if isinstance(node, ast.ClassDef) and node.name == method)
    names = set(names.split())
    selected = [node for node in nodes if isinstance(node, (ast.ClassDef, ast.FunctionDef)) and node.name in names]
    assert len(selected) == len(names)
    exec(compile(ast.Module(body=selected, type_ignores=[]), filename, "exec"), context)
    return Record(**{key: context[key] for key in names})


def encode(value):
    return str(value).encode().hex() or "-"


def emit(*values):
    print("OUT", *map(encode, values))


def result(kind, *args):
    global fail
    emit(kind, *args)
    if fail == kind:
        fail = ""
        raise RuntimeError("synthetic refusal")


class Random:
    def __init__(self):
        self.counter = 16

    def getrandbits(self, n):
        self.counter += 1
        return self.counter % (1 << n)

    def randint(self, a, b):
        return a + self.getrandbits(64) % (b - a + 1)


def media_start(owner, remote, port, *, body, incoming, strict):
    assert strict
    result("acquire", remote, port, body, int(incoming))


def call_list(number, state, incoming=False):
    if state is None:
        emit("clear")
    else:
        assert state == 1
        emit("call", number, int(incoming))


def local_address(value):
    try:
        return ipaddress.IPv6Address(value).packed.hex()
    except ValueError as exc:
        raise OSError("address") from exc


co = definitions("call_out.py", "audio_codec sdp_remote", {"re": re, "v6": local_address})
co.RTP = 1234
co.MediaRefused = RuntimeError
co.incoming_prepare = lambda owner, strict: None
co.media_start = media_start
co.media_stop = lambda strict: result("release")
co.call_list = call_list

sip = definitions("ims.py", "header headers status matches_response transaction_key", {"re": re})
vi = definitions("volte_in.py", "answer_sdp", {"co": co, "re": re})


def answer_sdp(session, offer, ready):
    global fail
    assert ready and session.sdp_ver == 1
    emit("sdp", session.me, session.sdp_id, offer)
    if fail == "sdp":
        fail = ""
        raise ValueError("synthetic SDP refusal")
    return vi.answer_sdp(session, offer, ready)


context = {
    "_ip": ipaddress, "_Record": Record, "I_": sip, "co": co, "re": re, "RING_MAX": 120,
    "vi": Record(answer_sdp=answer_sdp), "elapsed": lambda: now / 1e9,
    "say": lambda line: emit("line", line), "idle_observation": lambda *args: None,
}
ref = definitions("a22x_ims.py",
                  "_unquoted_parts body_of cancel_relation _one _tag _target _routes _seq "
                  "_via_branch _remote_id _display_number _sdp_body _Audio _BriefSession _lifetime "
                  "_Leg _MediaUncertain _MultiVoice", context)
reply = definitions("a22x_ims.py", "reply", context, "Service").reply


class Ims:
    me = "2001:db8::1"
    pc = 5060
    server = "test-suite"

    @staticmethod
    def contact():
        return "<sip:local@example.invalid>"

    @staticmethod
    def answer(value):
        result("answer", value)

    @staticmethod
    def send(value):
        result("send", value)

    def queued_cancel(self, _invite):
        global queued
        if queued is not None:
            if queued[0] == 0:
                value = queued[1]
                queued = None
                return value
            queued[0] -= 1


class Service:
    reply = reply

    def __init__(self, serial):
        self.ims = Ims()
        self.multi_serial = serial
        self.binding_loss = False
        self.rejected = ""

    def dialog_rejected(self, identity):
        return self.rejected and identity == self.rejected

    @staticmethod
    def idle_request(message):
        emit("idle", message)


LOCAL = "sip:local@example.invalid"
CALLEE = "sip:0000@example.invalid"
ME = "<" + LOCAL + ">;tag=l"
PEER = "<" + CALLEE + ">;tag=p"
ROUTE = "<sip:proxy.invalid;lr>"
CONTACT = "Contact: <sip:target@example.invalid>\r\n"


def audio(peer=2, version=1, mode="sendrecv", *, port=None, suffix=""):
    ip = "2001:db8::%d" % peer
    port = port or (1234 if peer == 1 else 6000 + peer)
    return ("v=0\r\no=- %d %d IN IP6 %s\r\ns=-\r\nc=IN IP6 %s\r\nt=0 0\r\n"
            "m=audio %d RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=%s\r\n%s" %
            (peer, version, ip, ip, port, mode, suffix))


def request(method, cid, seq, sender, to, branch, *, uri=LOCAL, extra="", body=""):
    return (f"{method} {uri} SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::9]:5060;branch=z9hG4bK{branch};rport\r\n"
            f"From: {sender}\r\nTo: {to}\r\nCall-ID: {cid}\r\nCSeq: {seq} {method}\r\n{extra}" +
            ("Content-Type: application/sdp\r\n" if body else "") +
            f"Content-Length: {len(body)}\r\n\r\n{body}")


def response(packet, code=200, body="", extra=CONTACT, to=None):
    h = lambda key: sip.header(packet, key)
    return (f"SIP/2.0 {code} Test\r\nVia: {h('Via')}\r\nFrom: {h('From')}\r\nTo: {to or h('To')}\r\n"
            f"Call-ID: {h('Call-ID')}\r\nCSeq: {h('CSeq')}\r\n{extra}" +
            ("Content-Type: application/sdp\r\n" if body else "") +
            f"Content-Length: {len(body)}\r\n\r\n{body}")


def begin(name, *, mt=False, timer="", early=False, serial=0, route=False):
    global now, service, group, fail, queued, first, opening, final, prack, early_reply
    print("CASE", name, serial)
    now, fail, queued = 0, "", None
    service = Service(serial)
    context["random"] = Random()
    group = None
    rr = "Record-Route: <sip:a.invalid;lr>, <sip:b.invalid;lr>\r\n" if route else ""
    if mt:
        opening = request("INVITE", "primary", 1, PEER, "<" + LOCAL + ">", "mt", extra=CONTACT+rr, body=audio())
        final = response(opening, body=audio(1), to=ME, extra=CONTACT+timer)
        prack = request("PRACK", "primary", 5, PEER, ME, "old")
        early_reply = response(prack, extra="")
        extra = (prack, early_reply) if early else ()
        step("mt", opening, final, "0000", LOCAL, audio(1), audio(), "l", *extra)
    else:
        opening = request("INVITE", "primary", 1, ME, "<"+CALLEE+">", "mo", uri=CALLEE, extra=CONTACT, body=audio(1))
        final = response(opening, body=audio(), to=PEER, extra=CONTACT+timer+rr)
        ack = request("ACK", "primary", 1, ME, PEER, "ack", uri=CALLEE)
        step("mo", opening, final, "0000", LOCAL, audio(1), audio(), "1", ack, ROUTE)
    first = group.playing


def step(op, *args, at=None):
    global now, group, fail, queued
    if at is not None:
        assert at * 1e9 >= now
        now = round(at * 1e9)
    print("DO", now, op, *map(encode, args))
    if op in ("mt", "mo"):
        if op == "mo":
            leg = ref._Leg(False, *args[:6], cseq=int(args[6]), ack=args[7], local_routes=args[8:])
        else:
            leg = ref._Leg(True, *args[:6], tag=args[6], cseq=context["random"].randint(100, 1000))
        group = ref._MultiVoice(service, leg)
        if op == "mt" and len(args) > 7:
            if leg.matches(args[7], False):
                leg.remote_seq = max(leg.remote_seq, ref._seq(args[7], "PRACK"))
                group.remember(args[7], args[8])
        group.event(leg, "active")
    elif op == "recv":
        group.inbound(args[0])
    elif op == "cmd":
        if args[0] == "drop-all":
            group.drop_all()
        else:
            group.command(args[0])
    elif op == "hangup":
        if len(group.legs) == 1:
            group.command("drop " + next(iter(group.legs)))
    elif op == "tick":
        group.tick()
    elif op == "stop":
        group.shutdown("local", True)
    elif op == "lost":
        group.shutdown("failed-session", False)
    elif op == "loss":
        service.binding_loss = args[0] == "1"
        service.rejected = args[1]
    elif op == "queue":
        queued = [int(args[0]), args[1]]
    elif op == "fail":
        fail = args[0]
    else:
        raise AssertionError(op)
    if not group.legs:
        group.shutdown("failed-service", False)
        co.call_list("", None)
        context["say"]("multi done")
    print("END", int(bool(group.legs)), service.multi_serial)


def incoming(cid="waiting", extra="", body=None):
    return request("INVITE", cid, 7, PEER, "<"+LOCAL+">", "incoming"+cid,
                   extra=CONTACT+extra, body=audio(3) if body is None else body)


def cancel(cid="waiting"):
    return request("CANCEL", cid, 7, PEER, "<"+LOCAL+">", "incoming"+cid)


def peer_request(leg, method, seq, extra="", body=""):
    return request(method, leg.cid, seq, leg.peer, leg.local, method+str(seq), extra=extra, body=body)


def recv(packet, at=None):
    step("recv", packet, at=at)


def command(action, leg):
    step("cmd", action + " " + leg.key)


def ring(extra=""):
    recv(incoming(extra=extra))
    leg = group.remaining("waiting")
    assert leg is not None
    return leg


def settle(mode="recvonly", code=200, *, version=None, extra=CONTACT):
    tx = group.change
    assert tx
    peer = 2 if tx.leg is first else 3
    version = version or tx.leg.peer_sdp.version + 1
    body = audio(peer, version, mode) if code == 200 and mode else ""
    packet = response(tx.packet, code, body, extra)
    recv(packet)
    return packet


def connected():
    other = ring()
    command("accept", other)
    settle()
    recv(peer_request(other, "ACK", 7))
    return other


begin("reliable_waiting_swap_and_recovery", route=True)
recv(final)
other = ring("Require: 100rel, timer\r\nPrivacy: id\r\nSession-Expires: 100;refresher=uas\r\n")
recv(other.invite)
recv(other.invite.replace("a=sendrecv", "a=inactive"))
step("hangup")
command("accept", other)
command("replace", other)
step("tick", at=0.5)
recv(peer_request(other, "PRACK", 8, "RAck: 1 7 INVITE\r\n"))
recv(peer_request(other, "PRACK", 9, f"RAck: {other.rseq} 7 INVITE\r\n", audio()))
ok_prack = peer_request(other, "PRACK", 10, f"RAck: {other.rseq} 7 INVITE\r\n")
recv(ok_prack)
recv(ok_prack)
recv(response(group.change.packet, 100))
step("tick", at=1.5)
reply_hold = settle()
recv(reply_hold)
recv(peer_request(other, "ACK", 6))
recv(peer_request(other, "ACK", 7))
command("accept", first)
settle()
settle("sendrecv")
recv(peer_request(first, "BYE", 12))
settle("sendrecv")
step("hangup")

begin("manual_hold", mt=True, route=True, early=True, serial=40)
recv(opening)
recv(prack)
recv(peer_request(first, "UPDATE", 4))
command("hold", first)
step("tick", at=0.5)
step("tick", at=1.5)
settle("inactive")
command("hold", first)
other = ring()
command("drop", other)
command("accept", first)
settle("sendrecv")
step("stop")

begin("replace_then_crossed_drop")
other = ring()
command("replace", other)
step("tick", at=0.5)
recv(response(group.byes["primary"].packet))
command("drop", other)
recv(peer_request(other, "ACK", 7))

begin("drop_all_crossed_final")
other = ring()
command("accept", other)
step("cmd", "drop-all")
settle()

begin("crossed_remote_bye")
other = ring()
command("accept", other)
old = group.change.packet
recv(peer_request(first, "BYE", 4))
recv(response(old, body=audio(2, 2, "recvonly")))
recv(response(old, body=audio(2, 2, "recvonly")))
command("accept", other)
recv(peer_request(other, "ACK", 7))
recv(cancel())
step("stop")

begin("cancel_while_hold")
other = ring()
command("accept", other)
recv(cancel())
settle()
settle("sendrecv")
step("stop")

for skipped in (0, 1, 2):
    begin("queued_cancel_" + str(skipped))
    other = ring()
    step("queue", str(skipped), cancel())
    command("accept", other)
    if skipped:
        settle()
        settle("sendrecv")
    step("stop")

begin("cancel_wrong_transaction")
other = ring()
recv(cancel().replace("incomingwaiting", "elsewhere"))
recv(cancel().replace("7 CANCEL", "8 CANCEL"))
recv(cancel().replace(LOCAL, "sip:wrong@example.invalid"))
recv(cancel())
recv(cancel())
recv(other.invite)
step("stop")

begin("waiting_admission")
for i, header in enumerate((
        "Expires: 0\r\n", "Expires: x\r\n", "Require: precondition\r\n",
        "Require: x-unknown, abc, x-unknown\r\n", "Require: invalid token\r\n",
        "Session-Expires: 89\r\n", "Session-Expires: bad\r\n",
        "Record-Route: <sip:strict.invalid>\r\n", "Contact: <sip:duplicate.invalid>\r\n")):
    recv(incoming("bad"+str(i), header))
for i, body in enumerate((
        audio(3, mode="sendonly"), audio(3, suffix="a=des:qos mandatory local sendrecv\r\n"),
        audio(3, suffix="a=ice-ufrag:x\r\n"), audio(3, suffix="a=recvonly\r\n"),
        audio(3, suffix="m=video 8 RTP/AVP 99\r\n"), audio(3, port=65535),
        audio(3).replace("AMR/8000", "bogus/8000"), audio(3).replace("2001:db8::3", "::1"))):
    recv(incoming("media"+str(i), body=body))
step("fail", "sdp")
recv(incoming("failed-sdp"))
step("fail", "answer")
recv(incoming("failed-100"))
recv(incoming("has-tag").replace("To: <"+LOCAL+">", "To: "+ME))
other = ring("P-Asserted-Identity: <tel:+00001>\r\nP-Called-Party-ID: \"Local\" <sip:other@example.invalid>\r\n")
recv(incoming("third"))
command("hold", first)
command("accept", first)
recv(peer_request(other, "INVITE", 8))
recv(peer_request(other, "UPDATE", 9))
recv(peer_request(other, "BYE", 10))
step("stop")

for mt in (True, False):
    begin("glare_"+str(mt), mt=mt)
    command("hold", first)
    bad = response(group.change.packet, 491)
    recv(bad.replace("z9hG4bK", "z9hG4bKother"))
    recv(bad.replace(";tag=p", ";tag=different"))
    recv(bad.replace(" INVITE\r\n", " UPDATE\r\n"))
    recv(bad)
    recv(bad)
    step("tick", at=0.1)
    step("tick", at=4.0)
    settle(code=491)
    step("stop")

begin("offer_refused")
step("fail", "send")
command("hold", first)
other = ring()
command("accept", other)
settle(code=486)
command("accept", other)
settle(code=481)
command("drop", other)

begin("resume_refusal_restores_previous")
other = connected()
command("accept", first)
settle()
settle(code=488)
settle("sendrecv")
step("cmd", "drop-all")

begin("media_setup_refusal")
other = ring()
command("accept", other)
step("fail", "acquire")
settle()
settle("sendrecv")
step("stop")

for bad in ("contact", "direction", "body", "ack"):
    begin("hold_reconcile_"+bad)
    other = ring()
    command("accept", other)
    if bad == "ack":
        step("fail", "send")
    settle({"direction": "sendrecv", "body": ""}.get(bad, "recvonly"), extra="" if bad == "contact" else CONTACT)
    settle("sendrecv", version=3)
    step("stop")

begin("invite_timeout")
other = ring()
command("accept", other)
step("tick", at=0.5)
step("tick", at=2)
step("tick", at=32)
command("drop", other)

begin("prack_timeout")
other = ring("Require: 100rel\r\n")
command("accept", other)
for when in (0.5, 1.5, 3.5, 7.5, 11.5, 32):
    step("tick", at=when)
step("stop")

begin("prack_transport")
ring("Require: 100rel\r\n")
step("fail", "answer")
step("tick", at=1)
step("stop")

begin("ack_timeout")
other = ring()
command("accept", other)
settle()
step("fail", "answer")
step("tick", at=1)
step("tick", at=32)
settle("sendrecv")
step("stop")

begin("ring_timeout")
ring("Expires: 2\r\n")
step("tick", at=2)
step("stop")

begin("remote_update_and_reinvite")
recv(peer_request(first, "UPDATE", 2, "Session-Expires: 50\r\n"))
recv(peer_request(first, "UPDATE", 3, "Session-Expires: 120;refresher=uas\r\n"))
recv(peer_request(first, "INVITE", 4))
recv(peer_request(first, "INVITE", 5, body=audio(2, 2, "sendonly")))
recv(peer_request(first, "INVITE", 6, body=audio(2, 2, port=8000)))
recv(peer_request(first, "INVITE", 7, body=audio(2, 2)))
recv(peer_request(first, "UPDATE", 8))
step("tick", at=0.5)
recv(peer_request(first, "ACK", 7))
command("hold", first)
recv(peer_request(first, "UPDATE", 9))
settle()
recv(peer_request(first, "UPDATE", 10, body=audio(2, 4, "inactive")))
command("accept", first)
settle("sendrecv")
step("stop")

begin("timer_renewal", timer="Session-Expires: 90;refresher=uac\r\n")
step("tick", at=45)
other = ring()
command("accept", other)
step("tick", at=45.5)
recv(response(group.refreshes["primary"].packet, extra="Contact: <sip:refreshed@example.invalid>\r\n"))
command("drop", other)
step("tick", at=90.5)
recv(response(group.refreshes["primary"].packet, 408))

begin("timer_expiry", timer="Session-Expires: 90;refresher=uas\r\n")
step("tick", at=90)

begin("timer_transaction_timeout", timer="Session-Expires: 90\r\n")
step("tick", at=45)
step("tick", at=77)

begin("registration_rejected")
other = ring()
step("loss", "1", LOCAL)
step("tick")

begin("registration_lost")
other = ring()
step("loss", "1", "")
command("accept", other)
step("tick")
recv(incoming("rejected"))
step("lost")

begin("idle_and_stale")
step("cmd", "drop 1-01")
step("cmd", "accept 2-1")
step("cmd", "hold 1-0")
step("cmd", "bad 1-1")
recv(peer_request(first, "OPTIONS", 3))
recv(peer_request(first, "ACK", 4))
recv(peer_request(first, "BYE", 5).replace("tag=p", "tag=other"))
recv(peer_request(first, "BYE", 6).replace("6 BYE", "6 UPDATE"))
recv(peer_request(first, "BYE", 7).replace("Call-ID: primary", "Call-ID: primary\r\nCall-ID: another"))
recv(peer_request(first, "BYE", 8).replace("Call-ID: primary", "Call-ID: another"))
recv(peer_request(first, "BYE", 9))

for event in ("stop", "lost"):
    for retry in (False, True):
        begin("pending_" + event + ("_retry" if retry else ""))
        other = ring()
        command("accept", other)
        if retry:
            settle(code=491)
        step(event)

begin("drop_all_choice")
other = ring("Require: 100rel\r\n")
command("replace", other)
step("cmd", "drop-all")

begin("deferred_recovery_on_ack")
other = connected()
recv(peer_request(first, "INVITE", 10, body=audio(2, 3)))
recv(peer_request(other, "BYE", 12))
recv(peer_request(first, "ACK", 10))
step("tick")
settle("sendrecv")
step("stop")

begin("deferred_recovery_on_refresh")
other = ring()
command("accept", other)
settle(extra=CONTACT+"Session-Expires: 100;refresher=uac\r\n")
recv(peer_request(other, "ACK", 7))
step("tick", at=50)
recv(peer_request(other, "BYE", 12))
recv(response(group.refreshes["primary"].packet))
step("tick")
settle("sendrecv")
step("stop")

begin("registration_rejected_awaiting_ack")
other = ring()
command("replace", other)
step("loss", "1", LOCAL)
step("tick")
recv(peer_request(other, "ACK", 7))

begin("refusal_after_swap")
other = connected()
command("accept", first)
settle()
settle("recvonly")
settle("sendrecv")
step("stop")

begin("cancel_after_glare")
other = ring()
command("accept", other)
settle(code=491)
recv(cancel())
step("tick", at=4)
step("stop")

begin("busy_retry_while_reconfirming")
other = ring()
command("accept", other)
settle(code=491)
recv(peer_request(first, "INVITE", 10, body=audio(2, 2)))
step("tick", at=4)
recv(peer_request(first, "ACK", 10))
step("stop")

begin("privacy_and_slot_reuse")
other = ring("Privacy: USER\r\nP-Asserted-Identity: <sip:00001@example.invalid>\r\n")
command("drop", other)
recv(incoming("next", "P-Asserted-Identity: <tel:+00002>\r\n"))
command("accept", other)
command("drop", other)
step("stop")

begin("mt_reinvite_then_drop", mt=True)
recv(peer_request(first, "INVITE", 7, body=audio(2, 2)))
command("drop", first)
recv(peer_request(first, "ACK", 7))

begin("replacement_with_200_refused")
other = ring()
step("fail", "answer")
command("replace", other)

begin("ack_resend_after_expiry")
command("hold", first)
old = settle()
recv(old, at=31.5)
recv(old, at=32)
command("accept", first)
settle("sendrecv")
step("stop")

begin("remote_update_target")
recv(peer_request(first, "UPDATE", 12, extra="Contact: <sip:updated@example.invalid>\r\n"))
command("hold", first)
settle("recvonly", extra="Contact: <sip:again@example.invalid>\r\n")
step("stop")
