"""Synthetic Service.incoming oracle. No module startup, sockets or devices.

The only application source read here is the slot selected by the test. The
original command loop, cancel search, dialog processing and group all execute.
"""

import ast
from collections import deque
from dis import get_instructions
import ipaddress
from pathlib import Path
import re
import runpy
import sys
from types import CodeType, SimpleNamespace as Record


ORACLE = runpy.run_path(str(Path(__file__).resolve().parents[3] / "ims-volte-in/tests/oracle.py"))
request = ORACLE["request"]
LOCAL = "sip:local@example.invalid"


def load(path, scope, names, cls=None):
    nodes = ast.parse(path.read_text(encoding="utf-8")).body
    if cls:
        nodes = next(node for node in nodes if isinstance(node, ast.ClassDef)
                     and node.name == cls).body
    names = set(names.split())
    selected = [node for node in nodes if (
        isinstance(node, (ast.ClassDef, ast.FunctionDef)) and node.name in names
        or isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name)
        and node.targets[0].id in names)]
    assert len(selected) == len(names), (names, path)
    exec(compile(ast.Module(body=selected, type_ignores=[]), str(path), "exec"), scope)
    return {key: scope[key] for key in names}


def source(base):
    scope = ORACLE["reference"](base)
    scope.update(v6=ipaddress.IPv6Address, _ip=ipaddress, ipaddress=ipaddress, _Record=Record)
    scope["co"].sdp_remote = load(base / "call_out.py", scope, "sdp_remote")["sdp_remote"]
    scope["vi"] = Record(answer_sdp=scope["answer_sdp"])
    scope["I_"] = Record(**load(base / "ims.py", scope,
                                "header headers subscription_packet transaction_key status matches_response"))
    scope["Ims"] = type("Ims", (Record,), load(base / "ims.py", scope, "queued_cancel receive", "Ims"))
    load(base / "reginfo.py", scope, "SIP_URI uri_key")
    load(base / "a22x_ims.py", scope,
         "Stop SessionLost _unquoted_parts body_of cancel_codes cancel_relation outgoing_command "
         "mt_clock arrival offer_age report_offer report_mt_timing _one _tag _target _routes _seq "
         "_via_branch _remote_id _display_number _sdp_body _Audio _BriefSession _lifetime _Leg "
         "_MediaUncertain _MultiVoice")
    scope["Service"] = type("Service", (Record,), load(
        base / "a22x_ims.py", scope, "reply idle_request bye dialog_rejected incoming", "Service"))
    return scope


def cases():
    body = ("v=0\r\no=- 8 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\n"
            "m=audio 2304 RTP/AVP 116 111\r\na=rtpmap:116 AMR-WB/16000/1\r\n"
            "a=rtpmap:111 telephone-event/16000\r\na=sendrecv\r\n")
    update = body.replace("8 1 IN", "8 2 IN").replace("2304", "2306")
    qos = body + "a=des:qos mandatory local sendrecv\r\n"
    ready = update + "a=des:qos mandatory local sendrecv\r\na=curr:qos local sendrecv\r\n"
    invite = request("INVITE", 1, body)
    reliable = request("INVITE", 1, body, "Supported: 100rel\r\n")
    early = request("INVITE", 1, qos, "Supported: 100rel,precondition\r\n")
    invalid = request("INVITE", 1, body.replace("AMR-WB", "XMR-WB"))
    answer = "answer"
    ack = request("ACK", 1)
    bye = request("BYE", 32)
    cancel = request("CANCEL", 1, extra="Reason: SIP;cause=487, Q.850;cause=16\r\n")
    other = request("OPTIONS", 3, call_id="side")
    foreign = request("CANCEL", 1, call_id="side")
    wrong = request("CANCEL", 2)
    same = request("INFO", 7)
    first = request("PRACK", 2, extra="RAck: 1 1 INVITE\r\n")
    second = request("PRACK", 4, extra="RAck: 2 1 INVITE\r\n")
    refresh = request("UPDATE", 3, ready)
    changed = request("UPDATE", 4, update)
    active = [answer, ack, bye]
    called = 'P-Called-Party-ID: "Lab" <sip:local@EXAMPLE.INVALID>\r\n'
    tagged = request("INVITE", 1, body, called + "P-Asserted-Identity: <tel:+000>\r\n")
    missing = request("INVITE", 1, body).replace("sip:123@", "sip:anon@")
    no_origin = request("INVITE", 1, body.replace("o=- 8 1 IN IP6 2001:db8::8\r\n", ""))
    timers = [500, 1500, 3500, 7500, 15500, 31500]

    def case(name, events, msg=invite, multi=False, **ports):
        return name, msg, multi, events, ports

    # Real queued_cancel scans the pre-existing FIFO first. A synthetic
    # zero-wait read supplies the other cases at the exact CP boundary.
    for phase in ("prepare", "start"):
        actions = [] if phase == "prepare" else [answer]
        for verdict in ("ok", "refused"):
            for queue in ("pending", "arriving"):
                items = [other, wrong, cancel]
                if queue == "pending":
                    items += [foreign]
                yield case(f"cancel-{phase}-{verdict}-{queue}", actions, phase=phase,
                           queue=queue, items=items, verdict=verdict)
            if verdict == "refused":
                yield case("refused-" + phase, actions, phase=phase, verdict=verdict)
    yield case("cancel-before-answer", [answer], phase="before", items=[cancel])
    yield case("fifo-no-match", [0, answer, ack, bye], phase="prepare", queue="pending",
               items=[other, foreign, same])
    yield case("fifo-ordered-then-group", [0, answer, ack, invite, bye], phase="prepare",
               queue="arriving", items=[other, foreign], multi=True)
    yield case("queue-at-capacity", [], phase="prepare", queue="pending",
               items=[request("OPTIONS", n, call_id="side") for n in range(1, 32)] + [cancel])
    yield case("invalid-codec", [], invalid)
    yield case("no-endpoint", [], invite.replace("2304", "0000"))
    yield case("without-wall-clock", [cancel], clock_fault=True)
    yield case("anonymous-busy", ["busy"], missing)
    yield case("decline", ["hangup"])
    yield case("outgoing-collision", ["call", "hangup"])
    yield case("quit-ringing", ["quit"])
    yield case("stopping", ["stopping"])
    yield case("quit-active", [answer, ack, "quit"])
    yield case("session-before-answer", ["lost"])
    yield case("session-active", [answer, ack, "lost"])
    yield case("active-local-bye", [answer, ack, "hangup"])
    yield case("late-cancel", [answer, cancel, ack, bye])
    yield case("idle-and-in-dialog",
               [invite, request("INVITE", 1, body, call_id="parallel"),
                "SIP/2.0 180 Ringing\r\nCall-ID: example\r\n\r\n",
                "SIP/2.0 200 OK\r\nCall-ID: side\r\n\r\n", other, same, *active])
    yield case("called-party-rejected", ["rejected"], tagged)
    yield case("called-party-malformed", ["rejected", "busy"],
               request("INVITE", 1, body, "P-Called-Party-ID: <broken\r\n"))
    yield case("called-party-duplicate", ["rejected", *active],
               request("INVITE", 1, body, called * 2))
    yield case("registration-after-ack", [answer, ack, "rejected"])
    yield case("registration-awaiting-ack", [answer, "rejected", ack])
    yield case("registration-ack-expires", [answer, "rejected", *timers, 32000])
    yield case("missing-ack", [answer, *timers])
    yield case("wrong-ack", [ack, answer, request("ACK", 3),
                             ack.replace("tag=peer", "tag=other"), 500, ack, bye], multi=True)
    yield case("ring-deadline", [120000, 120001])
    yield case("precondition-deadline", [answer, 30000, 30001], early)
    yield case("reliable-expired", [*timers, "busy"], reliable)
    yield case("bad-prack-and-replay",
               [first.replace("tag=peer", "tag=x"), first.replace("1 1 INVITE", "2 1 INVITE"),
                request("PRACK", 3, body, "RAck: 1 1 INVITE\r\n"), first, first, *active], reliable)
    yield case("bad-update",
               [request("UPDATE", 2, body, "Content-Type: text/plain\r\n"),
                request("UPDATE", 3, body.replace("2304", "0000")), *active])
    yield case("active-hold-resume",
               [answer, ack, request("UPDATE", 2, body.replace("sendrecv", "inactive")),
                request("UPDATE", 3, body.replace("sendrecv", "sendonly")), changed, bye])

    # The acknowledged dialog enters the original _MultiVoice.run. Replays
    # must come from the transferred transaction history, with no second start.
    yield case("group-primary-replay", [answer, ack, tagged, bye], tagged, True)
    yield case("group-rejected-origin", [answer, ack, bye], no_origin, True)
    yield case("group-qos-update", [refresh, first, second, answer, ack, refresh, first, bye],
               early, True)
    offer_ack = request("PRACK", 2, ready, "RAck: 1 1 INVITE\r\n")
    yield case("group-qos-prack", [offer_ack, second, answer, ack, offer_ack, bye], early, True)
    yield case("group-rolling-history", [*(request("UPDATE", i) for i in range(2, 12)),
                                         answer, ack, request("UPDATE", 4), bye], multi=True)
    yield case("group-media-changed", [answer, changed, ack, changed, bye], multi=True)
    yield case("group-answer-queued-ack", [answer, invite, bye], phase="start",
               queue="pending", items=[ack], multi=True)
    yield case("group-local-hangup", [answer, ack, "hangup"], multi=True)
    yield case("group-queued-cancel", [answer], phase="start", queue="pending",
               items=[other, cancel, foreign], multi=True)

    # The documented guards differ from the synchronous Python loop.
    yield case("wrong-cancel", [answer, wrong, ack, bye])
    yield case("wrong-update", [request("UPDATE", 2).replace("tag=peer", "tag=x"), "busy"])
    yield case("wrong-bye", [answer], phase="start", queue="pending",
               items=[bye.replace("tag=peer", "tag=x"), request("BYE", 33)])
    yield case("replayed-update", [changed, changed, "busy"])
    yield case("ack-before-prack", [answer, ack, first, bye], reliable, True)
    yield case("private-display", ["busy"], request("INVITE", 1, body, "Privacy: id\r\n"))

    # Keep short errors observable even where the serialized API deliberately
    # fences an uncertain transmission instead of dispatching further work.
    yield case("uncertain-trying", [], packet_error=100)
    yield case("uncertain-negotiation-failure", [], invalid, packet_error=488)
    yield case("uncertain-ringing", [], packet_error=180)
    yield case("uncertain-accepted", [answer], packet_error=200)
    yield case("uncertain-media", [answer], phase="start", verdict="error")
    yield case("uncertain-media-cancel", [answer], phase="start", verdict="error",
               queue="pending", items=[other, cancel])
    yield case("active-update-refused", [answer, ack, changed], phase="update", verdict="refused")
    yield case("uncertain-update", [answer, ack, changed], packet_error=200, occurrence=2)


def code_lines(code):
    result = {i.positions.lineno for i in get_instructions(code)
              if i.opname != "RESUME" and i.positions.lineno is not None}
    for child in code.co_consts:
        if isinstance(child, CodeType):
            result.update(code_lines(child))
    return result


def noop(*args, **kwargs):
    pass


def encode(value):
    return value.encode("utf-8").hex()


def one(scope, lane, name, invite, multi, events, ports):
    events = deque(events)
    transcript, actions, diagnostics = [], [], []
    co = scope["co"]
    now = starts = 0
    ready = deque()
    ims = scope["Ims"](me=f"2001:db8::{lane}", sdp_id=42 + lane, sdp_ver=1, pc=5060,
                       server="example", contact=lambda: "<sip:local@example.invalid>",
                       pending=deque(maxlen=32))
    service = scope["Service"](ims=ims, binding_loss=False, binding_aor=LOCAL, multi_serial=0,
                               multi_enabled=multi, stopping=False, registered=True)

    def send(text):
        transcript.append("sip " + text)
        if str(ports.get("packet_error")) == text.split()[1]:
            if ports.get("occurrence", 1) > 1:
                ports["occurrence"] -= 1
                return
            actions.append("unknown:" + text.split()[1])
            raise OSError("synthetic delivery")

    def read_ready(timeout):
        assert timeout == 0
        return ready.popleft() if ready else None

    def queue():
        for item in ports["items"]:
            actions.append("queue:" + encode(item))
            (ims.pending if ports.get("queue") == "pending" else ready).append(item)

    def cp(phase):
        verdict = "ok"
        if ports.get("phase") == phase:
            if "items" in ports:
                queue()
            verdict = ports.get("verdict", "ok")
        actions.append("cp:" + verdict)
        if verdict == "refused":
            raise co.MediaRefused()
        if verdict == "error":
            raise OSError("synthetic media")

    def prepare(owner):
        assert owner is ims
        transcript.append("prepare")
        cp("prepare")

    def start(owner, remote, port, *, body, incoming):
        nonlocal starts
        assert owner is ims and incoming
        starts += 1
        transcript.append(f"start {remote} {port} {body}")
        cp("start" if starts == 1 else "update")

    def call_list(number, state, incoming=False):
        assert state is None or incoming
        transcript.append("clear" if state is None else f"list {state} {number}")

    def check():
        if not events:
            return
        word = events[0]
        if word in ("lost", "stopping", "rejected"):
            actions.append(events.popleft())
            if word == "lost":
                service.registered = False
                raise scope["SessionLost"]("synthetic loss")
            if word == "stopping":
                service.stopping = True
            if word == "rejected":
                service.binding_loss = word

    def take(*kinds):
        if events and events[0] in kinds:
            word = events.popleft()
            if word == "answer" and ports.get("phase") == "before":
                queue()
            actions.append(word)
            return word, "@17 +000" if word == "call" else ""

    def read(session, timeout):
        nonlocal now
        assert session is ims
        if session.pending:
            return session.receive(timeout)
        assert events, name
        item = events[0]
        if isinstance(item, int):
            now = events.popleft()
            actions.append(f"tick:{now}")
        elif " " in item:
            actions.append("packet:" + encode(item))
            return events.popleft()

    def wall():
        if ports.get("clock_fault"):
            raise OSError("synthetic clock")
        return now / 1000

    def observation(*args):
        diagnostics.append(" ".join(map(str, args)))

    ims._read_network = read_ready
    ims.answer = send
    ims.send = lambda text: transcript.append("bye " + text)
    ims.request = lambda text, timeout: ims.send(text)
    service.check_session = check
    service.cmds = Record(poll=noop, take=take)
    service.ussi = Record(control=noop, read=read)
    co.call_list = call_list
    co.media_start = start
    co.incoming_prepare = prepare
    co.media_stop = lambda **kwargs: transcript.append("stop")
    co.modem = lambda cmd, data: transcript.append("reset" if (cmd, data) == ("1612", "00") else "unexpected")
    co.MediaRefused = type("MediaRefused", (Exception,), {})
    def clock():
        return now / 1000

    scope.update(random=Record(getrandbits=lambda bits: 1, randint=lambda a, b: 101),
                 time=Record(monotonic_ns=lambda: now * 1_000_000, monotonic=clock, time=wall,
                             CLOCK_BOOTTIME=7, clock_gettime_ns=lambda kind: now * 1_000_000),
                 elapsed=clock, RING_MAX=120, log=observation, idle_observation=observation,
                 say=lambda text: transcript.append("say " + text))
    lines = set()
    main = service.incoming.__code__
    leg = scope["_Leg"].__init__.__code__

    def trace(frame, event, arg):
        code = frame.f_code
        if event == "call" and code is service.reply.__code__ and not transcript:
            transcript.append("identity " + frame.f_back.f_locals["local_identity"])
        if event == "call" and code is leg and frame.f_back.f_code is main:
            fields = frame.f_locals
            for key in ("invite", "answer", "number", "identity", "local_sdp", "remote_sdp", "tag"):
                transcript.append("handoff " + fields[key])
            for pair in frame.f_back.f_locals["early_replies"]:
                transcript.extend("cache " + text for text in pair)
        if code is main or code.co_qualname.startswith(main.co_qualname + "."):
            if event == "line":
                lines.add(frame.f_lineno)
            return trace

    error = "ok"
    sys.settrace(trace)
    try:
        service.incoming(invite)
    except (scope["SessionLost"], scope["Stop"], OSError, co.MediaRefused) as exc:
        error = type(exc).__name__
    finally:
        sys.settrace(None)
    assert not events and not ready, name
    transcript.extend("idle " + text for text in ims.pending)
    transcript.extend((f"version {ims.sdp_ver}", "exit " + error))
    print(name, int(multi), encode(invite), ",".join(actions) or "-",
          ",".join(map(encode, transcript)), ",".join(map(str, sorted(lines))),
          ",".join(map(encode, diagnostics)) or "-")
    return lines


if __name__ == "__main__":
    root = Path(sys.argv[1])
    namespace = source(root)
    covered = set()
    for scenario in cases():
        covered.update(one(namespace, int(sys.argv[2]), *scenario))
    missing = code_lines(namespace["incoming"].__code__) - covered
    assert not missing, sorted(missing)
    print("Service.incoming", "executable", len(covered), "missing", len(missing), file=sys.stderr)
