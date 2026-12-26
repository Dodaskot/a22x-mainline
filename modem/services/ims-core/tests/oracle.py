"""Read the two checked-in source files. Evaluate only pure, allowlisted definitions."""
import ast
import contextlib
import io
import ipaddress
from pathlib import Path
from types import SimpleNamespace
import re
import struct
from typing import NamedTuple

BASE = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
NAMES = {
    "header", "headers", "registration_aor", "subscription_packet", "transaction_key", "status",
    "matches_response", "_withdrawal_head", "_contact_endpoint", "binding_lifetime", "SipRecords",
    "instance_parameter", "_feature_echo", "instance_echo", "mmtel_echo", "advertised_proxies",
    "VoicePolicy", "voice_policy", "pani_from_network_info",
}

def load(directory):
    source = (BASE / directory / "ims.py").read_text(encoding="utf-8")
    tree = ast.parse(source)
    chosen = [node for node in tree.body if
              (isinstance(node, (ast.ClassDef, ast.FunctionDef)) and node.name in NAMES) or
              (isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name)
               and node.targets[0].id == "MMTEL_ICSI")]
    assert set(n.name for n in chosen if hasattr(n, "name")) == NAMES
    # Extract the two pure projections only. Never construct or import Ims.
    cls = next(node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "Ims")
    methods = [n for n in cls.body if isinstance(n, ast.FunctionDef) and n.name in {"contact", "_accepted"}]
    assert len(methods) == 2
    chosen.extend(methods)
    scope = dict(ipaddress=ipaddress, NamedTuple=NamedTuple, re=re, struct=struct)
    exec(compile(ast.Module(body=chosen, type_ignores=[]), directory, "exec"), scope)
    return scope

def emit(key, args, invoke):
    try:
        with contextlib.redirect_stdout(io.StringIO()):
            answer = invoke()
    except ValueError:
        answer = "ERROR"
    fields = [str(x).encode().hex() for x in [*args, answer]]
    print(key, *fields, sep="\t")

def cases(p):
    def call(key, *args):
        emit(key, args, lambda: p[key](*args))

    for code in ["099", "100", "180", "200", "202", "401", "503", "600", "699", "700", "200x", "na"]:
        call("status", "SIP/2.0 " + code + " text")
    tx = "Via: SIP/2.0/UDP host;branch=abc;rport\r\nCSeq: 4 REGISTER\r\nCall-ID: synthetic\r\n"
    resp = "SIP/2.0 200 OK\r\n" + tx + "\r\n"
    for duration in [0, 3600]:
        req = "REGISTER sip:example.invalid SIP/2.0\r\n" + tx + f"Expires: {duration}\r\n\r\n"
        for msg in [resp, resp.replace("Via:", "v:").replace("Call-ID:", "i:"),
                    resp.replace("200", "180"), resp.replace("abc", "xyz"),
                    resp.replace("4 REGISTER", "5 REGISTER"), resp.replace("synthetic", "other"),
                    resp.replace("200", "503"), resp.replace("REGISTER", "INVITE")]:
            call("matches_response", req, msg)
    for packet in ["NOTIFY sip:test SIP/2.0\r\no: reg;x\r\n\r\n", "NOTIFY sip:test SIP/2.0\r\nEvent: other\r\n\r\n",
                   resp, resp.replace("REGISTER", "SUBSCRIBE")]:
        call("subscription_packet", packet)
    for value in ["<sip:a@x>", '"a, b" <sip:a@x>, <sip:b@x>', "<tel:test>,<sip:b@x>", "no",
                  "test\r\n <sip:a@x>", "<sip:a@x>,<sip:b@x>"]:
        call("registration_aor", "SIP/2.0 200 OK\r\nP-Associated-URI: " + value + "\r\n\r\n")
    local = "<sip:local@[2001:db8::1]:5062>"
    peer = "<sip:other@[2001:db8::2]:5062>"
    context = SimpleNamespace(impu="sip:local@ims.invalid", imsi="local", me="2001:db8::1", ps=5062)
    emit("contact", [context.imsi, context.me, context.ps], lambda: p["contact"](context))
    for associated in ["", "P-Associated-URI: <sip:default@ims.invalid>\r\n",
                       "P-Associated-URI: <sip:first@ims.invalid>, <tel:test>\r\n"]:
        for routes in ["", "Service-Route: <sip:first.invalid;lr>\r\n",
                       "Service-Route: <sip:a.invalid;lr>, <sip:b.invalid;lr>\r\nService-Route: <sip:c.invalid;lr>\r\n"]:
            message = ("SIP/2.0 200 OK\r\n" + tx.replace("branch=abc", "branch=z9hG4bK4") +
                       f"Contact: {local};expires=60\r\n" + associated + routes + "\r\n")
            def projected():
                p["_accepted"](context, message, 7200, None)
                # The Python service looked for a tel URI first. This one names
                # itself with the first identity, as stock does.
                first = re.search(r"P-Associated-URI: <([^>]*)>", message)
                identity = first[1] if first else context.identity
                return "\0".join([identity, *(s.strip() for s in context.routes)])
            emit("registered_fields", [message, local], projected)
    for block in ["Via: test", f"m: {local};expires=0", f"Contact: {local};expires=60",
                  f"m: {peer};expires=30,\r\n {local};expires=60", f"Contact: {local}\r\nExpires: 10",
                  f"m: {local};expires=90\r\nm: {local};expires=30", f"m: {peer};expires=5",
                  f"m: {local};expires=not-a-number", f"Contact: {local};note=\"a,b;c\";expires=5",
                  f"Contact: {local.replace('>',';transport=udp>')};expires=5", "m: *"]:
        for duration in [0, 30]:
            call("binding_lifetime", "SIP/2.0 200 OK\r\n" + block + "\r\n\r\n", local, duration)
    for suffix in ["", ';+g.3gpp.icsi-ref="' + p["MMTEL_ICSI"] + '"',
                   ';+g.3gpp.icsi-ref="x"', ';note="a,b;c"', f", {local}"]:
        call("mmtel_echo", f"Contact: {local}{suffix}\r\n\r\n", local)
    for alias in ["local 2001:db8::2 2001:db8::3", "local :: ::1", "local ff02::2 2001:db8::2",
                  "local 2001:db8::1 2001:0db8::1", "local ::ffff:192.0.2.1 ::", "local ::"]:
        emit("proxies", [alias], lambda: ",".join(p["advertised_proxies"](alias)))
    for act in [0x21, 0x23, 0xff]:
        for tac in [0, 16, 0xffff]:
            for eci in [1, 0, 1 << 28]:
                packet = bytearray(37)
                packet[0:8] = bytes([1]) + b"00101#" + bytes([act])
                struct.pack_into("<HHI", packet, 8, tac, 0, eci)
                emit("pani", [packet.hex()], lambda: p["pani_from_network_info"](bytes(packet)))
    for row in [[5090,5091,30,31,60], [5060,5062,30,30,60], [5090,5100,20,20,600],
                [65525,65530,300,300,604800], [65526,5091,30,31,60], [1024,1025,19,20,60]]:
        keys = ["secure_client_port","secure_server_port","ringing_timer","ringback_timer","subscriber_timer"]
        p["voice_table"] = lambda: {"00101":dict(zip(keys,row))}
        emit("voice", row, lambda: ",".join(map(str,p["voice_policy"]("00101"))))
    frame = "INVITE sip:x SIP/2.0\r\nv: v\r\ni: a\r\nf: f\r\nt: t\r\nCSeq: 1 INVITE\r\nl: 6\r\n\r\n\r\n\r\nä"
    for value in [frame, frame + frame, "\r\n\r\n" + frame, frame.replace("l: 6","l: 7"),
                  frame.replace("l: 6","l: 6\r\nContent-Length: 6"), frame.replace("l: 6","l: x"),
                  frame.replace("f: f", "f: f\r\n continuation"), frame.replace("l: 6","l: 65536")]:
        emit("stream", [value], lambda: "\0".join(p["SipRecords"]().feed(value.encode())))

for name in ["a22x-volte", "a22x-volte2"]:
    cases(load(name))
