"""Direct synthetic Ims method calls. Outputs contain only generated fixtures."""
import ast
from collections import OrderedDict, deque
import ipaddress
from pathlib import Path
import re
from types import SimpleNamespace

BASE = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
FUNCTIONS = {
    "header", "headers", "matches_response", "status", "_withdrawal_head",
    "_contact_endpoint", "binding_lifetime", "subscription_packet", "transaction_key"
}
METHODS = {
    "contact", "_registered_device", "_register", "_accepted", "initial_response",
    "_defer_request", "queued_cancel", "receive", "request", "read_timeout", "retire",
    "_paths", "read_sockets", "_remember", "_read_network", "send", "answer", "has_pending",
    "start_refresh", "poll_refresh", "cancel_refresh", "stop_refresh"
}
SECOND = 10**9
DOMAIN = "ims.mnc001.mcc001.3gppnetwork.org"
LOCAL = "2001:db8::1"
CONTACT = "<sip:local@[2001:db8::1]:5062>"
FALLBACK = "sip:local@" + DOMAIN


def load(lane):
    path = BASE / ("a22x-volte" + ("" if lane == 1 else "2")) / "ims.py"
    nodes = []
    for node in ast.parse(path.read_bytes()).body:
        if isinstance(node, ast.FunctionDef) and node.name in FUNCTIONS:
            nodes.append(node)
        if isinstance(node, ast.ClassDef) and node.name == "Ims":
            node.body = [f for f in node.body if isinstance(f, ast.FunctionDef) and f.name in METHODS]
            assert {f.name for f in node.body} == METHODS
            nodes.append(node)
        if isinstance(node, ast.Assign) and getattr(node.targets[0], "id", None) == "MMTEL_ICSI":
            nodes.append(node)
    assert {node.name for node in nodes if isinstance(node, ast.FunctionDef)} == FUNCTIONS
    scope = dict(ipaddress=ipaddress, re=re, socket=SimpleNamespace(timeout=TimeoutError),
                 select=SimpleNamespace(), time=Clock(), random=SimpleNamespace(getrandbits=lambda n: 0xabc))
    exec(compile(ast.Module(body=nodes, type_ignores=[]), str(path), "exec"), scope)
    return scope


def pack(values):
    return ",".join(str(v).encode().hex() for v in values)


def emit(symbol, scenario, values, steps):
    if not symbol.startswith("_withdrawal"):
        symbol = "Ims." + symbol
    print(lane, symbol, scenario, pack(values), pack(steps), sep="\t")


def message(method="INVITE", call="call", seq=1, branch="key", code=0, transport="UDP"):
    start = f"SIP/2.0 {code} Test" if code else f"{method} sip:b@example.invalid SIP/2.0"
    extra = "Event: reg\r\n" if method == "NOTIFY" else ""
    return (f"{start}\r\nVia: SIP/2.0/{transport} host;branch={branch}\r\nCall-ID: {call}\r\n"
            f"CSeq: {seq} {method}\r\n{extra}Content-Length: 0\r\n\r\n")


class Clock:
    CLOCK_BOOTTIME = 1
    now = 0

    def monotonic(self):
        return self.now / SECOND

    def clock_gettime(self, _):
        return self.monotonic()


class Source:
    """Closed in-memory source. No socket implementation is imported."""

    def __init__(self, path, events, items=(), buffered=False, tcp=None):
        self.path, self.events = path, events
        self.items = deque(items)
        self.has_data, self.tcp = buffered, tcp
        self.esp = self

    def close(self):
        self.events.append(f"release {self.path}")

    def buffered(self):
        self.events.append(f"buffered {self.path}")
        return self.has_data

    def readers(self):
        self.events.append(f"readers {self.path}")
        return [self.path*10, self.path*10+1]

    def stream(self):
        return self if self.tcp else None

    def send(self, text):
        self.events.append(f"send {self.path} {text}")

    def answer(self, text, _):
        if self.tcp == "live":
            self.events.append(f"stream {self.path} {text}")
            return True
        return False

    def recv(self, seconds):
        self.events.append(f"read {self.path} {round(seconds*SECOND)}")
        item = self.items.popleft() if self.items else None
        if seconds:
            p["time"].now += 250_000_000 if item else round(seconds*SECOND)
        return (None, item) if item else None


def actor(path):
    ua = p["Ims"]()
    ua.protected_path = lambda: path
    ua.pending, ua.old_paths, ua.transactions = deque(maxlen=32), {}, OrderedDict()
    ua.esp, ua.refresh_exchange, ua.reg_handler = path, None, None
    ua.me, ua.ps, ua.imsi, ua.impu = LOCAL, 5062, "local", FALLBACK
    ua.dom, ua.call, ua.tag, ua.cseq = DOMAIN, "reg@example.invalid", "12", 0
    return ua


def standalone(source, dialog=False):
    ua = actor(source)
    if not dialog:
        del ua.transactions
    ua.spi_c = ua.spi_s = ua.p_spi_s = ua.pc = ua.p_ps = None
    ua.esp = SimpleNamespace(
        send=lambda _path, _src, _dst, payload: source.send(payload.decode()),
        recv=lambda _refs, budget: source.recv(budget))
    return ua


def first_identity(ua, response):
    """The Python service looked for a tel URI first. The Rust one names itself
    with the first identity, as stock does. Everything else has to agree."""
    first = re.search(r"P-Associated-URI: <([^>]*)>", response)
    return first[1] if first and ua.identity.startswith("tel:") else ua.identity


def projection_cases():
    for index, (home, prefix, domain, peer) in enumerate([
        ("00101", True, DOMAIN, 2), ("001001", True, DOMAIN, 3),
        ("00101", False, DOMAIN, 2), ("00101", True, DOMAIN, 4),
        ("00102", True, DOMAIN, 2), ("", True, DOMAIN, 2), ("00a01", True, DOMAIN, 2),
        ("00101", True, "other.invalid", 2),
    ]):
        ua = actor(None)
        ua.dom, ua.home_plmn = domain, home
        ua.pcscf, ua.proxies = peer, [2, 3]
        ua.imsi = SimpleNamespace(startswith=lambda value: value == home and prefix)
        emit("_registered_device", index, [home, int(prefix), domain, peer], [ua._registered_device()])

    for index, (port, expires, override) in enumerate([
        (5060, 7200, ""), (5062, 0, CONTACT), (5062, 300, ""), (5062, 100, CONTACT+";+sip.instance")
    ]):
        ua = actor(None)
        try:
            # Empty placeholders only. Compare the public projection, without
            # any credential, equipment or owner-only extension fields.
            text = ua._register(port, "", "", expires, override or None)
            public = "\r\n".join(line for line in text.split("\r\n") if not line.startswith("Authorization:"))
            outcome = ["public " + public]
        except ValueError:
            outcome = ["invalid"]
        emit("_register", index, [port, expires, override], [*outcome, f"sequence {ua.cseq}"])

    for index, (code, expires, fields, override) in enumerate([
        (200, 7200, "", ""),
        (200, 7200, "P-Associated-URI: <sip:default@x.invalid>\r\n", ""),
        (200, 7200, "P-Associated-URI: <sip:first@x.invalid>, <tel:test>\r\n"
                    "Service-Route: <sip:a.invalid>, <sip:b.invalid>\r\nService-Route: <sip:c.invalid>\r\n", ""),
        (200, 0, "", ""),
        (200, 0, f"Contact: {CONTACT};expires=0\r\n", CONTACT),
        (200, 0, f"Contact: {CONTACT};expires=2\r\n", ""),
        (200, 0, "Contact: <sip:other@[2001:db8::2]:5062>;expires=4\r\n", CONTACT),
        (200, 0, "Expires: 1\r\nExpires: 0\r\n", CONTACT),
        (401, 60, "", ""), (503, 0, "", ""),
    ]):
        ua = actor(None)
        ua.identity, ua.routes = "old", ["previous"]
        response = f"SIP/2.0 {code} Test\r\n{fields}\r\n"
        counts = []
        p["print"] = lambda text: counts.append(text)
        try:
            events = ["return " + ua._accepted(response, expires, override or None)]
        except RuntimeError:
            events = ["status-error"]
        except ValueError:
            events = ["binding-error"]
        emit("_accepted", index, [response, expires, override],
             [*counts, *events, "identity " + first_identity(ua, response), *("route " + r for r in ua.routes)])

    for index, head in enumerate([
        "SIP/2.0 200 Test\r\n\r\nbody", "message", "\r\n\r\n",
        "x\r\nContact   : item\r\n \tdata\r\nm\t: second\r\nExpires : 0\r\n\r\nmore",
        "x\r\nCALL-id : a\r\nI : b\r\nCSeq\t : 1\r\nVia : c\r\nv  : d\r\nOther : e\r\n\r\n",
        "x\r\nVia: a\r\n\tb\r\n c\r\n\r\nContact : unused",
    ]):
        try:
            events = ["return " + p["_withdrawal_head"](head)]
        except ValueError:
            events = ["incomplete"]
        emit("_withdrawal_head", index, [head], events)


def inbox_cases():
    invite, cancel = message(), message("CANCEL")
    other = message("CANCEL", call="other")
    options = message("OPTIONS")
    response = message("OPTIONS", code=200)
    for i, (start, queued, incoming) in enumerate([
        (invite, [other, cancel, options], [cancel]), (invite, [], [options, response, cancel, other]),
        (invite, [other], [message("CANCEL", branch="other"), message("CANCEL", seq=2)]),
        (invite, [], [message("CANCEL", seq="0001")]), (invite, [], []),
        (invite, [], [other]*7+[cancel]), (invite, [], [other]*8+[cancel]),
        (invite, [other]*31, [options, cancel]), (invite, [other]*32, [cancel]),
        (invite, [other]*31+[cancel], []),
        (invite.replace("Call-ID:", "Other:"), [], [cancel]),
        (invite.replace(";branch=", ";unrelated="), [], [cancel]),
        (invite.replace("1 INVITE", "bad INVITE"), [], [cancel]),
        (message(seq="9999999999"), [], [message("CANCEL", seq="9999999999")]),
    ]):
        events = []
        ua = actor(Source(2, events, incoming))
        ua.pending.extend(queued)
        result = ua.queued_cancel(start)
        emit("queued_cancel", i, [start, len(queued), *queued, *incoming],
             [*events, "return " + (result or "-"), *("pending " + m for m in ua.pending)])
    for i, (queued, candidate) in enumerate([
        ([], options), ([options], options), ([options], response),
        ([options], cancel), ([response], invite), ([other]*32, cancel),
        ([message("OPTIONS", call=str(k)) for k in range(32)], message("OPTIONS", call="32")),
        ([message("OPTIONS", call=str(k)) for k in range(32)], message("OPTIONS", call="31")),
    ]):
        ua = actor(None)
        ua.pending.extend(queued)
        ua._defer_request(candidate)
        emit("_defer_request", i, [candidate, *queued], [
            "return", f"budget {min(8, 32-len(ua.pending))}", f"pending? {bool(ua.pending)}",
            *("pending " + m for m in ua.pending)])
    for i, (handler, queued, incoming) in enumerate([
        ("none", [], []), ("none", [invite], [options]), ("consume", [], [options]),
        ("consume", [message("NOTIFY")], [invite]), ("pass", [], [message("NOTIFY")]),
        ("consume", [], [message("SUBSCRIBE", code=200)]), ("none", [], [message("NOTIFY")]),
        ("consume", [message("NOTIFY").replace("reg", "other")], []),
    ]):
        events = []
        ua = actor(Source(2, events, incoming))
        ua.pending.extend(queued)
        if handler != "none":
            ua.reg_handler = lambda text: events.append("handler " + text) or handler == "consume"
        result = ua.receive(2)
        emit("receive", i, [handler, len(queued), *queued, *incoming],
             [*events, "return " + (result or "-"), *("pending " + m for m in ua.pending)])


def transaction_cases():
    for i, items in enumerate([
        [], [message("REGISTER", code=401)], [None, None, message("REGISTER", code=403)],
        [message("REGISTER", code=100), message("REGISTER", "other", code=200),
         message("REGISTER", branch="wrong", code=200), message("REGISTER", code=200)],
        [message("INVITE"), None, message("REGISTER", seq=2, code=200)],
        [message("REGISTER", code=180)]*48,
    ]):
        p["time"].now = 0
        events = []
        path = Source(1, events, items)
        request = message("REGISTER")

        class Socket:
            def settimeout(self, remaining):
                self.remaining = remaining

            def send(self, data):
                path.send(data.decode())

            def recv(self, length):
                assert length == 65535
                got = path.recv(self.remaining)
                if got is None:
                    raise TimeoutError()
                return got[1].encode()

        result = p["Ims"].initial_response(Socket(), request)
        emit("initial_response", i, [request, *(x or "" for x in items)], [*events, "return " + (result or "-")])

    ok = message("OPTIONS", code=200)
    for i, (kind, handler, items) in enumerate([
        ("ordinary", False, []), ("ordinary", True, [ok]),
        ("ordinary", False, [message("OPTIONS", code=183), message("OPTIONS", branch="wrong", code=200), ok]),
        ("ordinary", True, [message("INVITE"), message("INVITE"), message("OPTIONS", "other", code=403), ok]),
        ("ordinary", True, [message("NOTIFY"), message("SUBSCRIBE", code=200), ok]),
        ("ordinary", False, [message("NOTIFY"), None, None, message("OPTIONS", code=403)]),
        ("refreshing", True, [message("CANCEL"), message("NOTIFY"), ok]),
        ("ordinary", False, [message("REGISTER", code=200), ok]),
        ("ordinary", True, [message("OPTIONS", code=180)]*48),
        ("standalone", False, [ok]),
        ("register", True, [message("NOTIFY"), message("REGISTER", code=200)]),
        ("register", False, [None, None, message("REGISTER", code=403)]),
    ]):
        p["time"].now = 0
        events = []
        source = Source(2, events, items)
        ua = actor(source) if kind in ("ordinary", "refreshing") else standalone(source, kind == "register")
        if handler:
            ua.reg_handler = lambda text: events.append("handler " + text)
        if kind == "refreshing":
            ua.refresh_exchange = SimpleNamespace(tick=lambda: events.append("tick"),
                done=False, new=None, wait_time=lambda: 60, consume=lambda *_: False)
        request = message("REGISTER" if kind == "register" else "OPTIONS")
        try:
            events.append("return " + ua.request(request, 4))
        except RuntimeError:
            events.append("timeout")
        emit("request", i, [request, kind, int(handler), *(x or "" for x in items)],
             [*events, *("pending " + m for m in ua.pending)])

def route_cases():
    for index, (done, due, old, wake) in enumerate([
        ("none", 0, [], True), ("none", 0, [22, 16], True), ("none", 0, [9], False),
        (False, 1, [12], True), (False, 35, [], False), (False, 5, [10, 14], False),
        (True, 0, [14], True), (True, 0, [14], False), (True, 0, [], False),
    ]):
        p["time"].now = 10*SECOND
        events = []
        ua = actor(None)
        ua.old_paths = dict(enumerate(old))
        if done != "none":
            ua.refresh_exchange = SimpleNamespace(done=done, wait_time=lambda: events.append("wait") or due)
        span = ua.read_timeout(25, wake)
        emit("read_timeout", index, [done, due, int(wake), *old], [*events, f"wait-ns {round(span*SECOND)}"])

    for used in (False, True):
        for ttl in (0, 1, 2, 10, 33, 75):
            p["time"].now = SECOND
            events = []
            old, current = Source(2, events), Source(7, events)
            ua = actor(current)
            if used:
                ua._remember(True, p["transaction_key"](message()), old)
            ua.retire(old, ttl)
            emit("retire", f"{int(used)}-{ttl}", [int(used), ttl],
                 [*events, f"retained-ns {round(ua.old_paths.get(old, 0)*SECOND)}"])

    for index, (at, tentative, done) in enumerate([
        (1, False, False), (31, True, False), (32, True, True), (33, False, False), (35, True, False)
    ]):
        p["time"].now = at*SECOND
        events = []
        old, current, new = Source(2, events), Source(7, events), Source(8, events)
        ua = actor(current)
        ua.old_paths[old] = 33
        ua._remember(True, p["transaction_key"](message()), old)
        if tentative:
            ua.refresh_exchange = SimpleNamespace(done=done, new=new)
        paths = ua._paths()
        emit("_paths", index, [at, int(tentative), int(done)],
             [*events, *("path " + str(f.path) for f in paths), f"old {int(old in ua.transactions.values())}"])

    for index, (shape, buffered, pending) in enumerate([
        ("one", 0, 0), ("one", 2, 0), ("overlap", 0, 0), ("overlap", 2, 0),
        ("overlap", 7, 0), ("tentative", 8, 0), ("tentative", 0, 1)
    ]):
        p["time"].now = 2*SECOND
        events = []
        old = Source(2, events, buffered=buffered == 2)
        current = Source(7, events, buffered=buffered == 7)
        new = Source(8, events, buffered=buffered == 8)
        ua = actor(old if shape == "one" else current)
        if shape != "one":
            ua.old_paths[old] = 33
        if shape == "tentative":
            ua.refresh_exchange = SimpleNamespace(done=False, new=new)
        if pending:
            ua.pending.append(message())
        readers = ua.read_sockets()
        emit("read_sockets", index, [shape], [*events, *("id " + str(i) for i in readers)])
        events.clear()
        result = ua.has_pending()
        emit("has_pending", index, [shape, buffered, pending], [*events, f"return {result}"])

    for i, method in enumerate(["INVITE", "ACK", "CANCEL", "OPTIONS", "ACK-fresh", "CANCEL-fresh"]):
        p["time"].now = 2*SECOND
        events = []
        old, current = Source(2, events), Source(7, events)
        ua = actor(current)
        ua.old_paths[old] = 33
        ua._remember(True, p["transaction_key"](message()), old)
        text = message(method.split("-")[0], branch="fresh" if "-" in method else "key")
        ua.send(text)
        emit("send", i, [text], [*events, f"remembered {ua.transactions[True, p['transaction_key'](text)].path}"])

    for mode in ("none", "standalone", "queued"):
        events = []
        ua = actor(None) if mode == "none" else standalone(Source(2, events, buffered=True))
        if mode == "queued":
            ua.pending.append(message())
        ready = ua.has_pending()
        emit("has_pending", mode, [mode, 2, int(mode == "queued")], [*events, f"return {ready}"])

    for method in ("OPTIONS", "REGISTER"):
        events = []
        ua = standalone(Source(2, events), method == "REGISTER")
        text = message(method)
        ua.send(text)
        emit("send", method, [text, "selected"], [*events, "return"])
    events = []
    ua = standalone(Source(2, events))
    text = message(code=200)
    ua.answer(text)
    emit("answer", "standalone", ["standalone", 0, 2, text], [*events, "return"])

    for i, (tcp, known, at) in enumerate([
        ("none", True, 2), ("none", False, 2), ("none", True, 35),
        ("live", True, 2), ("closed", True, 2), ("closed", False, 2), ("closed", True, 35),
    ]):
        p["time"].now = at*SECOND
        events = []
        old = Source(2, events, tcp=None if tcp == "none" else tcp)
        current = Source(7, events)
        ua = actor(current)
        ua.old_paths[old] = 33
        kind = "UDP" if tcp == "none" else "TCP"
        if known:
            ua._remember(False, p["transaction_key"](message(transport=kind)), old)
        text = message(code=200, transport=kind)
        try:
            ua.answer(text)
            events.append("return")
        except OSError:
            events.append("expired-stream")
        emit("answer", i, [tcp, int(known), at, text], events)

    for i, (count, repeat) in enumerate([(1, False), (256, False), (257, False), (257, True), (260, True)]):
        events = []
        old = Source(2, events)
        ua = actor(old)
        texts = [message(seq=n+1) for n in range(count)]
        for n, text in enumerate(texts):
            if repeat and n == 256:
                ua._remember(True, p["transaction_key"](texts[0]), old)
            ua._remember(True, p["transaction_key"](text), old)
        flags = "".join("1" if (True, p["transaction_key"](text)) in ua.transactions else "0" for text in texts)
        emit("_remember", i, [int(repeat), *texts], [f"members {flags}", f"size {len(ua.transactions)}"])


def network_cases():
    for i, (shape, current_item, old_item, buffered, ready) in enumerate([
        ("one", None, None, False, []), ("one", message(), None, False, []),
        ("one", message("REGISTER", code=403), None, False, []),
        ("overlap", message("OPTIONS"), message("ACK"), False, [70, 20]),
        ("overlap", None, message("ACK"), True, []),
        ("overlap", None, message("CANCEL"), False, [21]),
        ("overlap", None, message("CANCEL", branch="wrong"), False, [20]),
        ("overlap", None, message("OPTIONS"), False, [20]),
        ("overlap", None, message(code=200), False, [20]),
        ("overlap", None, message(code=200, seq=2), False, [20]),
        ("overlap", message("REGISTER", code=401), message("ACK"), False, [71, 20]),
        ("overlap", None, None, False, [70, 21]),
        ("overlap", None, message("ACK"), False, []),
        ("standalone", None, None, False, []),
        ("standalone", message("REGISTER", code=200), None, False, []),
    ]):
        p["time"].now = 2*SECOND
        events = []
        old = Source(2, events, [current_item if shape != "overlap" else old_item], buffered)
        current = Source(7, events, [current_item])
        ua = actor(old if shape == "one" else current)
        if shape == "standalone":
            ua = standalone(old)
        elif shape == "overlap":
            ua.old_paths[old] = 33
            for response in [False, True]:
                ua._remember(response, p["transaction_key"](message()), old)

        def select(ids, *_args):
            events.append("select " + ",".join(map(str, ids)) + " " + str(round(_args[-1]*SECOND)))
            return ready, [], []

        p["select"].select = select
        result = ua._read_network(2)
        emit("_read_network", i, [shape, current_item or "", old_item or "", int(buffered), *ready],
             [*events, "return " + (result or "-")])


def lifecycle_cases():
    # The opaque owner's completion status is provided as a boolean. No
    # challenge or credential workflow is imported or constructed.
    class Exchange:
        def __init__(self, _actor, _expires, _old):
            self.keys = self.new = self.error = None
            self.done = False
            self.response = None

        def tick(self):
            pass

        def close(self, wait=True):
            self.closed = True

    p["RefreshExchange"] = Exchange
    for mode in ["blocked", "ready", "duplicate"]:
        ua = actor(None)
        events = []
        ua._finish_cancelled_aka = lambda wait: events.append(f"ready? {wait}") or mode != "blocked"
        if mode == "duplicate":
            ua.refresh_exchange = Exchange(ua, 7200, 60)
        before = ua.refresh_exchange
        ua.start_refresh(7200, 60)
        emit("start_refresh", mode, [mode], [*events, f"started {before is not ua.refresh_exchange}",
             f"pending {ua.refresh_exchange is not None}"])

    for mode in ["absent", "pending", "accepted", "refused"]:
        ua = actor(None)
        if mode != "absent":
            task = ua.refresh_exchange = Exchange(ua, 7200, 60)
            task.done = mode != "pending"
            if mode == "accepted":
                task.response = message("REGISTER", code=200)
            if mode == "refused":
                task.error = RuntimeError()
        try:
            result = "accepted" if ua.poll_refresh() is not None else "none"
        except RuntimeError:
            result = "refused"
        emit("poll_refresh", mode, [mode], [result, f"pending {ua.refresh_exchange is not None}"])

    for present in (False, True):
        ua = actor(None)
        ua.pending.append(message("OPTIONS"))
        if present:
            ua.refresh_exchange = Exchange(ua, 7200, 60)
        ua.cancel_refresh()
        emit("cancel_refresh", int(present), [int(present)], [f"pending {ua.refresh_exchange is not None}",
             f"queued {len(ua.pending)}"])

    for count in [0, 1]:
        events = []
        ua = actor(Source(7, events))
        ua._finish_cancelled_aka = lambda wait: True
        if count:
            old = Source(2, events)
            ua.old_paths[old] = 33
            ua._remember(True, p["transaction_key"](message()), old)
        ua.stop_refresh()
        emit("stop_refresh", count, [count], [*events, f"paths {len(ua.old_paths)}", f"records {len(ua.transactions)}"])


for lane in (1, 2):
    p = load(lane)
    projection_cases()
    inbox_cases()
    transaction_cases()
    route_cases()
    network_cases()
    lifecycle_cases()
