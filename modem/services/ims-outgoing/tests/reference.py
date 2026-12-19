"""Use the unmodified Service.outgoing functions and the shared synthetic queues."""
import contextlib
import io
import runpy
import sys
from pathlib import Path

base = Path(__file__).resolve().parents[2]
stream = io.StringIO()
with contextlib.redirect_stdout(stream):
    oracle = runpy.run_path(str(base / "ims-mo-driver/tests/reference.py"))

for line in stream.getvalue().splitlines():
    lane, case, trace = line.split("\t")
    if case[0].isdigit():
        print(line)

# No radio observation was supplied in this fixture.
sys.modules["call_out"].pani_header = lambda: ""
for lane in ("a22x-volte", "a22x-volte2"):
    for version in (2, 3, 9, 29, 1 << 32, (1 << 63) + 1):
        print(lane, f"v{version}", oracle["early_offer"](lane, version), sep="\t")
