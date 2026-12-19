"""Offline byte-for-byte differential tests against both unmodified Python modules.

Only the four pure SIP helpers used by SUBSCRIBE are compiled from ims.py.
The fake transport captures packets in memory. Random values in synthetic
requests feed the same request in Rust, without changing either implementation.
"""
import ast
import importlib.util
import math
from pathlib import Path
import re
import subprocess
import sys
import types

ROOT = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
AOR = "sip:subscriber@example.invalid"
CONTACT = "sip:unit@[2001:db8::1]:5062"
ROUTES = [" <sip:p1.example.invalid;lr> ", "<sip:p2.example.invalid;lr>"]
SERVER = "test-protocol;mode=test"
NS = 1_000_000_000
sys.dont_write_bytecode = True


def module(folder, name):
    spec = importlib.util.spec_from_file_location(name, folder / f"{name}.py")
    result = importlib.util.module_from_spec(spec)
    sys.modules[name] = result
    spec.loader.exec_module(result)
    return result


def baseline(directory):
    folder = ROOT / directory
    helpers = {"header", "headers", "matches_response", "status"}
    source = folder / "ims.py"
    tree = ast.parse(source.read_bytes(), filename=str(source))
    pure = [n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name in helpers]
    assert len(pure) == len(helpers)
    ims = sys.modules["ims"] = types.ModuleType("ims")
    ims.re = re
    exec(compile(ast.Module(body=pure, type_ignores=[]), str(source), "exec"), vars(ims))
    module(folder, "reginfo")
    return module(folder, "reg_event")


def hexed(value):
    return value.encode("utf-8").hex()


def xml(version, event="registered", scope="full", contact=CONTACT, aor=AOR):
    active = event in ("created", "registered", "refreshed")
    state = "active" if active else "terminated"
    return (f'<reginfo xmlns="urn:ietf:params:xml:ns:reginfo" version="{version}" state="{scope}">'
            f'<registration id="row" aor="{aor}" state="{state}">'
            f'<contact id="unit" state="{state}" event="{event}">'
            f'<uri>{contact}</uri></contact></registration></reginfo>')


class Mock:
    me = "2001:db8::1"
    ps = 5062

    def __init__(self, life, routes, server):
        self.voice_policy = types.SimpleNamespace(subscription=life)
        self.server = server
        self.routes = routes
        self.log = []
        self.failure = ""
        self.registration_observer = self.log.append

    def contact(self):
        return f"Unit <{CONTACT}>;test=1"

    def send(self, packet):
        self.log.append("send " + packet)
        if self.failure == "send":
            raise OSError("test send")

    def answer(self, packet):
        self.log.append("answer " + packet)
        if self.failure == "answer":
            raise OSError("test answer")


class Scenario:
    def __init__(self, suite, life=3600, routes=ROUTES, server=SERVER):
        self.mod, self.slot, self.rows = suite
        self.io = io = Mock(life, routes, server)
        self.sub = self.mod.Subscription(io, AOR, observe=io.log.append)
        self.rows.append(["new", self.slot, life, hexed(AOR), hexed(io.contact()), hexed(io.me),
                          io.ps, hexed(server), *map(hexed, routes)])
        self.last = -1
        self.step("tick", 0)

    def step(self, op, now, packet="", fail=""):
        assert self.last <= now
        self.last = now
        sub, io = self.sub, self.io
        before = sub.pending
        io.log.clear()
        io.failure = fail
        if op == "handle":
            handled = str(sub.handle(packet, now)).lower()
        else:
            getattr(sub, op)(now)
            handled = ""
        random = ""
        for action in io.log:
            if action.startswith("send ") and action[5:] != before:
                sent = action[5:]
                header = self.mod.header
                param = self.mod.param
                if header(sent, "CSeq") == "1 SUBSCRIBE":
                    random += header(sent, "Call-ID").split("@")[0]
                    random += param(header(sent, "From"), "tag")
                random += param(header(sent, "Via"), "branch").removeprefix("z9hG4bK")
        deadline = round(sub.deadline * NS) if math.isfinite(sub.deadline) else ""
        self.rows.append([op, round(now * NS), random, fail, hexed(packet), handled,
                          deadline, sub.direction, sub.loss_event or "", *map(hexed, io.log)])
        sub.loss_event = None

    def final(self, now, code=200, expires=300, tag="peer", extra="", branch=None, compact=False):
        request = self.sub.pending
        assert request
        via = self.mod.header(request, "Via")
        if branch is not None:
            via = f"SIP/2.0/UDP [2001:db8::1];branch={branch}"
        lines = [f"SIP/2.0 {code} Test", ("v: " if compact else "Via: ") + via,
                 ("i: " if compact else "Call-ID: ") + self.sub.call_id,
                 f"To: <{AOR}>;tag={tag}", "CSeq: " + self.mod.header(request, "CSeq")]
        if expires is not None:
            lines.append(f"Expires: {expires}")
        if extra:
            lines.append(extra)
        self.step("handle", now, "\r\n".join(lines + ["", ""]))

    def notify(self, now, seq=1, state="active;expires=120", body="", event="reg",
               peer="peer", local=None, call_id=None, contact="<sip:registrar.example.invalid>",
               media="application/reginfo+xml", length="auto", via=None, extra="", compact=False,
               fail=""):
        names = {"To": "t", "From": "f", "Via": "v", "Call-ID": "i", "Event": "o",
                 "Contact": "m", "Content-Type": "c", "Content-Length": "l"} if compact else {}
        lines = ["NOTIFY sip:unit@example.invalid SIP/2.0"]

        def field(name, value):
            if value is not None:
                lines.append(f"{names.get(name, name)}: {value}")

        field("Via", via or f"SIP/2.0/UDP peer.example.invalid;branch=branch{seq}")
        field("From", "<sip:registrar.example.invalid;tag=inner>;tag=" + peer)
        field("To", f"<{AOR}>;tag=" + (self.sub.local_tag if local is None else local))
        field("Call-ID", self.sub.call_id if call_id is None else call_id)
        field("CSeq", f"{seq} NOTIFY")
        field("Event", event)
        field("Subscription-State", state)
        field("Contact", contact)
        field("Content-Type", media)
        field("Content-Length", len(body.encode()) if length == "auto" else length)
        if extra:
            lines.append(extra)
        packet = "\r\n".join(lines + ["", body])
        self.step("handle", now, packet, fail)
        return packet


def run_cases(suite):
    # Retransmission bytes and Timer F, then exponential backoff to its cap.
    case = Scenario(suite, life=59, routes=[], server="")
    for t in (0.25, 0.5, 1.5, 3.5, 7.5, 11.5, 31.75, 32, 61.75):
        case.step("tick", t)
    for _ in range(7):
        t = case.sub.deadline
        case.step("tick", t)
        case.step("tick", t + 32)
    case.step("close", case.last)
    for life in (60, 604800, 604801, None):
        case = Scenario(suite, life=life)
        case.step("tick", 0.5, fail="send")
        case.step("tick", 30.5)
        case.step("close", 31)

    # Ignore unrelated SIP traffic. A mismatched final cannot stop Timer F.
    case = Scenario(suite, routes=["<sip:strict.example.invalid>", *ROUTES])
    case.step("handle", 0, "MESSAGE sip:unit@example.invalid SIP/2.0\r\n\r\n")
    case.step("handle", 0, "SIP/2.0 200 Test\r\nCSeq: 1 SUBSCRIBE\r\n\r\n")
    case.notify(0, event="presence")
    case.final(0, 100)
    case.final(0, 202, branch="other")
    case.step("tick", 0.5)
    early = case.notify(1, compact=True, body=xml(1), state="ACTIVE;expires=80",
                        extra="Via: second\r\nv: third\r\nRecord-Route: <sip:strict.example.invalid>, <sip:hop.example.invalid;lr>")
    case.final(2, 202, tag="fork", expires=3, compact=True)
    case.step("handle", 3, early)
    case.notify(4, seq=2, body=xml(2, "refreshed", "partial"), state="active;expires=999")
    case.step("tick", case.sub.deadline)
    case.final(case.last + 1, expires=90)
    case.notify(case.last + 1, seq=3, state="active;expires=90")
    case.step("close", case.last + 1)
    case.step("close", case.last + 1)
    case.step("tick", case.last + 100)

    # Shortening by the final response, lease caps, early and late refresh.
    for route in (";LR", ";lr=on", ";lr?query=test", ";lr-extra"):
        case = Scenario(suite, routes=[f"<sip:hop.example.invalid{route}>"])
        case.notify(1, state="active;expires=7200", body=xml(1))
        case.final(2, expires=1800)
        case.step("tick", case.sub.deadline)
        case.final(case.last + 1, expires=3600)
        case.notify(case.last + 1, seq=2, state="active;expires=0")
        case.step("tick", case.sub.deadline)
        case.step("tick", case.sub.deadline)
        case.notify(case.last + 1, state="active;expires=1")
        case.final(case.last, expires=None)
        case.step("tick", case.sub.deadline)
        case.step("close", case.last, fail="send")

    # Malformed datagrams and ambiguous singleton fields cannot change authority.
    case = Scenario(suite)
    case.final(1)
    for kwargs in (dict(peer=""), dict(local="bad"), dict(call_id="other"), dict(event="reg;id=a"),
                   dict(seq="-1"), dict(seq="2147483648"), dict(seq="00000000001"),
                   dict(state="other"), dict(contact=None), dict(contact="sips:bad"),
                   dict(body="é", length=1), dict(length="abc"), dict(length=-1),
                   dict(extra="Record-Route: <sips:bad>"), dict(extra="Record-Route: sip:ok, "),
                   dict(body="x", media=None), dict(body="x", media="text/plain")):
        case.notify(2, **kwargs)
    for name in ("i", "f", "t", "CSeq", "o", "Subscription-State", "c", "l"):
        case.notify(2, extra=name + ": duplicate")
    first = case.notify(3, body="é", media="Application/RegInfo+XML; charset=utf-8",
                        event=" Reg ;class=1", length=None, compact=True, fail="answer")
    case.step("handle", 3, first)
    case.notify(4, seq=1, via="SIP/2.0/UDP peer;branch=other")
    case.notify(4, seq=2, peer="wrong")
    case.notify(4, seq=2, body=xml(1))
    case.step("handle", 35, first)

    # Version gaps require a new full inventory, including before the final.
    for early in (False, True):
        case = Scenario(suite)
        if not early:
            case.final(1)
        case.notify(2, body=xml(3, scope="partial"))
        if early:
            case.final(3, expires=3600)
        case.step("tick", 7)
        case.final(8, expires=120)
        case.notify(9, seq=2, body=xml(4))
        case.notify(10, seq=3, body=xml(5, "expired", "partial"))
        case.notify(11, seq=4, body=xml(6, "registered"))
        case.notify(12, seq=5, body=xml(7, "rejected"), state="pending;expires=90")
        case.notify(13, seq=6, body=xml(8, "deactivated"))
        case.notify(14, seq=7, body=xml(9, "deactivated"))
        case.notify(15, seq=8, body=xml(10))
        case.notify(16, seq=9, body=xml(11, "unregistered"))
        case.notify(17, seq=10, body=xml(11, "registered"))
        case.notify(18, seq=11, body=xml(12, "rejected"))
        case.step("close", 18)

    # Profile messages are structural, once per change, with no peer values.
    case = Scenario(suite)
    case.final(1)
    for i, peer in enumerate((CONTACT + ";transport=udp", CONTACT + ";transport=udp",
                              "sip:else@example.invalid", CONTACT, "sip:else@example.invalid"), 1):
        case.notify(2 + i, seq=i, body=xml(i, contact=peer))

    # Permanent failures, minimum grants, Retry-After, missing NOTIFY and very short leases.
    for code in (403, 405, 489, 501, 404, 481, 503, 604):
        case = Scenario(suite)
        case.final(1, code, extra="Retry-After: 65;remark=x")
        case.step("tick", 66)
    for minimum in ("0", "1800", "7200", "2147483647", "2147483648", "invalid"):
        case = Scenario(suite)
        case.final(1, 423, extra="Min-Expires: " + minimum)
        case.step("tick", case.sub.deadline)
    for grant in (None, 0, 1, 2, 3600, "bad"):
        case = Scenario(suite)
        case.final(1, expires=grant)
        case.step("tick", case.sub.deadline)
    case = Scenario(suite)
    case.notify(1, state="active")
    case.final(2, expires=None)
    case.step("tick", case.sub.deadline)
    case = Scenario(suite)
    case.final(1, expires=None)
    case.notify(2, state="active")

    for code in (403, 404, 405, 410, 416, 423, 480, 481, 482, 483, 484, 485, 489, 500, 501, 503, 604):
        case = Scenario(suite)
        case.final(1, expires=120)
        case.notify(2, state="active;expires=120", body=xml(1))
        case.step("tick", case.sub.deadline)
        case.final(case.last + 1, code, extra="Retry-After: 11;duration=30\r\nMin-Expires: 7200")
        if math.isfinite(case.sub.deadline):
            case.step("tick", case.sub.deadline)

    # Accepted terminal transactions remain answerable across dialog reset.
    for reason in ("rejected", "noresource", "invariant", "timeout", "deactivated", "probation", "other"):
        case = Scenario(suite)
        packet = case.notify(1, state=f"terminated;reason={reason};retry-after=65",
                             contact=None, body=xml(1, "deactivated"))
        case.step("handle", 1.5, packet)
        if reason in ("timeout", "deactivated"):
            case.step("tick", 2)
            case.notify(3, body=xml(1, "deactivated"))
            case.notify(4, seq=2, body=xml(2))
            case.notify(5, seq=3, body=xml(3, "rejected"))
        case.step("handle", 33, packet)

    case = Scenario(suite)
    case.final(1)
    first = case.notify(2, seq=0)
    second = case.notify(2, seq=1)
    for i in range(2, 65):
        case.notify(2, seq=i)
    case.step("handle", 3, first)
    case.step("handle", 3, second)
    case.step("close", 4)
    case.step("handle", 5, second)
    case.step("handle", 34, second)


def main():
    rows = []
    for slot, path in enumerate(("a22x-volte", "a22x-volte2"), 1):
        start = len(rows)
        run_cases((baseline(path), slot, rows))
        current = rows[start:]
        print(path, sum(row[0] == "new" for row in current), "sessions,",
              sum(row[0] != "new" for row in current), "steps", flush=True)
    payload = "".join("\t".join(map(str, row)) + "\n" for row in rows)
    command = sys.argv[1:] or ["cargo", "run", "--offline", "--locked", "--example", "differential", "-j1"]
    subprocess.run(command, input=payload, text=True, check=True)


if __name__ == "__main__":
    main()
