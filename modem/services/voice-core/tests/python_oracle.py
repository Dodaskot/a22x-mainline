"""Generate deterministic synthetic cases from the unchanged Python functions.

Do not import the daemon. Only the pure decision functions are compiled here.
The fake object implements a two-entry, in-memory call inventory and nothing
that can send a command, contact a bus, or open a device.
"""
import ast
from hashlib import sha256
import os
import itertools
from pathlib import Path
import random
import re

source = (Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
          / "a22x-d17-auto-v1/a22x-modemd.py")
if baseline := os.environ.get("A22X_VOICE_BASELINE"):
    source = Path(baseline)
    data = source.read_bytes()
    assert sha256(data).hexdigest() == "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"
else:
    data = source.read_bytes()
tree = ast.parse(data, str(source))
functions = [n for n in tree.body if getattr(n, "name", "") in ("PerSimRefused", "call_destination")]
daemon = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "Modemd")
daemon.body = [n for n in daemon.body if getattr(n, "name", "") in
               ("call_by_id", "cs_list_rows", "cs_apply_list", "claim_voice", "cs_changed", "cs_admit")]
assert len(functions) == 2 and len(daemon.body) == 6
env = {"re": re, "V": lambda _, value: value, "I": "test"}
exec(compile(ast.Module(functions + [daemon], type_ignores=[]), str(source), "exec"), env)


class Model(env["Modemd"]):
    RINGING_OUT, RINGING_IN, ACTIVE, HELD, WAITING, TERMINATED = range(2, 8)
    present = owns_bus_name = True
    blocked = False
    applied = False

    def __init__(self, initial, proof):
        self.calls = {}
        self.effects = []
        self.stages = []
        self.values = {}
        for ident, direction, state, number in initial:
            path = len(self.calls)
            self.calls[path] = ident
            self.values[path] = dict(State=state, Direction=direction, Number=number)
        self.cs_query = tuple(self.calls) if proof & 1 else None
        self.cs_action = (object(), {p: self.call_value(p) for p in self.calls}) if proof & 2 else None
        self.cs_enabled = bool(proof & 4)
        self.cs_closing = {}
        self.cs_recheck = False
        self.voice_attempts = {}
        self.now = 0

    def voice_clock(self):
        return self.now

    def call_live(self):
        return [p for p in self.calls if self.call_value(p) not in (0, 7)]

    def call_value(self, p, key="State"):
        return self.values[p][key]

    def call_state(self, p, state, reason, **kw):
        assert kw == {"batch": True}
        self.effects.append(f"state:{p}:{state}:{reason}")
        self.values[p]["State"] = state

    def call_add(self, direction, number):
        p = len(self.calls)
        self.effects.append(f"add:{p}:{direction}:{number}")
        self.calls[p] = None
        self.values[p] = dict(State=0, Direction=direction, Number=number)
        return p

    def update(self, path, _, **kw):
        self.effects.append(f"number:{path}:{kw['Number']}")
        self.values[path].update(kw)

    def announce(self, path):
        self.effects.append(f"announce:{path}")

    def audio(self):
        phases = "".join(str(self.call_value(p)) for p in self.call_live())
        self.stages.append(f"audio:{phases}:{int(bool(self.cs_action))}:{int(bool(self.cs_closing))}")

    def cs_changed(self, *, from_list):
        super().cs_changed(from_list=from_list)
        self.stages.append(f"changed:{int(bool(self.cs_action))}:{int(bool(self.cs_closing))}")
        self.applied = from_list

    def ims_owns_voice(self):
        return False

    def snapshot(self):
        return ";".join(f"{n if n is not None else -1},{self.call_value(p,'Direction')},"
                        f"{self.call_value(p)},{self.call_value(p,'Number')}"
                        for p, n in self.calls.items())


def row(n, direction, state, text=b"", ton=0, conference=0):
    return bytes([0, 0, n, direction, state, conference, len(text), ton]) + text


def cases():
    yield b""
    yield b"\x00"
    yield b"\x03"
    yield b"\x01" + row(1, 0, 1, conference=1)
    for n, d, state in itertools.product((1, 2, 3, 255), range(3), range(9)):
        yield b"\x01" + row(n, d, state)
    for number, ton in itertools.product((b"", b"+55", b"55", b"*#", b"55\0\0",
                                         b"\x80", b"\0a", b"+", b"55+"), (0, 16)):
        yield b"\x01" + row(1, 0, 5, number, ton)
    for da, db, sa, sb in itertools.product(range(2), range(2), range(1, 8), range(1, 8)):
        yield b"\x02" + row(1, da, sa) + row(2, db, sb, b"55")
    yield b"\x02" + row(1, 1, 1) + row(1, 0, 5)
    packet = b"\x02" + row(1, 1, 1) + row(2, 0, 6, b"55")
    for n in range(1, len(packet)):
        yield packet[:n]
    yield packet + b"\0"


def stock(packet):
    """The one intended difference. The modem reports an incoming call as 2,
    which D18 refused. The stock rule is MT = (direction != 1)."""
    data, at = bytearray(packet), 1
    for _ in range(min(data[0], 2) if data else 0):
        if at + 8 > len(data):
            break
        if data[at + 3] == 2:
            data[at + 3] = 0
        at += 8 + data[at + 6]
    return bytes(data)


def emit():
    rng = random.Random(177)
    numbers = ["", " ", "+", "+1 (555) 0101", "*#*", "+1#", "3+1", "5\n", "５", "+ ( ) 5",
               "9" * 80, "+" + "9" * 80, "9" * 81, " " * 127 + "5", " " * 128 + "5"]
    numbers.extend("".join(rng.choices("0123456789+*# .()-", k=rng.randrange(1, 120)))
                   for _ in range(1024))
    for raw in numbers:
        try:
            expected = env["call_destination"]({"number": raw})
        except env["PerSimRefused"] as error:
            expected = "!" + error.error
        print("D", raw.encode().hex(), expected, sep="|")

    for action, elapsed in itertools.product(("Start", "Accept", "Hangup"), (0, 29, 30, 3600)):
        m = Model([], 0)
        m.claim_voice(1, action)
        m.now = elapsed
        try:
            m.claim_voice(1, action)
            raise AssertionError("unexpected duplicate admission")
        except env["PerSimRefused"] as error:
            print("A", action, elapsed, error.error, sep="|")

    rosters = [
        [(None, 1, 3, "")], [(None, 2, 1, "55")], [(1, 2, 2, "55")],
        [(1, 2, 4, "55")], [(1, 1, 4, "")], [(1, 1, 3, "+55")],
        [(1, 2, 4, "55"), (2, 1, 6, "55")], [(1, 1, 5, "55"), (2, 1, 4, "55")],
    ]
    for initial, proof in itertools.product(rosters, (0, 1, 2, 4, 5, 6, 7)):
        for data in cases():
            model = Model(initial, proof)
            old = model.snapshot()
            parsed = model.cs_list_rows(stock(data))
            model.cs_apply_list(stock(data))
            assert model.applied or old == model.snapshot()
            assert model.applied == bool(model.effects)
            assert (model.cs_query is None) == (model.applied or not (proof & 1))
            print("L", old, proof, data.hex(), int(parsed is not None),
                  model.snapshot() if model.applied else "-", ";".join(model.effects),
                  ";".join(model.stages), sep="|")


if __name__ == "__main__":
    emit()
