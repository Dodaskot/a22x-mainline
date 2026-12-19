"""Only the reference's pure SDP definitions run in this process."""
import ast
import ipaddress
from pathlib import Path
import re
import sys
from types import SimpleNamespace


assert sys.argv[1] in ("1", "2")
lane = "a22x-volte" + ("" if sys.argv[1] == "1" else "2")
root = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib" / lane


def load(source, *names, **context):
    parsed = ast.parse((root / source).read_text(encoding="utf-8"))
    definitions = [n for n in parsed.body
                   if isinstance(n, (ast.ClassDef, ast.FunctionDef)) and n.name in names]
    assert len(definitions) == len(names)
    exec(compile(ast.Module(definitions, type_ignores=[]), source, "exec"), context)
    return SimpleNamespace(**{key: context[key] for key in names})


def address(value):
    try:
        return ipaddress.IPv6Address(value).packed
    except ValueError as exc:
        raise OSError("address") from exc


co = load("call_out.py", "audio_codec", "sdp_remote", re=re, v6=address)
Audio = load("a22x_ims.py", "_Audio", re=re, _ip=ipaddress, co=co)._Audio
base = ("v=0\r\no=- 7 9 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\n"
        "m=audio 4900 RTP/AVP 96 101\r\na=rtpmap:96 AMR/8000\r\n"
        "a=rtpmap:101 telephone-event/8000\r\na=sendrecv\r\n")
orig = Audio(base)


def emit(*values):
    print(*(str(v).encode().hex() or "-" for v in values))


def check(body):
    try:
        a = Audio(body)
    except ValueError:
        emit(body)
        return
    pairs = [p + "=" + codec for p, codec in a.mappings.items()]
    result = [body, *a.endpoint, a.mode, a.version, *a.identity, *a.codec, " ".join(pairs),
              int(orig.offered(a)), int(a.offered(orig)), int(orig.precedes(a)), int(a.precedes(orig)),
              int(orig.endpoint == a.endpoint and orig.codec == a.codec)]
    for mode in ("sendrecv", "inactive", "sendonly", "recvonly"):
        try:
            result.append(a.describe(mode, a.version + 1))
        except ValueError:
            result.append("")
    emit(*result)


check(base)
check("")
check(base.replace("\r\n", "\n"))
check(base.replace("\r\n", "\r"))
check(base.replace("a=sendrecv\r\n", ""))
check(base.replace(" 101\r\n", "\r\n").replace("a=rtpmap:101 telephone-event/8000\r\n", ""))
check(base.replace("96 101", "101 96"))
check(base.replace("96 101", "001 1 01 000 00 0 96 101") + "".join(
    "a=rtpmap:%s AMR/8000\r\n" % pt for pt in ["001", "1", "01", "000", "00", "0"]))
for extra in ("M=AUDIO 4900 RTP/AVP 96 101", "M=AUDIO 4900 RTP/AVP 96",
              "M=AUDIO 4900 RTP/AVP 101 96", "M=AUDIO 4900 RTP/AVP 96 128 101"):
    check(base.replace("m=audio", extra + "\r\nm=audio"))
check(base + "A=RTPMAP:96 amr-wb/16000/1\r\n")
check(base + "A=RTPMAP:96 bad\r\n")
check(base.replace(" 7 9 ", "\t7  10\t"))
check(base + "s=" + "X" * (32766 - len(base)))
check(base + "s=" + "X" * (32767 - len(base)))
for suffix in ("\x00", "Ⓜ", "a=inactive", "a=rtpmap:96 AMR/8000", "a=rtpmap:98 AMR/8000",
               "m=video 1 RTP/AVP 1", "c=IN IP6 2001:db8::2", "o=- 8 9 IN IP6 2001:db8::8",
               "a=crypto:x", "a=fingerprint:x", "a=ice-ufrag:x", "a=candidate:x", "a=rtcp-mux",
               "a=rtcp:8", "a=group:BUNDLE x", "a=rtcp-fb:96", "a=ptime:20", "a=fmtp:96 mode-set=0,2"):
    check(base + suffix + "\r\n")
changes = {
    "v=0": ["v=1", "", " v=0"],
    "o=- 7 9": ["o=- 7", "o=- 7 9 x", "o=user 7 9", "o=- 7 10", "o=- 7 8", "o=- 07 09",
                "o=- 7 -1", "o=- 7 000000000000000000000", "o=- 7 18446744073709551615",
                "o=- 18446744073709551616 0", "o=- 7 18446744073709551616"],
    "2001:db8::8": ["::", "::1", "ff01::f", "::ffff:192.0.2.1", "192.0.2.1",
                    "2001:0db8:0:0:0:0:0:8", "2001:db8::9", "bad"],
    "4900": ["1", "65534", "65535", "65536", "999999", "+123", "001", "0", "90/2"],
    "RTP/AVP": ["RTP/SAVP", "RTP/AVPF", "rtp/avp", "RTP/AVP "],
    "96 101": ["96", "96 96", "96 98", "96 101 ", "96\t101", "96  101", "96 -1", "96 128"],
    "96": ["000", "001", "0", "01", "99", "127", "128", "0000"],
    "a=rtpmap:101": ["a=other:101", "a=RTPMAP:101"],
    "AMR/8000": ["AMR/8000/1", "aMr-Wb/16000", "amr-wb/16000/1", "AMR/8000/2",
                 "AMR/800", "OPUS/48000", " AMR/8000"],
    "sendrecv": ["sendonly", "recvonly", "inactive", "sendrecv ", "unknown"],
}
for source, replacements in changes.items():
    for value in replacements:
        check(base.replace(source, value))
