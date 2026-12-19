"""Re-use verified Rust transcripts. Exercise the original Python entry points."""
import argparse
import ast
import hashlib
import itertools
import json
from pathlib import Path
import runpy
import subprocess
from types import SimpleNamespace as Obj

from compare import DAEMON, PINS, ROOT


def sha(data):
    return hashlib.sha256(data).hexdigest()


def additions(data):
    classes = {"Modemd": ["modem_message", "sms_list"], "PerSim": ["publish_messages"]}
    nodes = []
    for node in ast.parse(data).body:
        if isinstance(node, ast.ClassDef) and node.name in classes:
            node.body = [m for m in node.body if getattr(m, "name", "") in classes[node.name]]
            assert len(node.body) == len(classes[node.name])
            nodes.append(node)
    ns = dict(V=lambda _, value: value, MODEM=1, MODEM2=2, I="MM")
    exec(compile(ast.Module(nodes, []), DAEMON.name, "exec"), ns)
    return Obj(**ns)


def queue(out, extra, binary, runner, source):
    q = Obj(**{k: v for k, v in runpy.run_path(str(ROOT / "sms-core/tests/parity.py")).items()
               if not k.startswith("_")})
    f = q.fixtures()
    service = Obj(**runpy.run_path(str(ROOT / "sms-service/tests/differential.py")))
    scope = service.reference(source)
    ref = Obj(**scope)
    ref.Modemd.modem_message = extra.Modemd.modem_message
    commands, rows = [], []
    trials = forwarded = callbacks = 0
    for _, steps in itertools.chain(f.trials(), q.queues(f)):
        t = q.Trial(ref)
        trials += 1
        for step in steps:
            commands.append(" ".join(map(f.token, step)) + "\n")
            if step[0] == "event":
                _, slot, seq, cmd, kind, body = step
            if (step[0] == "event" and slot == 1 and
                    (cmd in (0x040a, 0x0401) or
                     cmd == 0x8001 and len(body) >= 5 and body[:2] in (b"\x04\x01", b"\x04\x0a"))):
                t.d.call_seq = seq
                t.floor[0] = max(seq or 0, t.floor[0])
                t.d.modem_message(cmd, kind, body)
                forwarded += 1
                handled = True
            else:
                handled = t.apply(*step)
            rows.append(" ".join(map(str, t.report(handled))) + "\n")
        assert not t.d.outbox and t.d.sms_pending is None
        before = t.report(True)
        t.d.sent(True, 222)
        for call in t.calls:
            t.d.sms_finish(call.serial, True, 222)
            callbacks += 1
        assert t.report(True) == before

    actual = subprocess.run([*runner, binary], check=True, input="".join(commands).encode(),
                            stdout=subprocess.PIPE, timeout=30).stdout
    expected = "".join(rows).encode()
    assert expected == actual and sha(actual) == "6b7a832fb33b6319ed24d0e2f032f09b29e453c5ceb4470a433c7ee6a33f3ec6"
    (out / "queue.rows").write_bytes(actual)
    return dict(trials=trials, forwarded=forwarded, callbacks=callbacks, rows=len(rows),
                python=sha(expected), rust=sha(actual), binary=sha(binary.read_bytes()))


def lists(out, extra, binary, runner, source):
    tester = Obj(**runpy.run_path(str(ROOT / "sms-service/tests/differential.py")))
    scope = tester.reference(source)
    fixture = scope["Modemd"]
    fixture.sms_list = extra.Modemd.sms_list
    scope["PerSim"].publish_messages = extra.PerSim.publish_messages
    transcript = subprocess.run([*runner, binary], check=True, stdout=subprocess.PIPE, timeout=90).stdout
    assert sha(transcript) == "b5544fae576762b98d634e9779459ad8d3b43a0c257b4413ac2a793297990c3a"
    (out / "service.rows").write_bytes(transcript)
    rust = [int(x.split()[2]) for x in transcript.splitlines() if x.startswith(b"O ")]
    python = []
    for mode, sms, voice, modem, _, _ in itertools.product(range(3), range(3), range(3), (1, 2),
                                                           range(3), range(9)):
        t, prefs, *_ = tester.fixture(scope, mode, sms, voice)
        d, p = t.d, t.d.persim
        del d.sms_list  # remove the test double, execute Modemd.sms_list
        properties = {}
        d.update = lambda slot, iface, Messages: properties.update({slot: Messages})
        for slot in (modem, 1):
            path, = d.message_call(slot, p.MSG, "Create", [{"number": "00", "text": "AB"}]).unpack()
            prefs["sms"] = 2 - p.lane_of(path)
        # Both path IDs are 1 or 2. Their sums identify membership without collisions.
        assert all(paths == sorted(set(paths)) for paths in properties.values())
        python.append(10*sum(properties[1])+sum(properties[2]))
        if mode == 0 and modem == 1:
            d.persim = None
            properties.clear()
            d.sms_list()
            assert properties == {1: [1, 2]} and python[-1] == 30
    assert python == rust
    data = json.dumps(rust).encode()
    (out / "lists.rows").write_bytes(data)
    return dict(rows=len(rust), python=sha(json.dumps(python).encode()), rust=sha(data),
                rust_transcript=sha(transcript))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("service", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--sysroot", type=Path)
    parser.add_argument("--source", type=Path, default=DAEMON)
    args = parser.parse_args()
    runner = ["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []
    data = args.source.read_bytes()
    assert sha(data) in PINS
    extra = additions(data)
    proof = dict(source=sha(data), queue=queue(args.out, extra, args.binary, runner, args.source),
                 lists=lists(args.out, extra, args.service, runner, args.source))
    (args.out / "replay.json").write_text(json.dumps(proof, indent=2)+"\n")
    print(proof)


if __name__ == "__main__":
    main()
