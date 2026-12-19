"""Offline transcript comparison. No daemon construction, bus or device access.

Compile the checked D18 methods verbatim in an isolated namespace. All test
invocations, cards, event floors, clocks and the final transport sink are local.
"""
import argparse
import ast
import hashlib
import itertools
import json
from collections import Counter
from pathlib import Path
import resource
import statistics
import subprocess
import time
from types import SimpleNamespace

A22X = Path(__file__).resolve().parents[2]
LIB = A22X / "modem-userspace/root-usr/lib/a22x/lib"
DAEMON = LIB / "a22x-d17-auto-v1/a22x-modemd.py"
CODEC = LIB / "a22x-modem/a22x_sms.py"
CASES = A22X / "native/tests/status_parity.py"
SHA = {
    DAEMON: "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9",
    CODEC: "8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1",
    CASES: "23d37bc8eb5b1e6894b1478b55490f2f136274a0f56b1ce7bdcfd5092805d3cb",
}


def checked(path):
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != SHA[path]:
        raise RuntimeError(f"unverified Python input {path.name}")
    return data


class Variant:
    def __init__(self, _signature, value):
        self.value = value

    def unpack(self):
        return self.value


def names(nodes, wanted):
    selected = {}
    for node in nodes:
        if isinstance(node, (ast.ClassDef, ast.FunctionDef)):
            name = node.name
        elif isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name):
            name = node.targets[0].id
        else:
            continue
        if name in wanted:
            selected[name] = node
    assert set(selected) == set(wanted)
    return list(selected.values())


def reference():
    daemon = ast.parse(checked(DAEMON))
    codec = {}
    exec(compile(checked(CODEC), CODEC, "exec"), codec)
    scope = dict(a22x_sms=SimpleNamespace(encode=codec["encode"]), V=Variant, PROPS={}, I="MM", print=lambda *a, **k: None)
    selected = names(daemon.body, ["Modemd", "PerSim", "PerSimRefused"])
    for cls in selected:
        if cls.name == "Modemd":
            cls.body = names(cls.body, ["message_call", "SMS_TIMEOUT", "sms_finish",
                                         "sms_abort_queue", "sms_expire", "send_next",
                                         "sms_reply", "sent"])
        if cls.name == "PerSim":
            cls.body = names(cls.body, ["lane_of", "same", "require", "guard",
                                         "check_send", "next_lane"])
    exec(compile(ast.Module(selected, []), DAEMON, "exec"), scope)
    return SimpleNamespace(**scope)


def fixtures():
    nodes = names(ast.parse(checked(CASES)).body, ["CENTRE", "LOOKUP", "SUBMIT", "event",
                                                "accepted", "trials", "token"])
    scope = dict(product=itertools.product)
    exec(compile(ast.Module(nodes, []), CASES, "exec"), scope)
    return SimpleNamespace(**scope)


class Invocation:
    def __init__(self, trial, serial):
        self.trial, self.serial, self.verdict = trial, serial, 0

    def finish(self, verdict):
        assert self.verdict == 0
        self.verdict = verdict
        self.trial.callbacks = 10 * self.trial.callbacks + self.serial

    def return_value(self, value):
        assert value is None
        self.finish(1)

    def return_dbus_error(self, name, text):
        verdict = {"Failed": 2, "Aborted": 3, "Timeout": 4, "WrongState": 5}[name.rsplit(".", 1)[-1]]
        assert ("Do not retry" in text) == (verdict in (3, 4))
        self.finish(verdict)


class Trial:
    def __init__(self, m):
        self.m = m
        m.PROPS.clear()
        self.now = self.lookups = self.parts = self.digest = self.callbacks = 0
        self.floor = [100, 100]
        self.cards = [object(), object()]
        self.calls = []
        self.d = d = object.__new__(m.Modemd)
        d.ref, d.outbox, d.sms = 0, [], {}
        d.owns_bus_name, d.present, d.blocked = True, True, False
        d.sms_pending, d.sms_centres, d.sms_uncertain = None, {}, set()
        d.centre = d.centre2 = None
        d.sms_clock = lambda: self.now
        d.sms_floor = lambda lane: self.floor[lane]
        d.command = self.consume
        d.update = lambda path, name, **values: m.PROPS[path][name].update(values)
        d.persim = object.__new__(m.PerSim)
        d.persim.owner, d.persim.owner_of = d, {}
        d.persim.card_now = lambda lane: (self.cards[lane], None)

    def consume(self, synthetic):
        # The isolated Python sink checks framing and folds bytes in memory.
        # Neither the command nor the generated data are retained or printed.
        _, lane, kind, _ = self.d.sms_pending
        family, payload = synthetic.split(" ", 1)
        assert family == ("raw", "raw1")[lane]
        if kind == 10:
            self.lookups += 1
            return
        assert kind == 1
        self.parts += 1
        frame = bytes.fromhex(payload)[3:]
        assert frame[0] == frame[2] == 2 and frame[1] in (1, 2)
        assert frame[3] == len(frame) - 4
        for value in (lane + 1, frame[1] - 1, *frame[4:]):
            self.digest = (self.digest * 257 + value) & ((1 << 64) - 1)

    def send(self, slot, length):
        d, m = self.d, self.m
        serial = len(self.calls) + 1
        invocation = Invocation(self, serial)
        self.calls.append(invocation)
        d.sms[serial] = {"attempted": False}
        d.persim.owner_of[serial] = (slot - 1, self.cards[slot - 1])
        fields = dict(State=0, PduType=2, Number="000", Text="a" * length, MessageReference=0,
                      Validity=(1, 720) if serial == 2 else (0, 0), DeliveryReportRequest=serial == 3)
        m.PROPS[serial] = {"MM.Sms": {name: Variant("", value) for name, value in fields.items()}}
        assert d.message_call(serial, "MM.Sms", "Send", (), invocation=invocation) is None

    def apply(self, op, *args):
        d = self.d
        if op in ("start", "enqueue"):
            self.send(*args)
        elif op == "event":
            slot, seq, cmd, kind, data = args
            lane = slot - 1
            self.floor[lane] = max(seq or 0, self.floor[lane])
            return d.sms_reply(lane, seq, cmd, kind, data)
        elif op in ("timeout", "tick"):
            self.now = 30 if op == "timeout" else args[0]
            d.sms_expire()
        elif op == "withdraw":
            self.cards[args[0] - 1] = object()
            d.sms_expire()
        elif op == "replace":
            self.cards[d.sms_pending[1]] = object()
            d.sms_expire()
        elif op == "abort":
            d.sms_abort_queue("Aborted")
        else:
            raise AssertionError("unknown fixture")
        return True

    def report(self, handled):
        d = self.d
        pending = d.sms_pending
        deadline = int(d.sms[pending[0][0]]["deadline"] * 1_000_000_000) if pending else 0
        state = [int(handled), pending[2] if pending else 0, pending[1] + 1 if pending else 0,
                 self.lookups, self.parts, self.digest, sum(1 << lane for lane in d.sms_uncertain),
                 self.callbacks, deadline]
        for call in self.calls:
            props = self.m.PROPS[call.serial]["MM.Sms"]
            state.extend([props["State"].unpack(), props["MessageReference"].unpack(), call.verdict])
        return tuple(state)


def queues(f):
    for first, second, n, k in itertools.product((1, 2), (1, 2), range(1, 4), range(1, 4)):
        lengths = [0, 1, 161, 307]
        prefix = [("start", first, lengths[n]), ("tick", 1), ("enqueue", second, lengths[k]),
                  ("tick", 2), ("enqueue", first, 1)]
        seq = {1: 100, 2: 100}

        def reply(slot, detail):
            seq[slot] += 1
            return f.event(slot, seq[slot], detail)

        for i in range(n + 1):
            for op in ("timeout", "abort", "replace"):
                yield "queue_" + op, prefix + [(op,), f.event(first, 150, f.SUBMIT)]
            prefix.append(reply(first, f.accepted(i)))
        if first != second:
            # Drop a queued owner while the other SIM still owns the head.
            yield "queue_stale_follower", (prefix[:5] + [("withdraw", second)] + prefix[5:]
                                            + [f.event(first, 180, f.SUBMIT)])
            # A skipped draft still consumes its UDH reference in D18.
            for length, parts in ((161, 2), (307, 3)):
                tail = [f.event(first, 180 + p, f.accepted(p)) for p in range(1, parts + 1)]
                yield "queue_skipped_ref", (prefix[:4] + [("enqueue", first, length),
                                               ("withdraw", second)] + prefix[5:] + tail)
                fresh = [("enqueue", first, length), f.event(first, 180, f.LOOKUP)] + tail
                yield "queue_aborted_ref", prefix[:4] + [("abort",)] + fresh
            prefix.append(reply(second, f.LOOKUP))
        prefix += [("tick", 29)]
        for i in range(1, k + 1):
            neg = f.event(second, seq[second] + 1, (0x0401, 3, bytes([0, 1, 0, 99])))
            last = f.event(first, 180, f.SUBMIT)
            yield "queue_rejected", prefix + [neg, last]
            yield "queue_second_timeout", prefix + [("tick", 31), last]
            prefix.append(reply(second, f.accepted(i)))
        prefix += [("tick", 31), reply(first, f.SUBMIT)]
        yield "queue_success", prefix


def measure(command, data, rows):
    """Measure the host fixture process including parsing and output formatting."""
    def cpu():
        usage = resource.getrusage(resource.RUSAGE_CHILDREN)
        return usage.ru_stime + usage.ru_utime

    samples = []
    rounds = 16
    for _ in range(5):
        before, start = cpu(), time.monotonic_ns()
        with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL) as child:
            for _ in range(rounds):
                child.stdin.write(data)
            child.stdin.flush()
            # Read memory counters of this test's own child only.
            fields = Path(f"/proc/{child.pid}/status").read_text().splitlines()
            high = next(int(line.split()[1]) for line in fields if line.startswith("VmHWM:"))
            child.stdin.close()
            assert child.wait(timeout=30) == 0
        samples.append(dict(cpu_ms=round((cpu() - before) * 1000, 3),
                            wall_ms=round((time.monotonic_ns() - start) / 1e6, 3),
                            peak_rss_kib=high))
    return dict(transitions=rows * rounds, runs=len(samples),
                median={k: statistics.median(v[k] for v in samples) for k in samples[0]})


def compare(program, sysroot, benchmark):
    f, ref = fixtures(), reference()
    rows, expected = [], []
    counts, verdicts = Counter(), Counter()
    for category, trial in itertools.chain(f.trials(), queues(f)):
        counts[category] += 1
        radio = Trial(ref)
        for index, row in enumerate(trial):
            rows.append(" ".join(map(f.token, row)) + "\n")
            expected.append((category, index, radio.report(radio.apply(*row))))
        assert not radio.d.outbox and radio.d.sms_pending is None
        assert all(call.verdict for call in radio.calls)
        verdicts.update(call.verdict for call in radio.calls)
    command = (["qemu-aarch64", "-L", str(sysroot)] if sysroot else []) + [str(program)]
    data = "".join(rows).encode("ascii")
    run = subprocess.run(command, input=data, check=True,
                         capture_output=True, timeout=60)
    outputs = run.stdout.splitlines()
    assert len(outputs) == len(expected)
    for (case, index, want), got in zip(expected, outputs):
        values = tuple(map(int, got.split()))
        assert values == want, (case, index, values, want)
    summary = dict(result="OFFLINE_PASS", physical="NOT_RUN", trials=sum(counts.values()),
                queue_trials=sum(n for key, n in counts.items() if key.startswith("queue_")),
                transitions=len(rows), callbacks=sum(verdicts.values()),
                verdicts=dict(zip(("confirmed", "failed", "aborted", "timeout", "wrong_state"),
                                  (verdicts[i] for i in range(1, 6)))),
                arch="arm64-qemu" if sysroot else "host",
                reference={p.name: sha for p, sha in SHA.items()},
                binary=hashlib.sha256(program.read_bytes()).hexdigest(),
                transcript=hashlib.sha256(run.stdout).hexdigest())
    if benchmark:
        if sysroot:
            raise ValueError("use a native process for measurements")
        summary["host_oracle"] = measure(command, data, len(rows))
    return summary


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test requires assertions")
    parser = argparse.ArgumentParser()
    parser.add_argument("program", type=Path)
    parser.add_argument("--sysroot", type=Path)
    parser.add_argument("--measure", action="store_true")
    args = parser.parse_args()
    print(json.dumps(compare(args.program.resolve(strict=True), args.sysroot, args.measure), sort_keys=True))
