"""Compare the actual Modemd CB reader and Popen arguments entirely in memory."""
import io
import runpy
from pathlib import Path
from types import SimpleNamespace

# Reuse the existing synthetic AST-only definitions and GSM/frame generator.
ref = runpy.run_path(str(Path(__file__).resolve().parents[3] / "cb-core/tests/reference.py"))
ns = ref["ns"]
Sink = ref["Sink"]
frame = ref["frame"]
calls = []
absent = object()
quiet = object()


def popen(args, *, stdin, stdout, stderr):
    assert stdin is stdout is stderr is quiet
    assert len(args) == 4 and args[0] == "a22x-notify"
    calls.append(":".join(s.encode().hex() for s in args[1:]))


def read_text(which):
    value = (head, rows)[which]
    if value is None:
        raise FileNotFoundError
    return value


def open_snapshot(path, *args, **kwargs):
    if path is absent and sec is not None:
        return io.BytesIO(sec.encode("ascii"))
    raise FileNotFoundError


ns.update(subprocess=SimpleNamespace(Popen=popen, DEVNULL=quiet),
          NOTIFY_COMMAND=("a22x-notify",), _read_text=read_text, open=open_snapshot)
ref["extract"](ref["SOURCE"], {"notify_user"}, ns, "Modemd")
Sink.notify_user = ns["notify_user"]


def record(n, serial, body="ok", page=0, channel=4380):
    return f"{n} 42 ipc0 040d/3 {frame(serial, channel, page, body).hex()}\n"


def stream(snapshots):
    global head, rows, sec
    sink = Sink()
    for i, (head, rows, sec) in enumerate(snapshots):
        calls.clear()
        sink.fault = False
        ref["clock"].ns = 10_000_000 + i * 15_000_000_000
        if not sink.cb_read():
            try:
                sink.cb_poll([r for _, r, _ in ns["_new_events"](absent, sink.cb_seq or 0)])
            except OSError:
                sink._radio_fault()
        raw = ["-" if v is None else v.encode().hex() for v in (head, rows, sec)]
        ref["emit"](i, *raw, int(sink.cb_dedicated),
                    "-" if sink.cb_seq is None else sink.cb_seq,
                    int(sink.fault), ",".join(calls))


one = record(1, 1, "Повідомлення\0A 😀")
page2 = record(2, 2, "β", 0x22)
page1 = record(3, 2, "α", 0x12)
three = one + page2 + page1
seed = ("v1 0 0\n", None, None)
stream([(None, None, None), (None, None, ""), (None, None, one),
        (None, None, one + page2), (None, None, three),
        (None, None, three + record(4, 2)),
        ("v1 1 4\n", one, record(5, 5)),
        ("v1 3 4\n", three, record(6, 6)),
        (None, None, record(7, 7)),
        ("bad\n", None, record(8, 8)), seed,
        ("v1 1 1\n", record(1, 4), None)])
stream([(None, None, one), (None, None, three + page1),
        (None, None, record(4, 4).replace("ipc0", "ipc1")),
        (None, None, record(5, 5).upper().replace("IPC0", "ipc0").replace("040D", "040d"))])
stream([seed, ("v1 0 0\n", "bad", None), ("v1 1 0\n", None, None),
        ("v1 1 0\n", one[:-1], None), ("v1 1 0\n", three, None),
        ("v1 2 0\n", three, None), ("v1 3 0\n", three, None)])
for bad in ("v2 0 0\n", "v1 0 1", "v1 0 +1\n", "v1 18446744073709551616 0\n"):
    stream([(None, None, ""), (bad, None, one), (None, None, one),
            seed, ("v1 1 0\n", one, None)])
for bad in ("", "bad\n", one.replace("ipc0", "ipc1"), one.replace("040d", "040D"),
            one.replace("1 42", "1 4294967296"), page2, one + one, one[:-2] + "\n"):
    stream([seed, ("v1 1 0\n", bad, one), ("v1 1 0\n", one, None)])
for mid in (0, 4380, 4381, 4393, 4398, 4399, 65535):
    a = record(1, 3, "Ім’я", 0x12, mid)
    b = record(2, 3, " ' $()\nβ", 0x22, mid)
    c = record(3, 4, "A\0B", 0, mid)
    stream([seed, ("v1 1 0\n", a, None), ("v1 3 0\n", a+b+c, None),
            ("v1 3 0\n", None, None)])
