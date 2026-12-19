"""Host-only conformance replay against the two unmodified reginfo.py copies.

Run after building the release example. Remaining argv is the probe command,
optionally prefixed with the supplied ARM64 QEMU runner. No network or devices.
"""
from collections import Counter
import hashlib
from importlib.util import module_from_spec, spec_from_file_location
from itertools import product
import json
from pathlib import Path
import random
import resource
import subprocess
import sys
import time
from xml.etree import ElementTree
from xml.sax.saxutils import escape, quoteattr

LIB = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
NS = "urn:ietf:params:xml:ns:reginfo"
AOR = "sip:owner@example.invalid"
TARGET = "sip:device@edge.invalid:80"
ACTIVE = ("registered", "created", "refreshed", "shortened")
ENDED = ("expired", "deactivated", "probation", "unregistered", "rejected")
EVENTS = ACTIVE + ENDED


def source(slot):
    path = LIB / slot / "reginfo.py"
    spec = spec_from_file_location("ref", path)
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module, hashlib.sha256(path.read_bytes()).hexdigest()


def contact(cid, event="registered", uri=TARGET, attrs=None, state=None):
    if state is None:
        state = "active" if event in ACTIVE else "terminated"
    if attrs is None:
        attrs = {"shortened": " expires='10'", "probation": " retry-after='2'"}.get(event, "")
    return (f'<contact id={quoteattr(cid)} state="{state}" event="{event}"{attrs}>'
            f'<uri>{escape(uri)}</uri></contact>')


def reg(inner="", rid="row", aor=AOR, state="active"):
    return (f'<registration id={quoteattr(rid)} aor={quoteattr(aor)} state="{state}">'
            f'{inner}</registration>')


def doc(version, contents="", scope="full"):
    return f'<reginfo xmlns="{NS}" version="{version}" state="{scope}">{contents}</reginfo>'


def xml_cases():
    for decl, root in product(
        ("", "\ufeff", "<?xml version='1.0'?>", "<?xml version='1.1' encoding='UTF-8'?>",
         "<?xml version='1.01' standalone='no'?>", "<?x?>", "<!--ok-->", "<?xml?>",
         "<?xml version='2.0'?>", "<?xml version='1.0' standalone='invalid'?>"),
        ("<root/>", "<x:root xmlns:x='urn:x'/>", "<x:root/>", "<x></y>",
         "<x xmlns:x='urn:x' xmlns:y='urn:x' x:a='1' y:a='2'/>",
         "<x a='x' a='x'/>", "<x a='&amp;' b='&apos;'/>", "<x/>tail",
         "<x><!--comment--><![CDATA[a]]><?pi info?>b</x>",
         "<x xmlns='urn:x'><y xmlns=''/></x>", "<x xml:lang='uk'/>",
         "<x xmlns:xml='not-reserved'/>", "<α>🙂</α>", "<x>&undeclared;</x>"),
    ):
        yield "xml", decl + root
    for value in ("amp", "apos", "quot", "lt", "gt", "#x41", "#x00000041", "#65",
                  "#x110000", "#xDFFF", "#x0", "#xFFFE", "#9", "#10", "#13", "#xA",
                  "#X41", "#-1", "#+2", "#x", "#", "#x1F642", "#1114111", "#1114112"):
        yield "xml", f"<x a='&{value};'>&{value};</x>"
    for start in ("a", "_", "\u00c0", "\u0300", "-", "9", "Ñ", "日本", "🙂", "\ue000", "x:y"):
        yield "xml", f"<{start}/>"
        yield "xml", f"<x{start}/>"

    for prefix, uri in product(("xml", "xmlns", "Xml", "x", "t", ""),
                               ("x", "y", "}", "x}y", "x&amp;y", "http://www.w3.org/2000/xmlns/",
                                "http://www.w3.org/XML/1998/namespace", "")):
        decl = "xmlns" + (":" + prefix if prefix else "")
        for tag in ("a", "x:a", "xml:a", "xmlns:a"):
            yield "xml", f"<{tag} {decl}='{uri}'/>"
    for first, second in product(("", " ", "\r", "\r\n", "\t", " \n ", "&#10;", "\u00a0"), repeat=2):
        yield "xml", f'<x{first}a{second}="v"/>'
        yield "xml", f"<?xml{first}version{second}='1.0'?><x/>"
    for value in ("&#x+41;", "&#9999999999999999999999;", "&#" + "0"*90 + "42;", "&#x10FFFE;",
                  "&#xFFFF;", "&#xFFFFF;", "&#xDFF;", "&#x0;", "&gt;", "]]&gt;", "]]>", "&amp;lt;",
                  "<![CDATA[]]>", "<!--a--->", "<!---a-->", "<!--->", "<!--->-->", "<!-- -->",
                  "<?a?>", "<?a ? >?>", "<?x n?>", "<?xml?>", "<?XML ?>", "<?xml-stylesheet?>"):
        yield "xml", f"<x>{value}</x>"
        yield "xml", f"<x a='{value}'/>"
    for decl in ("<?xml version='{}'?>", "<?xml version='1.0' encoding='{}'?>",
                 "<?xml version='1.0' standalone='{}'?>"):
        for field in ("1.", "1.1", "1.001", "0.1", "1.10", "1.e1", "1.1b", "1.0 ", "UTF-8", "a",
                      "U.T", "x:y", "_x", "a+", "é", "YES", "yes", "no", "utf-16"):
            yield "xml", decl.format(field) + "<a/>"
    for name in ("", "a", "1", "x:y", "xmlns", "xml", "Xml", "xml2", "xmlns:", "_x", "x.x",
                 "\u037E", "\u037F", "\u203f", "\ufffd", "\U00010000", "\U000effff",
                 "\U000f0000", "\U000ffffe"):
        for variant in (f"<{name}/>", f"<a{name}/>", f"<a {name}='v'/>", f"<?{name} info?><a/>"):
            yield "xml", variant


def cases():
    yield from xml_cases()
    keys = [AOR, AOR.upper(), "SIP:owner@EXAMPLE.INVALID", "sips:owner@example.invalid",
            "sip:x@[::1]", "sIp:x@[0:0:0::1]", "sip:x@[::ffff:192.0.2.1]",
            "sip:x@[::ffff:c000:201]", "sip:x@[::1%1]", "sip:x@[2001:db8:::1]",
            "sip:x@[::1]:00123", "sip:x@[::1]:123", "sip:x@x:65536", "sip:x@x:65535",
            "sip:x@x:0", "sip:x@x:00001", "sip:x@x:1", "sip:x@x:+1", "sip:x@x:000001",
            "sip:x@x:١", "sip:x@x;?", "sip:x@y;t=@z", "sip:x@x@y", "sip:x@x?name=a",
            "sip:x@x?name=A", "sip:x y@z", "sip:x\u00a0y@z", "sip:x\vy@z", "sip:ю@a",
            "sip:owner@host_", "sip:x@-", "sip:x@.", "sip:x@h<>", "sip:x@h\n", "tel:x", ""]
    for lhs, rhs in product(keys, repeat=2):
        yield "key", lhs, rhs
    for value in keys:
        yield "new", AOR, value
        yield "new", value, TARGET
    for text in ("", "abc", "\x00", b"\xff", b"\xc3", b"\xf0\x90\x80",
                 doc(0).replace(NS, "urn:foreign"), doc(0).replace("reginfo ", "wrong "),
                 doc(0, "<!-- <!DOCTYPE -->"), "<!DOCTYPE reginfo>" + doc(0),
                 doc(0, "<![CDATA[<!DOCTYPE]]>"), doc(0) + doc(0), doc(0) + "<",
                 doc(0, "<x>" * 6000 + "</x>" * 6000), doc(0, " ") + "\r\n"):
        yield "new", AOR, TARGET
        yield "apply", text
    for extra in (-1, 0, 1):
        yield "new", AOR, TARGET
        prefix = doc(1, "é")
        yield "apply", prefix + " " * (65536 - len(prefix.encode()) + extra)
    for version, scope in product(("", "0", "0000000000", "00000000001", "4294967295",
                                   "4294967296", "-1", "+0", "０", " 1", "3\n"),
                                  ("full", "partial", "none", "Full")):
        yield "new", AOR, TARGET
        yield "apply", doc(version, reg(contact("a")), scope)
    for registration_state, state, event in product(
            ("active", "terminated", "init", "bad"), ("active", "terminated", "bad"), EVENTS + ("bogus",)):
        yield "new", AOR, TARGET
        yield "apply", doc(1, reg(contact("a", event, state=state), state=registration_state))
    for event, attribute in (("shortened", "expires"), ("probation", "retry-after")):
        for value in ("", "０", "0", "00", "1", "1" * 20, "1" * 21, " 1", "-1", "1.0"):
            yield "new", AOR, TARGET
            yield "apply", doc(1, reg(contact("a", event, attrs=f" {attribute}='{value}'")))
    for a, b in product(EVENTS, repeat=2):
        yield "new", AOR, TARGET
        yield "apply", doc(1, reg(contact("a", a) + contact("b", b)))
        yield "apply", doc(2, reg(contact("a", "deactivated")), "partial")
        yield "apply", doc(3, reg(contact("b", "unregistered")), "partial")
    for value in ("", "x", "é" * 256, "é" * 257, "x" * 256, "x" * 257):
        yield "new", AOR, TARGET
        yield "apply", doc(1, reg(contact("a"), rid=value))
        yield "apply", doc(2, reg(contact(value)))
    for rows in ("", reg(), reg(aor="bad"), reg(aor=AOR+";p"), reg(aor="sip:another@x"),
                 reg(aor="bad")+reg(rid="r2", aor="sip:another@x"), reg()+reg(), reg()+reg(rid="r2"),
                 reg(contact("a")*2), reg(contact("a").replace("<uri>", "<uri><x/>")),
                 reg(contact("a").replace("</uri>", "</uri><uri/>")),
                 reg(contact("a", uri="")), reg("<contact/>", aor="sip:else@x"),
                 reg(contact("a").replace(TARGET, "  sip:dev<!-- -->ice@<![CDATA[edge.invalid]]>:&#x38;0  ")),
                 reg(contact("a").replace(TARGET, "sip:device@edge.invalid:80<r/>"))):
        yield "new", AOR, TARGET
        yield "apply", doc(1, rows)
    suffixes = (";transport=udp", ";TRANSPORT=UDP", ";transport=tcp", ";transport",
                ";transport=udp;transport=tcp", ";foo", ";flag=ok;transport=tls",
                ";foo=;", ";name=value?key=", "?a=b", "?q=a&b=x", "?q", "?=v",
                ";foo;transport=udp?q=%41", ";transport=tcp?x=1", ";x=%01", ";x=%",
                ";x=%0g", ";x=é", ";x=&&", ";x=?q=2", ";a=" + "a"*1022, ";a="+"a"*1021)
    for template, codepoint in product((";x={}", ";{}=1", "?k={}", "?{}=v"), range(32, 127)):
        yield "new", AOR, TARGET
        yield "apply", doc(1, reg(contact("a", uri=TARGET+template.format(chr(codepoint)))))
    for expected in (TARGET, TARGET+";transport=udp"):
        for value in [TARGET+x for x in suffixes] + [TARGET[:-3], TARGET[:-2]+"080",
                      TARGET[:-2]+"81", "sip:other@x", "bad", "sip:device@[2001:db8::1]:80"]:
            yield "new", AOR, expected
            yield "apply", doc(1, reg(contact("a", uri=value)))
            yield "apply", doc(2, reg(contact("a", "expired", value)), "partial")
    yield "new", AOR, TARGET
    many = "".join(contact(str(i)) for i in range(256))
    for v, scope, rows in ((1, "full", many), (2, "partial", contact("extra")),
                           (2, "partial", contact("extra")+contact("0", "expired")),
                           (3, "full", many+contact("extra")), (4, "partial", contact("x")),
                           (4, "partial", contact("x", "rejected")), (5, "full", "")):
        yield "apply", doc(v, reg(rows), scope)

    # Reproducible stateful streams with gaps, stale versions, duplicate IDs,
    # other AORs, mixed terminations, extensions, and invalid suffixes.
    rng = random.Random(3680)
    for _ in range(96):
        yield "new", AOR, TARGET
        version = 0
        for _ in range(48):
            version += rng.choice((0, 1, 1, 1, 1, 2))
            scope = rng.choice(("full", "partial", "partial"))
            rows = ""
            for _ in range(rng.randrange(5)):
                target = rng.choice((TARGET, TARGET, TARGET, TARGET, TARGET+";transport=udp",
                                     TARGET+";x=A?a=b", "sip:other@x", "bad"))
                rows += contact(str(rng.randrange(6)), rng.choice(EVENTS), target)
            content = reg(rows, rid=rng.choice(("row", "row", "other")),
                          aor=rng.choice((AOR, AOR, AOR, AOR, "sip:other@x")),
                          state=rng.choice(("active", "active", "active", "terminated", "init")))
            if rng.randrange(8) == 0:
                content += reg(rid="foreign", aor="sip:v@other.invalid")
            if rng.randrange(15) == 0:
                content += "<registration/>"
            yield "apply", doc(version, content, scope) + ("<" if rng.randrange(35) == 0 else "")


def oracle(module, items):
    for operation, *args in items:
        if operation == "key":
            left, right = map(module.uri_key, args)
            yield f"{left is not None} {right is not None} {left == right}".lower()
        elif operation == "xml":
            try:
                ElementTree.fromstring(args[0])
            except (ValueError, ElementTree.ParseError):
                yield "false"
            else:
                yield "true"
        elif operation == "new":
            try:
                dialog = module.RegInfo(*args)
            except ValueError:
                yield "false"
            else:
                yield "true"
        else:
            assert operation == "apply"
            verdict = dialog.apply(*args)
            yield "\t".join((verdict, "-" if dialog.version is None else str(dialog.version),
                             str(dialog.synced).lower(), str(len(dialog.active)),
                             dialog.binding_event or "-", dialog.detail.value if dialog.detail else "-",
                             dialog.profile or "-"))


def encode(value):
    return (value if isinstance(value, bytes) else value.encode()).hex()


def main(command):
    if not command:
        raise SystemExit("Pass the release example command")
    items = list(cases())
    encoded = "".join("\t".join((op, *map(encode, args))) + "\n" for op, *args in items)
    start = time.monotonic()
    probe = subprocess.run(command, input=encoded, text=True, capture_output=True, check=True, timeout=90)
    elapsed = time.monotonic() - start
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    actual = probe.stdout.splitlines()
    assert len(actual) == len(items)
    for slot in ("a22x-volte", "a22x-volte2"):
        module, digest = source(slot)
        expected = list(oracle(module, items))
        failures = [i for i, (a, b) in enumerate(zip(expected, actual, strict=True)) if a != b]
        for i in failures[:10]:
            print(f"index={i} operation={items[i][0]} reference={expected[i]!r} result={actual[i]!r}")
        if failures:
            raise SystemExit(f"{slot} mismatches={len(failures)}")
        print(f"PASS {slot} sha256={digest} comparisons={len(items)}")
    verdicts = Counter(row.split("\t")[0] for row in actual if "\t" in row)
    details = Counter(row.split("\t")[5] for row in actual if "\t" in row)
    assert set(verdicts) == {"active", "lost", "resync", "unknown", "unchanged"}
    assert set(details) == {item.value for item in module.BindingDetail} - {"content-type", "empty"} | {"-"}
    print(json.dumps({"operations": Counter(i[0] for i in items), "verdicts": verdicts,
                      "details": details, "probe_seconds": round(elapsed, 4),
                      "probe_cpu_seconds": round(usage.ru_utime + usage.ru_stime, 4)}, sort_keys=True))


if __name__ == "__main__":
    main(sys.argv[1:])
