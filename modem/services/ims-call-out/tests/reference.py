"""Host-only oracle. Run both unmodified call_out.py files on in-memory fixtures."""

from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
import sys
from types import ModuleType, SimpleNamespace

SOURCES = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
PROFILE = {
    "call_info": "a1<local>33",
    "codec": "00" + "cc" * 31,
    "codec_nb": "00" + "dd" * 31,
    "dtmf": "000102030405",
    "rtcp": "000091050000db010000aa",
    "rtcp_mt": "0033445566778899aabbff",
    "media_reset": "00" + "11" * 44 + "<mno>",
    "media_tail": "0a<mno>",
    "media_end": "00" + "22" * 44 + "<mno>",
    "mno_by_plmn": {"home": 0x4321, "other": 7},
}
IMS = SimpleNamespace(me="2001:db8::1", home_plmn="home")


class Fixture:
    CLOCK_BOOTTIME = 1

    def __init__(self, lane):
        self.port = f"ipc{lane}"
        self.seq = 10
        self.now = 0.0
        self.records = ""
        self.frames = []
        self.failure = (-1, "")
        source = SOURCES / ("a22x-volte2" if lane else "a22x-volte") / "call_out.py"
        code = compile(source.read_text(), str(source), "exec")
        shim = ModuleType("ims")
        shim.command = self.capture
        shim.last_seq = lambda: self.seq
        shim.pani = shim.pani_header = None
        shim.S, shim.LANE, shim.PORT = "fixture://", lane, self.port
        sys.modules["ims"] = shim
        self.ns = {"__file__": str(source), "open": self.open}
        old_path = sys.path[:]
        try:
            exec(code, self.ns)
        finally:
            sys.path[:] = old_path
        self.ns["time"] = self

    def time(self):
        return 0x010203040506 / 1000

    def sleep(self, seconds):
        self.now += seconds

    def clock_gettime(self, clock):
        assert clock == self.CLOCK_BOOTTIME
        return self.now

    def open(self, path):
        if path.endswith("/media-stock.json"):
            return StringIO(json.dumps(PROFILE))
        assert path == "fixture://sec"
        return StringIO(self.records)

    def capture(self, text):
        # This sink has no transport. Only the two synthetic frame fields
        # and the acknowledgement generated below are exposed to the test.
        prefix, frame = text.split()
        assert prefix == "raw"
        self.frames.append(frame)
        self.seq += 1
        at, fault = self.failure
        current = fault if len(self.frames) - 1 == at else ""
        if current == "failed":
            raise OSError("fixture")
        if current == "timeout":
            self.records = ""
            return
        verdict = "0001" if current == "refused" else "0080"
        self.records = f"{self.seq} test {self.port} 8001/2 {frame[:6]}{verdict}\n"

    def run(self, op, body, incoming, strict):
        ns = self.ns
        if op == "remote":
            result = ns["sdp_remote"](body)
            return "none" if result is None else f"{ns['v6'](result[0])}/{result[1]}"
        if op == "codec":
            _, names, pt = ns["audio_codec"](body)
            return f"{pt}/{names[pt]}"
        if op == "cycle":
            try:
                ns["media_start"](IMS, "2001:db8::2", 4800, body, incoming, strict=strict)
            finally:
                ns["media_stop"](strict=strict)
        elif op == "stop":
            ns["media_stop"](strict=strict)
        elif op == "prepare":
            ns["incoming_prepare"](IMS, strict=strict)
        elif op == "registered":
            if not ns["ims_state"](True):
                return "refused"
        elif op == "reset":
            ns["ims_state"](False)
        elif op.startswith("list"):
            state = None if op == "list" else int(op[4:])
            ns["call_list"]("+000", state, incoming)
        else:
            raise AssertionError(op)
        return "ok"

    def case(self, op, body="", incoming=False, strict=False, fault="none", at=-1):
        self.frames.clear()
        self.failure = (at, fault)
        with redirect_stdout(StringIO()):
            try:
                outcome = self.run(op, body, incoming, strict)
            except self.ns["MediaRefused"]:
                outcome = "refused"
            except ValueError:
                outcome = "invalid"
            except OSError:
                outcome = "failed"
        print(self.port, op, body.encode().hex(), int(incoming), int(strict), fault, at,
              outcome, ",".join(self.frames), sep="\t")


def vectors(f):
    wb = ("m=audio 4800 RTP/AVP 113 99 100 101\r\na=rtpmap:99 AMR-WB/16000/1\r\n"
          "a=fmtp:99 mode-set=0,3,3,8;octet-align=1\r\na=rtpmap:100 telephone-event/8000\r\n"
          "a=rtpmap:101 telephone-event/16000\r\nb=RS:4294967295\r\nb=RR:123\r\n")
    nb = "m=audio 4800 RTP/AVP 000 111\na=rtpmap:000 AMR/8000\na=rtpmap:111 telephone-event/8000\n"
    for host in ("2001:db8::2", "fe80::a%2", "bad", "::1", "192.0.2.1"):
        for port in ("1", "0", "00001", "65534", "65535", "-1", "999999"):
            f.case("remote", f"SIP\r\n\r\nc=IN IP6 {host}\r\nm=audio {port} RTP/AVP 1\r\n")
    f.case("remote", "c=IN IP6 ::1\r\n" + wb)
    for text in ("", "bad", wb, nb, wb.replace("/1\r", "/2\r"),
                 wb.replace("RTP/AVP", "RTP/SAVP"), nb.replace("000", "128"),
                 nb.replace("000", "127"), nb.replace("000", "+1"), nb.upper(),
                 wb.replace("99 100", "100 99"), wb.replace("0,3,3,8", "0,,3"),
                 nb + "a=rtpmap:000 other\n", nb + "a=fmtp:000 mode-set=8\n",
                 nb.replace("000 111", "000") + "b=RS:4294967296\nb=RR:00000000001\n"):
        f.case("codec", text)
        for incoming in (False, True):
            f.case("cycle", text, incoming)
    for mode in range(9):
        for text, pt in ((wb, 99), (nb, "000")):
            f.case("cycle", text + f"a=fmtp:{pt} mode-set={mode}\n", True, True)
    for incoming in (False, True):
        for op in ("list", "list1", "list3", "list4", "list5"):
            f.case(op, incoming=incoming)
        for strict in (False, True):
            for fault in ("refused", "timeout", "failed"):
                for step in range(10):
                    f.case("cycle", wb, incoming, strict, fault, step)
    for op, count in (("prepare", 2), ("stop", 3), ("registered", 3), ("reset", 5)):
        for strict in (False, True):
            f.case(op, strict=strict)
            for fault in ("refused", "timeout", "failed"):
                for step in range(count):
                    f.case(op, strict=strict, fault=fault, at=step)


for lane in (0, 1):
    vectors(Fixture(lane))
