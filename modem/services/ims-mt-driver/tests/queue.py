"""Synthetic input only. Run the existing Ims.queued_cancel implementation."""
from collections import deque
from pathlib import Path
import re
import runpy
import sys
from types import SimpleNamespace


def encode(items):
    return ",".join(text.encode().hex() for text in items) or "-"


def main(base):
    helpers = runpy.run_path("../ims-volte-in/tests/oracle.py")
    scope = {"re": re}
    extract = helpers["extract"]
    request = helpers["request"]
    extract(base / "ims.py", {"header", "headers"}, scope)
    extract(base / "ims.py", {"queued_cancel"}, scope, cls="Ims")
    offer = "v=0\r\nc=IN IP6 2001:db8::8\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\n"
    invite = request("INVITE", 1, offer)
    cancel = request("CANCEL", 1)
    others = [
        request("OPTIONS", 3, call_id="elsewhere"),
        request("CANCEL", 2),
        cancel.replace("z9hG4bK1", "z9hG4bK2"),
        request("CANCEL", 1, call_id="another"),
    ]
    for position in range(len(others) + 2):
        for packet in [cancel, cancel.replace("1 CANCEL", "01 CANCEL")]:
            messages = list(others)
            if position <= len(others):
                messages.insert(position, packet)
            fake = SimpleNamespace(pending=deque(messages, maxlen=32),
                                   _read_network=lambda timeout: None)
            chosen = scope["queued_cancel"](fake, invite)
            print(invite.encode().hex(), encode(messages), int(chosen is not None),
                  encode(fake.pending))


if __name__ == "__main__":
    main(Path(sys.argv[1]))
