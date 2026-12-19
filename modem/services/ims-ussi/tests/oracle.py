"""Produce a synthetic, in-memory trace from the original protocol functions.

Never import the worker module. Construct only AST-selected protocol definitions
and replace all external resources with deterministic in-memory test doubles.
"""
import ast
import base64
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path
from types import SimpleNamespace
from xml.sax.saxutils import escape


def definitions(path, wanted, context, service_reply=False):
    selected = []
    for node in ast.parse(path.read_text(encoding="utf-8")).body:
        if isinstance(node, (ast.ClassDef, ast.FunctionDef)) and node.name in wanted:
            selected.append(node)
        if service_reply:
            if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name):
                if node.targets[0].id.startswith("USSI_"):
                    selected.append(node)
            if isinstance(node, ast.ClassDef) and node.name == "Service":
                selected.extend(n for n in node.body if isinstance(n, ast.FunctionDef) and n.name == "reply")
    exec(compile(ast.Module(selected, type_ignores=[]), path.name, "exec"), context)
    return SimpleNamespace(**context)


def emit(op, *values):
    print(op, *(str(s).encode().hex() for s in values))


class Entropy:
    def __init__(self):
        self.counter = 0

    def token_hex(self, size):
        if size == 8:
            return f"{cookie:016x}"
        result = bytes((i ^ (i >> 8)) & 255 for i in range(self.counter + 1, self.counter + size + 1))
        self.counter += size
        return result.hex()

    def randbits(self, bits):
        assert bits == 31
        return int(self.token_hex(4), 16) & 0x7fffffff


root = Path(sys.argv[1]) / sys.argv[2]
sip = definitions(root / "ims.py", {"headers", "header", "status", "transaction_key", "matches_response"}, {"re": re})
out = []
cookie = 11
clock = 1000
config = {"ussi_by_plmn": {"test": "online"}}
u = definitions(root / "a22x_ims.py",
                {"UssiDialog", "UssiDialogs", "ussi_encode", "ussi_xml", "ussi_read", "ussi_one",
                 "ussi_tag", "ussi_content", "ussi_branch", "_unquoted_parts", "body_of"},
                dict(re=re, USSD_XML=ET, ussd_escape=escape, base64=base64, I_=sip,
                     secrets=Entropy(), elapsed=lambda: clock / 1000, co=SimpleNamespace(M=config),
                     say=lambda *args: out.append(("event", " ".join(args)))), service_reply=True)


class Mock:
    me = "2001:db8::1"
    pcscf = "2001:db8::2"
    dom = "ims.example.test"
    identity = "sip:user@example.test"
    pc = 5070
    p_ps = 5060
    home_plmn = "test"
    routes = ["<sip:initial.example.test;lr>"]
    server = "test-agreement"

    def contact(self):
        return "<sip:user@[2001:db8::1]:5070>"

    def send(self, value):
        out.append(("send", value))

    def answer(self, value):
        out.append(("answer", value))

    def receive(self, timeout):
        return self.packet


service = SimpleNamespace(ims=Mock(), cmds=SimpleNamespace(queue=[]), usable=lambda: True, binding_loss=False)
service.reply = lambda *a: u.reply(service, *a)
owner = u.UssiDialogs(service)


def check():
    for kind, data in out:
        emit(kind, data)
    out.clear()
    deadline = round(owner.active.deadline * 1000) if owner.active else "-"
    emit("check", deadline, clock, 45000, round(owner.timeout(45) * 1000))


def register(mode="online"):
    global cookie
    cookie += 1
    config["ussi_by_plmn"]["test"] = mode
    emit("registered", cookie, mode)
    owner.registered()
    check()


def reset(withdraw=False):
    emit("reset", int(withdraw))
    owner.reset(withdraw=withdraw)
    check()


def advance(delta):
    global clock
    clock += delta
    emit("expire", clock)
    owner.expire()
    check()


def control(*lines, voice=False, usable=True):
    emit("control", clock, int(usable), int(voice), *lines)
    service.cmds.queue = [("ussi", s) for s in lines]
    service.binding_loss = not usable
    owner.control(in_call=voice)
    service.binding_loss = False
    check()


def cmd(token, action="start", value="*123#", wait=20000):
    prefix = f"{action} {cookie:016x} {token:016x}"
    return prefix if action == "cancel" else f"{prefix} {clock + wait} {u.ussi_encode(value)}"


def receive(packet):
    service.ims.packet = packet
    consumed = owner.read(service.ims, 0) is None
    emit("receive", clock, packet, int(consumed))
    check()


mime = "application/vnd.3gpp.ussd+xml"
sdp = "v=0\r\nm=audio 0 RTP/AVP 96\r\na=inactive\r\n"
offer = ('Contact: Bob <sip:remote@ims.example.test>;audio\r\n'
         'Record-Route: "Edge, west" <sip:west.example.test;lr>, <sip:east.example.test;lr>\r\n'
         'Record-Route: <sip:local.example.test;lr>\r\n'
         'Recv-Info: ignored,g.3gpp.ussd\r\nContent-Type: application/sdp; charset=utf-8\r\n')


def response(request, status=200, tag="peer", extra=offer, body=sdp):
    h = lambda name: sip.header(request, name)
    to = h("To")
    if ";tag=" not in to and tag:
        to += ";tag=" + tag
    return (f'SIP/2.0 {status} Test\r\nVia: {h("Via")};received=2001:db8::2\r\n'
            f'Call-ID: {h("Call-ID")}\r\nFrom: {h("From")}\r\nTo: {to}\r\nCSeq: {h("CSeq")}\r\n'
            f'{extra}Content-Length: {len(body.encode())}\r\n\r\n{body}')


def incoming(dialog, method, seq, body="", extra="Info-Package: g.3gpp.ussd\r\n", kind=mime):
    return (f'{method} sip:user@example.test SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2];branch=z9hG4bK{seq}\r\n'
            f'From: {dialog.remote}\r\nTo: {dialog.local}\r\nCall-ID: {dialog.cid}\r\n'
            f'CSeq: {seq} {method}\r\n{extra}Content-Type: {kind}\r\nContent-Length: {len(body.encode())}\r\n\r\n{body}')


def begin(token):
    control(cmd(token))
    dialog = owner.active
    assert dialog
    receive(response(dialog.invite))
    return dialog


def xml_cases():
    values = ["", "1", "&<>\"'", "Тест\n🦀", "x" * 182, "x" * 183, "🦀" * 182,
              "\t", "\r", "\x00", "\x0b", "\x1f", "\x7f", "\ufffe", "\uffff"]
    for value in values:
        try:
            expected = u.ussi_xml(value)
        except ValueError:
            expected = ""
        emit("text", value, expected)
    for code in range(7):
        try:
            expected = u.ussi_xml(code=code)
        except ValueError:
            expected = ""
        emit("error", code, expected)

    doc = lambda x: "<ussd-data>" + x + "</ussd-data>"
    text = lambda x: "<ussd-string>" + x + "</ussd-string>"
    documents = ["", "<", "<other/>", "<ussd-data/>", "<!DOCTYPE a><ussd-data/>",
                 "<ussd-data xmlns='urn:test'><ussd-string>1</ussd-string></ussd-data>",
                 "<ussd-data><ussd-string>1</ussd-string></ussd-data>trailing",
                 doc(text("yes") + "<language>uk</language>"),
                 doc(text("yes") + "<language>en-US</language>"),
                 doc(text("yes") + "<language>abcdefghi</language>"),
                 doc(text("yes") + "<language>u</language>"),
                 doc(text("yes") + "<language>ab</language><language>uk</language>"),
                 doc("<extension>" + text("ignore") + "</extension>" + text("result")),
                 doc("<other xmlns='urn:ignore'>" + text("hidden") + "</other>"),
                 doc(text("a") + text("b")), doc("<ussd-string/>"), doc(text("<nested/>")),
                 doc(text("A<!-- gap -->B<?x test?>C<![CDATA[<D>]]>")),
                 doc(text("A&amp;B&lt;&#x41;&#65;&gt;&quot;&apos;")),
                 doc(text("Ж" * 1024)), doc(text("Ж" * 1025)),
                 doc(text("Ж" * 1025) + "<error-code>2</error-code>"),
                 doc(text("raw\r\ntext\r")), doc(text("&#13;")), doc(text("&#x0;")),
                 doc(text("\ufffd")), doc(text("&#65533;")), doc(text("&nope;")),
                 doc("<!--<!ENTITY-->" + text("yes")), doc(text("a" * 8200))]
    for code in ["1", "2", "3", "4", "0", " -1 ", "+0000000004", "2345678901", "00000000001", "", "2x", "+", "2.0"]:
        documents.append(doc(f"<error-code>{code}</error-code>"))
    for data in documents:
        try:
            result, code = u.ussi_read(data)
            emit("read", data, "text" if code is None else "error", result if code is None else code)
        except ValueError:
            emit("read", data, "invalid", "")


def reader_cases():
    current = service.ims
    other = Mock()

    def report(operation, inputs, result="-"):
        effects = ",".join(k + "=" + value.encode().hex() for k, value in out) or "-"
        out.clear()
        until = round(owner.active.deadline * 1000) if owner.active else "-"
        print(operation, inputs, result, until, effects, sep="\t")

    def read(packet, source=1, voice=0, until=1100, usable=True, error=False, cid="voice", timeout=350):
        source_ims = current if source == 1 else other
        owner.ended_invites.clear()
        service.usable = lambda: usable

        def late_receive(text):
            out.append(("late", text))
            if error:
                raise OSError()

        if voice:
            dialog = SimpleNamespace(ims=current if voice==1 else other, until=until / 1000,
                                     receive=late_receive)
            owner.ended_invites[cid] = dialog

        def receive(wait):
            out.append(("wait", str(round(wait * 1000))))
            if packet == "!":
                raise OSError()
            return packet

        source_ims.receive = receive
        data = [source, voice, until, int(usable), int(error), cid.encode().hex(),
                timeout, "-" if packet is None else packet.encode().hex()]
        try:
            returned = owner.read(source_ims, timeout / 1000)
            result = "-" if returned is None else "text-" + returned.encode().hex()
        except OSError:
            result = "error"
        report("read", ",".join(map(str, data)), result)

    def start(token):
        owner.ended_invites.clear()
        service.usable = lambda: True
        line = cmd(token)
        service.cmds.queue = [("ussi", line)]
        owner.control(in_call=False)
        report("control", line.encode().hex())

    report("new", "-")
    start(1)
    late = "SIP/2.0 180 Trying\r\nCall-ID: voice\r\n\r\n"
    read(None)
    read("")
    read("!")
    read(late)
    read("OPTIONS sip:item@invalid SIP/2.0\r\nCall-ID: voice\r\n\r\n", voice=1)
    read(late.replace("voice","other"), voice=1)
    read(late, voice=1)
    read(late, voice=1, until=1000)
    read(late, voice=1, until=999)
    read(late, voice=1, usable=False)
    read(late, voice=1, error=True)
    read(late, voice=2)
    read(late, source=2, voice=2)
    read(late, source=2, voice=1)
    owner.ended_invites.clear()
    owner.registered()
    report("registered", str(cookie))
    start(2)
    dialog = owner.active
    ok = response(dialog.invite)
    read(ok, source=2)
    read(ok.replace("Call-ID:", "i:"))
    read(ok, voice=1, cid=dialog.cid)
    read(ok, voice=1, cid=dialog.cid, error=True)
    read(ok, voice=1, cid=dialog.cid, until=1000)
    read(ok, voice=1, cid=dialog.cid, usable=False)
    read(ok)
    read(late, voice=1)
    read(late)
    read(incoming(dialog,"INFO",3,u.ussi_xml("test")),source=2)
    read(incoming(dialog,"INFO",3,u.ussi_xml("test")))
    bye = incoming(dialog,"BYE",4,u.ussi_xml("finished"))
    read(bye)
    read(bye, source=2)
    read(bye)
    read(late.replace("voice", "ordinary"))
    start(3)
    current_invite = owner.active.invite
    read(bye)
    read(response(current_invite))
    mismatched = incoming(owner.active,"INFO",1,u.ussi_xml("status"))
    read(mismatched.replace("Call-ID: ", "Call-ID: "+owner.active.cid+"\r\nCall-ID: "))
    read(late, voice=1, timeout=0)


if sys.argv[3:] == ["reader"]:
    reader_cases()
    raise SystemExit(0)

xml_cases()
control(cmd(1))
register("disabled")
control(cmd(1))
register()
control("bad", "start x not-a-token", "start 0000000000000001 0000000000000002 9000 Kg==")
control(cmd(1, "start", "bad"), cmd(1, wait=0), cmd(1, wait=31001), cmd(1), usable=False)
control(cmd(1, "start", "bad"), cmd(1, wait=0), cmd(1, wait=31001))
control(cmd(1), voice=True)
control(cmd(1), cmd(1, "cancel"))
control(cmd(1))
first = owner.active
control(cmd(1), cmd(2))
receive("OPTIONS sip:other SIP/2.0\r\nCall-ID: unrelated\r\n\r\n")
receive(response(first.invite, 180).replace(first.branch, "unrelated"))
receive(response(first.invite, 183))
receive(response(first.invite, 200).replace(first.local_tag, "unrelated"))
receive(response(first.invite, 200).replace(first.branch, "unrelated"))
receive(response(first.invite, 200))
receive(response(first.invite, 200))
receive(response(first.invite, 200, tag="second"))
receive(response(first.invite, 200, tag="second"))
receive(incoming(first, "ACK", 1))
receive(incoming(first, "INFO", 2).replace("tag=peer", "tag=unexpected"))
receive(incoming(first, "INFO", 3).replace("3 INFO", "3 BYE"))
receive(incoming(first, "OPTIONS", 4))
receive(incoming(first, "INFO", 5, extra=""))
receive(incoming(first, "INFO", 6, kind="application/sdp"))
receive(incoming(first, "INFO", 7, extra="Info-Package: g.3gpp.ussd\r\nContent-Disposition: render\r\n"))
menu = incoming(first, "INFO", 8, u.ussi_xml("Перше & друге <1>"))
receive(menu)
receive(menu)
receive(menu.replace("branch=z9hG4bK8", "branch=z9hG4bK9"))
receive(incoming(first, "INFO", 9, u.ussi_xml("busy")))
advance(1000)
emit("rekey")
service.ims.pc = 5071
service.ims.server = "new-agreement"
control(cmd(1, "reply", "1 & 2>"), voice=True)
info = first.info
receive(response(info, 404).replace("tag=peer", "tag=mismatch"))
receive(response(info, 180))
receive(response(info, 200))
receive(response(info, 404))
bye = incoming(first, "BYE", 10, u.ussi_xml("Готово"))
receive(bye)
receive(bye)
receive(incoming(first, "INFO", 11))
control(cmd(1))
advance(32000)
receive(bye)
control(cmd(1))
current = owner.active
control(cmd(1, "cancel"))
receive(response(current.invite, 180))
receive(response(current.invite, 180))
receive(response(current.invite, 487))
receive(response(current.invite, 200))
receive(response(current.invite, 200))
for token, code in [(2, 404), (3, 486)]:
    control(cmd(token))
    receive(response(owner.active.invite, code))
for token, extra, body in [(4, "", sdp), (5, offer, sdp + sdp), (6, offer, "m=audio 9 RTP/AVP 96"),
                           (7, offer.replace("g.3gpp.ussd", "other"), sdp)]:
    control(cmd(token))
    receive(response(owner.active.invite, extra=extra, body=body))
for token, result in [(8, u.ussi_xml(code=2)), (9, ""), (10, "<malformed>")]:
    dialog = begin(token)
    receive(incoming(dialog, "BYE", 1, result))
for token, result in [(11, u.ussi_xml(code=4)), (12, "<ussd-data><ussd-string/></ussd-data>")]:
    dialog = begin(token)
    receive(incoming(dialog, "INFO", 1, result))
dialog = begin(13)
receive(incoming(dialog, "INFO", 1, "<invalid>"))
receive(incoming(dialog, "INFO", 2, u.ussi_xml("ignored")))
receive(incoming(dialog, "BYE", 3))
dialog = begin(14)
receive(incoming(dialog, "INFO", 1, "<invalid>"))
advance(5000)
dialog = begin(15)
receive(incoming(dialog, "INFO", 1, u.ussi_xml("prompt")))
control(cmd(15, "reply", "2"))
receive(response(dialog.info, 403))
dialog = begin(16)
receive(incoming(dialog, "INFO", 1, u.ussi_xml("prompt")))
advance(120000)
dialog = begin(17)
reset(True)
register("exempt")
control(cmd(18))
receive(response(owner.active.invite, 183))
advance(20000)
control(cmd(19))
reset()
