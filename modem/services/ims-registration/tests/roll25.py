"""Both original Ims classes against a closed clock and synthetic public ports."""
import ast
from collections import OrderedDict, deque
import ipaddress
from pathlib import Path
import re
from types import SimpleNamespace as Obj


LIB = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
FUNCTIONS = set("header headers matches_response status _withdrawal_head _contact_endpoint "
                "binding_lifetime subscription_packet transaction_key".split())
METHODS = set("contact _registered_device _register _accepted retire request initial_response register "
              "refresh deregister _read_network _paths read_timeout _remember send".split())
EXCHANGE = set("__init__ leg transmit wait_time tick consume".split())
S = 1_000_000_000
MS = 1_000_000
DOMAIN = "ims.mnc001.mcc001.3gppnetwork.org"
LOCAL = "2001:db8::1"
CONTACT = "<sip:local@[2001:db8::1]:5062>"
AOR = "sip:local@" + DOMAIN


class Clock:
    CLOCK_BOOTTIME = 1
    now = 0

    def monotonic(self):
        return self.now / S

    def clock_gettime(self, kind):
        assert kind == self.CLOCK_BOOTTIME
        return self.monotonic()


def load(lane):
    path = LIB / ("a22x-volte" + ("" if lane == 1 else "2")) / "ims.py"
    nodes = []
    for node in ast.parse(path.read_bytes()).body:
        if isinstance(node, ast.FunctionDef) and node.name in FUNCTIONS:
            nodes.append(node)
        if isinstance(node, ast.ClassDef) and node.name in ("Ims", "RefreshExchange"):
            methods = EXCHANGE if node.name == "RefreshExchange" else METHODS
            node.body = [f for f in node.body if isinstance(f, ast.FunctionDef) and f.name in methods]
            assert {f.name for f in node.body} == methods
            nodes.append(node)
        if isinstance(node, ast.Assign) and getattr(node.targets[0], "id", None) == "MMTEL_ICSI":
            nodes.append(node)
    assert {node.name for node in nodes if isinstance(node, ast.FunctionDef)} == FUNCTIONS
    scope = dict(ipaddress=ipaddress, re=re, socket=Obj(timeout=TimeoutError),
                 select=Obj(), time=Clock(), random=Obj(), DEV=f"a22x{lane}",
                 errno=Obj(ENETUNREACH=101, EHOSTUNREACH=113))
    exec(compile(ast.Module(body=nodes, type_ignores=[]), str(path), "exec"), scope)
    return scope


def pack(values):
    return ",".join(str(v).encode().hex() for v in values)


def emit(symbol, scenario, values, steps):
    assert steps and not any("Authorization:" in str(s) for s in (*values, *steps))
    print(lane, symbol, scenario, pack(values), pack(steps), sep="\t")


def message(method="INVITE", call="call", seq=1, branch="key", code=0):
    start = f"SIP/2.0 {code} Test" if code else f"{method} sip:b@example.invalid SIP/2.0"
    extra = "Event: reg\r\n" if method == "NOTIFY" else ""
    return (f"{start}\r\nVia: SIP/2.0/UDP host;branch={branch}\r\nCall-ID: {call}\r\n"
            f"CSeq: {seq} {method}\r\n{extra}Content-Length: 0\r\n\r\n")


def response(code, seq=1, lifetime=60, branch=None):
    if branch is None:
        branch = f"z9hG4bK{0xabc+seq:x}"
    text = message("REGISTER", "reg@example.invalid", seq, branch, code)
    if lifetime is not None:
        text = text.replace("Content-Length:", f"Contact: {CONTACT};expires={lifetime}\r\nContent-Length:")
    return text


def project(text):
    return "\r\n".join(s for s in text.split("\r\n") if not s.startswith("Authorization:"))


def actor(path=None):
    ua = Ims()
    ua.me, ua.ps, ua.imsi, ua.impu = LOCAL, 5062, "local", AOR
    ua.dom, ua.call, ua.tag, ua.cseq = DOMAIN, "reg@example.invalid", "12", 0
    ua.pending, ua.old_paths, ua.transactions = deque(maxlen=32), {}, OrderedDict()
    ua.esp, ua.refresh_exchange, ua.reg_handler = path, None, None
    ua.protected_path = lambda: ua.esp
    return ua


def build(ua, port, expires, mask, override=""):
    extra = "".join(f"{h}: [public]\r\n" for bit, h in (
        (1, "Security-Client"), (2, "Security-Verify"), (4, "P-Access-Network-Info")) if mask & bit)
    p["random"].getrandbits = lambda n: 0xabc + ua.cseq
    return project(ua._register(port, "", extra, expires, override or None, bool(mask & 2)))


def header_cases():
    for idx, (home, observed, domain, peer) in enumerate([
        ("00101", "00101", DOMAIN, 2), ("00101", "001010", DOMAIN, 3),
        ("001001", "001001", DOMAIN, 3), ("00101", "00102", DOMAIN, 2),
        ("00101", "00101", "other.invalid", 2), ("00101", "00101", DOMAIN, 4),
        ("", "00101", DOMAIN, 2), ("00a01", "00101", DOMAIN, 2),
    ]):
        ua = actor()
        ua.dom, ua.home_plmn, ua.imsi = domain, home, observed
        ua.pcscf, ua.proxies = peer, [2, 3]
        emit("Ims._registered_device", idx, [home, observed, domain, peer], [ua._registered_device()])
    for idx, (port, expires, mask, override, watch) in enumerate([
        (5062, 60, i, "", 1) for i in range(8)
    ] + [(5060, 0, 1, CONTACT, 0), (5062, 120, 7, "", 0),
         (5062, 60, 7, CONTACT + ";+sip.instance", 1),
         (5062, 0, 2, CONTACT + ";+SIP.INSTANCE", 0)]):
        ua = actor()
        events = []
        if watch:
            ua.registration_observer = lambda s: events.append("observe " + s)
        try:
            events.append("return " + build(ua, port, expires, mask, override))
        except ValueError:
            events.append("invalid")
        emit("Ims._register", idx, [port, expires, mask, override, watch],
             [*events, f"sequence {ua.cseq}"])


def ledger(ua, events):
    table = getattr(ua, "transactions", {})
    events.append(f"records {len(table)}")
    for (outbound, (cid, seq, via)), path in table.items():
        events.append(f"item {int(outbound)} {path.path} {cid}|{seq}|{via}")


class PathPort:
    def __init__(self, path, events, items=(), buffered=False, fail=False):
        self.path, self.events = path, events
        self.items, self.has_data = deque(items), buffered
        self.esp = self
        self.fail = fail

    def close(self):
        self.events.append(f"release {self.path}")

    def buffered(self):
        self.events.append(f"buffered {self.path} {int(self.has_data)}")
        return self.has_data

    def readers(self):
        self.events.append(f"ids {self.path}")
        return [self.path*10, self.path*10+1]

    def send(self, text):
        self.events.append(f"send {self.path} {clock.now} {project(text)}")
        if self.fail:
            raise OSError()

    def read(self, source, seconds):
        budget = round(seconds*S)
        start = clock.now
        delay, item = self.items.popleft() if self.items else (-1, "")
        elapsed = budget if delay < 0 else delay*MS
        assert elapsed <= budget
        clock.now += elapsed
        self.events.append(f"read {source} {self.path} {start} {budget} {clock.now} {item or '-'}")
        if item == "!":
            raise OSError()
        return (None, item) if item else None

    def recv(self, seconds):
        return self.read("dialog", seconds)


def direct(ua, path, with_table):
    if not with_table:
        del ua.transactions
    ua.spi_c = ua.spi_s = ua.p_spi_s = ua.pc = ua.p_ps = None
    ua.esp = Obj(send=lambda _ref, _src, _dst, s: path.send(s.decode()),
                 recv=lambda _refs, wait: path.read("standalone", wait))


def request_cases():
    ok = message("OPTIONS", code=200)
    for idx, (mode, method, handler, items) in enumerate([
        ("dialog", "OPTIONS", 0, [(250, ""), (250, ok)]),
        ("direct", "OPTIONS", 0, [(250, ""), (250, ok)]),
        ("dialog", "REGISTER", 0, [(250, ""), (250, message("REGISTER", code=403))]),
        ("dialog", "OPTIONS", 0, [(250, ""), (250, ""), (250, ""), (250, ok)]),
        ("direct", "OPTIONS", 0, [(250, ""), (250, ""), (250, ""), (250, ok)]),
        ("direct", "OPTIONS", 0, []), ("dialog", "OPTIONS", 0, []),
        ("refresh", "OPTIONS", 1, [(250, message("NOTIFY")), (250, message("CANCEL")), (250, ok)]),
        ("refresh", "OPTIONS", 0, [(250, ""), (250, message("REGISTER", code=200)), (250, ok)]),
        ("refresh", "REGISTER", 1, [(250,message("NOTIFY")), (250,message("REGISTER",code=200))]),
        ("dialog", "OPTIONS", 1, [(250, message("SUBSCRIBE",code=200)), (250, message("NOTIFY")), (250, ok)]),
        ("dialog", "OPTIONS", 0, [(250, message()), (250, message()), (250, message("OPTIONS","other",code=200)), (250, ok)]),
        ("direct", "OPTIONS", 1, [(250,message("OPTIONS",code=180)),(250,message("OPTIONS",branch="wrong",code=200)), (250,ok)]),
        ("direct", "OPTIONS", 0, [(4000,ok)]), ("dialog", "OPTIONS", 0, [(4000,ok)]),
        ("dialog", "OPTIONS", 0, [(-1,""), (250,ok)]),
        ("dialog", "OPTIONS", 0, [(250,"!")]), ("direct", "OPTIONS", 0, [(250,"!")]),
        ("send-fails","OPTIONS",0,[(250,ok)]),
        ("dialog","OPTIONS",1,[(0,message("INVITE",call=str(i))) for i in range(34)]+[(250,ok)]),
    ]):
        clock.now = 2*S
        events = []
        path = PathPort(2, events, items, fail=mode=="send-fails")
        ua = actor(path)
        if mode=="direct" or method=="REGISTER":
            direct(ua, path, mode!="direct")
        if mode=="refresh":
            ua.refresh_exchange = Obj(
                tick=lambda: events.append(f"tick {clock.now}"), done=False, new=None,
                wait_time=lambda: events.append("wait") or 60,
                consume=lambda path, text: events.append(f"consume {path.path} 0 {text}") or False)
        if handler:
            ua.reg_handler = lambda text: events.append("handler " + text)
        req = message(method)
        try:
            events.append("return " + ua.request(req, 4))
        except RuntimeError as err:
            events.append("timeout " + str(err))
        except OSError:
            events.append("io")
        events.append(f"now {clock.now}")
        events.extend("pending " + m for m in ua.pending)
        ledger(ua, events)
        emit("Ims.request", idx, [mode, req, handler, *(v for item in items for v in item)], events)


def network_cases():
    reg = message("REGISTER", code=200)
    app = message("OPTIONS")
    for idx, (shape, now, current, previous, tentative, buffered, ready, consume) in enumerate([
        ("direct", 2, reg, "", "", 0, [], 0),
        ("direct", 2, "", "", "", 0, [], 0),
        ("single", 2, reg, "", "", 0, [], 0),
        ("single", 2, app, "", "", 0, [], 0),
        ("single", 2, "", "", "", 0, [], 0),
        ("single", 2, "!", "", "", 0, [], 0),
        ("overlap", 2, app, message("ACK"), "", 0, [70,20], 0),
        ("overlap", 2, "", message("ACK"), "", 2, [], 0),
        ("overlap", 2, "", message("CANCEL"), "", 0, [20], 0),
        ("overlap", 2, "", message("CANCEL",branch="wrong"), "", 0, [20], 0),
        ("overlap", 2, "", app, "", 0, [20], 0),
        ("overlap", 2, reg, message(code=200), "", 0, [71,21], 0),
        ("overlap", 2, reg, message(seq=2,code=200), "", 0, [71,21], 0),
        ("overlap", 32, "", message("ACK"), "", 0, [], 0),
        ("overlap", 33, app, message("ACK"), "", 0, [20], 0),
        ("exchange", 2, app, message("ACK"), "", 0, [70,20], 7),
        ("exchange", 2, reg, message("CANCEL"), "", 0, [70,20], 7),
        ("tentative", 2, reg, message("ACK"), app, 0, [70,20,80], 7),
        ("tentative", 2, "", app, reg, 8, [], 8),
        ("tentative", 2, "", message("CANCEL"), app, 0, [21,80], 2),
        ("tentative", 2, "", "", message("INVITE"), 0, [81], 0),
        ("tentative", 2, "", "", reg, 0, [80], 0),
        ("tentative", 2, app, "", reg, 7, [80], 0),
        ("tentative", 2, "", message("CANCEL"), "!", 0, [20,80], 2),
        ("tentative", 2, "", "", "", 0, [71,21,81], 0),
    ]):
        clock.now = now*S
        events = []
        single = shape in ("direct","single")
        old = PathPort(2, events, [(0, current if single else previous)], buffered==2)
        active = old if single else PathPort(7, events, [(0,current)], buffered==7)
        new = PathPort(8, events, [(0,tentative)], buffered==8)
        ua = actor(active)
        if shape=="direct":
            direct(ua,active,False)
        if not single:
            ua.old_paths[old] = 33
            for key in [True, False]:
                ua._remember(key, p["transaction_key"](message()), old)
        if shape in ("tentative","exchange"):
            def take(path, text):
                result = path.path == consume
                events.append(f"consume {path.path} {int(result)} {text}")
                return result
            ua.refresh_exchange = Obj(done=False, new=new if shape=="tentative" else None,
                                      consume=take, wait_time=lambda: events.append("wait") or 1.5)

        def select(ids, _write, _except, timeout):
            events.append(f"ready {','.join(map(str,ids))} {round(timeout*S)} {','.join(map(str,ready))}")
            return ready, [], []

        p["select"].select = select
        try:
            events.append("return " + (ua._read_network(2) or "-"))
        except OSError:
            events.append("io")
        events.append(f"now {clock.now}")
        ledger(ua,events)
        emit("Ims._read_network", idx, [shape,now,current,previous,tentative,buffered,consume,*ready],events)


def remember_cases():
    for idx, (count, repeat) in enumerate([(1,0),(2,0),(20,1),(255,1),(256,0),(257,0),(258,1),(272,1)]):
        events = []
        path = PathPort(2, events)
        ua = actor(path)
        keys = []
        for i in range(count):
            if repeat and i == min(10,count-1):
                keys.extend([0,5])
            keys.append(i)
        for k in keys:
            ua._remember(k%2==0,p["transaction_key"](message("OPTIONS",call=str(k//2))),path)
        ledger(ua,events)
        emit("Ims._remember",idx,keys,events)


def renewal_cases():
    # The owner is an inert readiness marker. No executor, account, private
    # state, background work or authentication implementation is loaded.
    cases = [
        ("time", "t3999 t4000 t4001 t8000 t12000 t12001 c2-200-1"),
        ("idle", "t50 c2-100-1 c2-200-2 c2-200-1 c2-200-1 t20000"),
        ("other", "c7-200-1 c7-401-1 c2-480-1 c2-200-1"),
        ("status", "c2-503-1 t4000"),
        ("invalid", "c2-200-1"),
        ("begin-error", "c2-401-1 t50"),
        ("pending", "c2-401-1 c2-200-1 c2-401-1 t50 t9000 t12000"),
        ("owner-error", "c2-401-1 t50 t5000"),
        ("ready", "c2-401-1 t50 c2-200-1 c8-180-2 c2-200-2 c8-480-2 c8-200-2 t100"),
        ("refuse", "c2-401-1 t50 c8-401-2 c2-401-2 c8-200-2"),
        ("old-refuse", "c2-401-1 t50 c7-403-2 c2-403-2 t99"),
        ("new-time", "c2-401-1 t50 t6049 t6050 t12050 t18050 t18051"),
        ("send-error", "t4000 t8000"),
        ("second-error", "c2-401-1 t50 t6050"),
        ("reject-candidate", "c2-401-1 t50 c8-200-2 c8-200-2"),
        ("invalid-new", "c2-401-1 t50 c8-200-2"),
        ("slow", "t4000 t4250 t8250 t8500 t12750"),
        ("late", "c2-401-1 t50 t100 t150 c8-200-2"),
        ("held", "c2-401-1 t50 c8-200-2"),
        ("expired", "c2-401-1 t34000 c8-200-2"),
    ]
    for mode, actions in cases:
        events = []
        p["print"] = lambda *s: events.append(" ".join(map(str,s)))
        clock.now = 0

        class Endpoint(PathPort):
            def send(self, text):
                super().send(text)
                if (mode=="send-error" and clock.now) or (mode=="second-error" and self.path==8):
                    raise OSError()
                if mode=="slow":
                    clock.now += 250*MS

        old = Endpoint(2,events)
        new = Endpoint(8,events)
        ua = actor(old)
        candidate = actor(new)
        if mode in ("held","expired"):
            ua._remember(True,p["transaction_key"](message()),old)

        def offer(expires):
            return candidate,build(ua,5062,expires,3)

        def prepare_owner(text):
            events.append("begin "+text)
            if mode=="begin-error":
                raise RuntimeError("owner")
            return ()

        def ready():
            done = mode!="pending" and (mode!="late" or clock.now>=150*MS)
            events.append(f"ready {int(done)}")
            return done

        def result():
            if mode=="owner-error":
                raise RuntimeError("owner")
            return None

        def replacement(_placeholder, expires, _binding):
            request = build(candidate, 5062, expires, 3)
            events.append("selected 8 "+request)
            return request

        def accepted(text, _expires, _binding):
            events.append("accept 8 "+text)
            if mode=="reject-candidate":
                raise RuntimeError("owner")
            value = Ims._accepted(candidate, text, _expires, _binding)
            events.append("accepted " + value)
            events.append("identity " + candidate.identity)
            events.extend("route " + r for r in candidate.routes)
            return value

        def retire(path,until):
            events.append(f"retire {path.path} {round(until*S)}")
            Ims.retire(ua,path,until)
            events.append(f"retained {round(ua.old_paths.get(path,0)*S)}")

        ua._refresh_offer = offer
        ua._adopt = lambda _other: events.append("adopt 8")
        ua.retire = retire
        candidate._challenge, candidate._authenticated_request = prepare_owner, replacement
        candidate._accepted = accepted
        p["aka"] = None
        p["ThreadPoolExecutor"] = lambda **_: Obj(submit=lambda *_: Obj(done=ready, result=result))
        turn = p["RefreshExchange"](ua, 60, 33)

        def snapshot():
            why = "-"
            if turn.error is not None:
                if isinstance(turn.error, OSError):
                    why = "delivery"
                elif isinstance(turn.error, ValueError):
                    why = "binding"
                else:
                    why = str(turn.error)
            events.append(f"state {clock.now} {turn.path.path} {turn.attempts} {ua.cseq} "
                          f"{int(turn.done)} {round(turn.wait_time()*S)} {why}")
            events.append("result "+(turn.response or "-"))

        args = [mode]
        snapshot()
        for token in actions.split():
            if token.startswith("t"):
                clock.now = int(token[1:])*MS
                args.extend(["tick",clock.now,""])
                turn.tick()
                events.append("tick")
            else:
                path, code, seq = map(int, token[1:].split("-"))
                text = response(code,seq,None if mode in ("invalid","invalid-new") else 60)
                if mode=="held" and code==200:
                    text=text.replace("Content-Length:", "P-Associated-URI: <sip:test@example.invalid>\r\n"
                                      "Service-Route: <sip:a.invalid>, <sip:b.invalid>\r\nContent-Length:")
                args.extend(["consume",path,text])
                value = turn.consume({2:old,8:new}.get(path,Endpoint(path,events)), text)
                events.append(f"consume {path} {int(value)} {text}")
            snapshot()
        # A trace contains all calls and states. Each method below references
        # only those traces that actually execute that method.
        emit("RefreshExchange.__init__",mode,args,events)


def registration_cases():
    # The outer public method chooses the path and invokes the real initial
    # or ordinary request loop. Owner-only completions are inert callbacks.
    for symbol, modes in [
        ("register", ["ok", "withdraw", "refused", "timeout", "network", "host", "bad-io",
                      "bind-fail", "open-fail", "silent", "unmatched", "late", "none",
                      "owner-error", "changed", "drain-fail", "empty"]),
        ("refresh", ["ok", "withdraw", "active", "reject", "move", "owner-error", "early-error",
                     "timeout", "challenge-withdraw", "offer-fail", "drain-fail"]),
        ("deregister", ["ok", "active", "reject", "new-client", "different-contact",
                        "different-domain", "fresh-error", "owner-error", "challenge-withdraw",
                        "none", "silent", "drain-fail", "fresh-io"]),
    ]:
        for mode in modes:
            clock.now = 0
            events = []
            p["print"] = lambda *s: events.append(" ".join(map(str,s)))
            expires = 0 if symbol == "deregister" or mode in ("withdraw","active","challenge-withdraw") else 60
            current = None
            opened = 0
            fresh_peer = None

            class Standalone(PathPort):
                def send(self,_owner,_src,_dst,payload):
                    super().send(payload.decode())
                def recv(self,_owners,timeout):
                    return self.read("standalone",timeout)

            class Proxy:
                def __init__(self,*_):
                    nonlocal opened
                    opened += 1
                    self.id = opened
                    events.append(f"open {self.id}")
                    if mode == "open-fail":
                        raise OSError()

                def __enter__(self):
                    return self

                def __exit__(self,*_):
                    events.append(f"close-proxy {self.id}")

                def setsockopt(self,_a,_b,dev):
                    assert dev.decode()==f"a22x{lane}"
                    events.append(f"bind-slot {self.id} {lane}")

                def bind(self,addr):
                    assert addr == (LOCAL,5060)
                    events.append(f"bind {self.id} 5060")
                    if mode=="bind-fail":
                        raise OSError()

                def connect(self,addr):
                    assert addr==(self.id,5060)
                    events.append(f"connect {self.id} 5060")
                    if self.id==1:
                        if mode=="refused":
                            raise ConnectionRefusedError()
                        if mode=="timeout":
                            raise TimeoutError()
                        if mode in ("network","host","bad-io","fresh-io"):
                            raise OSError({"network":101,"host":113}.get(mode,9),"synthetic")
                    challenge=response(401)
                    records = [(250,challenge)]
                    if mode=="none" or (mode=="silent" and self.id==1):
                        records=[]
                    if mode=="unmatched" and self.id==1:
                        records=[(250,response(401,2)),(250,response(100)),(250,response(200,branch="other"))]
                    if mode=="late" and self.id==1:
                        records=[(250,""), (250,challenge)]
                    self.endpoint = PathPort(self.id,events,records)

                def send(self,data):
                    self.endpoint.send(data.decode())

                def settimeout(self,remaining):
                    self.budget=remaining
                    events.append(f"timeout {self.id} {round(remaining*S)}")

                def recv(self,capacity):
                    assert capacity==65535
                    pair=self.endpoint.read("initial",self.budget)
                    if pair is None:
                        raise TimeoutError()
                    return pair[1].encode()

            p["socket"] = Obj(socket=Proxy, AF_INET6=0, SOCK_DGRAM=0, SOL_SOCKET=0, SO_BINDTODEVICE=0, timeout=TimeoutError)

            def create(current_path, fresh=False):
                ua = actor(current_path)
                ua.pc, ua.pcscf = 5061, None
                ua.proxies = [] if mode=="empty" else [1,2]
                ua.client, ua.impi = "[public]", ""
                ua.spi_c = ua.spi_s = ua.p_spi_s = ua.p_ps = None
                p["random"].getrandbits=lambda _n:0xabc+ua.cseq
                if mode=="changed":
                    ua.use_equipment, ua._equipment = True, None
                    ua._registered_device=lambda: True
                    ua.registration_observer = lambda s:events.append("observe "+s)
                    p["equipment_instance"]=lambda: ("changed",None)

                def drain(wait):
                    events.append(f"drain {int(wait)}")
                    if mode=="drain-fail":
                        raise RuntimeError("owner")

                def complete(answer, duration, contact=None):
                    events.append(f"complete {duration} {contact or '-'} {answer}")
                    ua.cseq+=1
                    if mode=="early-error":
                        raise RuntimeError("owner")
                    ua.esp=Standalone(8,events)
                    if mode=="owner-error":
                        raise RuntimeError("owner")
                    return response(200,ua.cseq,duration)

                def rotate():
                    events.append("rotate")
                    ua.pc=5071

                ua._finish_cancelled_aka=drain
                ua._complete=complete
                ua._new_client=rotate
                if fresh and mode=="different-contact":
                    ua.ps=5072
                if fresh and mode=="different-domain":
                    ua.dom="other.invalid"
                return ua

            def fresh():
                nonlocal fresh_peer
                events.append("fresh")
                if mode=="fresh-error":
                    raise RuntimeError("owner")
                fresh_peer=create(None,True)
                return fresh_peer

            def offer(duration):
                events.append(f"offer {duration}")
                if mode=="offer-fail":
                    raise RuntimeError("owner")
                candidate=create(current.esp)
                candidate.pc=5071
                return candidate,build(current,5062,duration,3)

            p["Ims"]=fresh
            code = 401 if mode in ("move","owner-error","early-error","challenge-withdraw") else 200
            if mode=="reject" or (symbol=="deregister" and mode not in ("ok","active","challenge-withdraw")):
                code=403
            duration=60 if mode=="active" else expires
            records=[] if mode=="timeout" else [(250,response(code,1,duration))]
            current=create(None if symbol=="register" else Standalone(2,events,records))
            current._refresh_offer=offer
            if mode=="new-client":
                current.pc=5071
            try:
                value = current.deregister() if symbol=="deregister" else getattr(current,symbol)(expires)
                events.append(f"return {value}")
            except OSError:
                events.append("io")
            except ValueError:
                events.append("binding")
            except RuntimeError as err:
                events.append("runtime " + str(err))
            for name, client in [("current",current),("retry",fresh_peer)]:
                if client:
                    events.append(f"{name} {client.pc} {client.cseq} {client.esp.path if client.esp else 0} {client.pcscf or 0}")
            events.append(f"now {clock.now}")
            emit("Ims."+symbol, mode, [mode,expires], events)
            p["Ims"]=Ims


for lane in (1,2):
    p=load(lane)
    Ims,clock=p["Ims"],p["time"]
    header_cases()
    request_cases()
    network_cases()
    remember_cases()
    renewal_cases()
    registration_cases()
