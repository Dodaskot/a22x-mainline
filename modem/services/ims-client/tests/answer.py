"""Original MM handoff on a synthetic call and a recording in-memory pipe."""
import ast
from pathlib import Path
import sys
from types import SimpleNamespace as Record

source, output = map(Path, sys.argv[1:])
tree = ast.parse(source.read_bytes(), str(source))
daemon, = (c for c in tree.body if isinstance(c, ast.ClassDef) and c.name == "Modemd")
names = {"voice_call", "claim_voice", "hangup_call", "volte_hangup", "ims_send", "ims_event"}
methods = [f for f in daemon.body if isinstance(f, ast.FunctionDef) and f.name in names]
assert {f.name for f in methods} == names


class Refused(Exception):
    pass


g = dict(PROPS={"fixture": {"mm.Call": {}}}, I="mm", PerSimRefused=Refused,
         time=Record(monotonic_ns=lambda: 0), print=lambda *a, **k: None)
exec(compile(ast.Module(methods, type_ignores=[]), str(source), "exec"), g)
Owner = type("Owner", (), {name: g[name] for name in names})
rows = []
for seq in ("ah", "aahhh", "ahve", "ahvhe", "avhhe", "aheha", "avhe", "aeha", "hhve", "haeh"):
    state = 3
    writes = []
    active = []

    def change(path, value, reason):
        global state
        state = value
        if state == 4:
            active.append(value)

    g["PROPS"]["fixture"]["mm.Call"]["State"] = Record(unpack=lambda: state)
    s = Owner()
    s.__dict__.update(ims_proc=Record(poll=lambda: None, stdin=Record(write=writes.append, flush=lambda: None)),
                      owns_bus_name=True, present=True, blocked=False, voice_attempts={}, voice_clock=lambda: 1,
                      voice_lane=lambda _: 0, multi_key=lambda _: None, volte_path="fixture", calls={"fixture": True},
                      call_value=lambda *_: 1, call_state=change, ims_stopping=False, ims_pending_end=False,
                      multi_paths={}, multi_draining=False, ims_dial_key=None, ACTIVE=4, RINGING_IN=3,
                      RINGING_OUT=2, TERMINATED=7, WAITING=6)
    for symbol in seq:
        try:
            if symbol in "ah":
                s.voice_call("fixture", "mm.Call", "Accept" if symbol == "a" else "Hangup", ())
            else:
                s.ims_event("active" if symbol == "v" else "ended local")
        except Refused:
            pass
    assert writes.count("hangup\n") <= 1
    assert writes.count("answer\n") <= 1
    rows.append(f'{seq}|{"".join(v[0] for v in writes)}|{len(active)}|{int(bool(s.volte_path or s.ims_pending_end))}\n')
output.write_text("".join(rows), encoding="ascii")
print("ims_send answer/hangup sequences", len(rows))
