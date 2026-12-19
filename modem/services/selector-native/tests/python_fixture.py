# SPDX-License-Identifier: GPL-2.0-or-later
"""One synthetic measurement, without invoking any selected helper."""
from pathlib import Path
import os
import sys

if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
    raise SystemExit("use python3 -IB")
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "portable"))
import runtime as rt
import payload as p

action, base, pin = sys.argv[1:]
root = Path(base)
assert root.is_absolute() and root != Path("/")
owner = os.geteuid()
assert p.read(root, ".a22x-selector-fixture", owner=owner, limit=96, private=True) == (
    b"synthetic-selector-v2-reviewed-units\n")
media = dict(zip(p.MEDIA, (b"synthetic first\n", b"synthetic second\n"), strict=True))
if action == "measure-select":
    result = rt.snapshot(root, owner, pin, media, rt.choice(root, owner))
elif action == "measure-verify":
    result = rt.verify_snapshot(root / rt.SELECTED, owner, media, boot_pin=pin)
else:
    raise SystemExit("unknown measurement")
data = p.canonical(result)
values = {}
for line in Path("/proc/self/status").read_text().splitlines():
    name, _, raw = line.partition(":")
    if name in {"VmHWM", "VmRSS", "RssAnon"}:
        number, unit = raw.split()
        assert unit == "kB"
        values[name] = int(number)
print(values["VmHWM"], values["VmRSS"], values["RssAnon"], file=sys.stderr)
sys.stdout.buffer.write(data)
