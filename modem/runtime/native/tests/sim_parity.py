"""Differential checks against the frozen Python collector on synthetic files."""
import hashlib
import itertools
import json
import os
import subprocess

from runner import SYSROOT, command
from sim_fixture import (ATR, BOOT, COMMIT, Compare, NAMES, ORACLE, PRESENCE, PROGRAM, RUNTIME,
                         SHA, STATUS, SYNTHETIC_PROOF, UICC, VALUES, process, send, source, tree)


def lifecycle(raw):
    with tree() as test, process(test) as proc:
        c = Compare(test, proc, raw)
        assert c.tick(100_000_000) == "1 100"
        first = c.view()
        assert first["live"]["state"] == "LIVE" and first["physical_card_confirmation"] is None
        assert c.tick(999_999_999) == "0 100"
        assert c.tick(1_000_000_000) == "1 100"
        assert c.tick(999_999_999) == "1 100"
        for path in (test.rust[0], test.python[0]):
            path.unlink()
        assert c.tick() == "1 100"
        for path in (test.rust[0], test.python[0]):
            path.write_bytes(b"{}")
        assert c.tick() == "1 100"
        initial = [path.stat().st_ino for path in test.rust[1:]]
        c.close()
        c.tick()
        assert [path.stat().st_ino for path in test.rust[1:]] == initial
        # A previous producer recorded a printable string inside the
        # successful receipt. Preserve it across a failed newer attempt.
        note = "one two three four five six seven"
        assert note.count(" ") == 6
        for history in (test.rust[2], test.python[2]):
            saved = json.loads(history.read_bytes())
            saved["last_success"]["report"]["note"] = note
            history.write_text(json.dumps(saved, separators=(",", ":")) + "\n")
        c.close()
        test.change(2, UICC.replace(b"FILE_READ", b"GENERIC_RESPONSE").replace(b"144", b"0"))
        test.change(3, b"SIM1 state=RESET bytes=0 convention=NONE source=NONE\n")
        c.tick()
        current = c.view()
        assert current["uicc_file_history"]["last_success"]["report"]["result"] == "FILE_READ"
        assert current["uicc_file_history"]["last_success"]["report"]["note"] == note
        assert current["atr_history"]["last_valid"]["report"]["result"] == "VALID"
        c.close()
        c.tick()
        for i in range(len(NAMES)):
            test.change(i, None)
            c.tick()
            c.view()
        assert c.view()["live"]["state"] == "NO_ENDPOINTS"
        test.driver.rmdir()
        assert c.tick() == "1 250"
        assert c.view()["live"]["state"] == "NO_LIVE_MODEM"
        test.driver.mkdir()
        test.reset()
        c.tick()
        before = c.ns
        saved = test.driver.with_name("standby")
        test.driver.rename(saved)
        test.driver.write_bytes(b"not-a-driver")
        for dt, expected in ((-1, "UNAVAILABLE"), (0, "collector"),
                             (2_500_000_000, "collector"), (2_500_000_001, "UNAVAILABLE")):
            assert c.view(before + dt)["source"] == expected
        test.boot.write_text(BOOT[:-1] + "c\n")
        c.close()
        assert c.view(before)["source"] == "UNAVAILABLE"
        assert c.tick() == "1 250"
        test.driver.unlink()
        saved.rename(test.driver)
        c.tick()
        assert c.view()["live"]["boot_id"] == BOOT[:-1] + "c"
        test.proof.write_bytes(SYNTHETIC_PROOF)
        assert c.view()["physical_card_confirmation"] is None
        test.proof.write_bytes(SYNTHETIC_PROOF + b"\n")
        assert c.view()["physical_card_confirmation"] is None
        test.proof.unlink()
        test.proof.symlink_to(test.rust[1])
        assert c.view()["physical_card_confirmation"] is None
        return c.stats()


def labels(raw):
    with tree() as test, process(test) as proc:
        c = Compare(test, proc, raw)

        def one(i, data):
            test.change(i, data)
            c.tick()
            if c.samples % 47 == 0:
                c.view()

        for i, original in enumerate(VALUES):
            for bad in (None, b"", b"\xff\n", original[:-1], original + b"\n",
                        b"1" * 513, b"SYNTHETIC_RESTRICTED_FIELD\n"):
                one(i, bad)
            one(i, original)
        for card, identifier in itertools.product((b"NO_REPORT", b"REPORTED", b"other"),
                                                   (b"NO_REPORT", b"READ", b"other")):
            one(0, PRESENCE.replace(b"REPORTED", card).replace(b"READ", identifier))
        one(0, PRESENCE)
        m = c.python.module
        for card in sorted(m.CARD):
            amount = 0 if card == "NO_REPORT" else 7
            for query in sorted(m.QUERY) + [None, "NO_REPORT", "OTHER"]:
                suffix = "" if query is None else " query=" + query
                one(1, f"SIM1 {card} events={amount} latest={card}{suffix}\n".encode() + STATUS.splitlines(True)[1])
        for amount in (b"00", b"01", b"0", b"1", b"4294967295", b"4294967296", b"-1"):
            one(1, STATUS.replace(b"events=2", b"events=" + amount))
        for bad in (STATUS.replace(b"SIM2", b"SIM1"), STATUS.replace(b"NOT_SENT", b"OTHER"),
                    STATUS.replace(b"latest=INIT_COMPLETE", b"latest=PIN_REQUIRED")):
            one(1, bad)
        one(1, STATUS)
        for variant in ("NOT_SENT", "APPS_PENDING", "USIM_APP", "FILE_PENDING", "FILE_READ",
                        "GENERIC_RESPONSE", "FILE_STATUS", "UNSUPPORTED", "RESET", "NO_APPS", "RX_GAP", "OTHER"):
            for sent, reply, file_sent, file_reply, attempted in itertools.product((0, 1), repeat=5):
                row = f"SIM1 state={variant} apps_sent={sent} apps_reply={reply} file_sent={file_sent} "
                row += f"file_reply={file_reply} sw1=144 sw2=0 terminal=1 tx_attempted={attempted}\n"
                one(2, row.encode())
        for sw in ("000", "144", "255", "256", "1234", "-1"):
            one(2, UICC.replace(b"144", sw.encode()))
        one(2, UICC)
        for state, size, convention, kind in itertools.product(
                ("NOT_SENT", "PENDING", "VALID", "GENERIC_RESPONSE", "INVALID", "RESET", "OTHER"),
                ("0", "1", "2", "33", "34", "99", "01"),
                ("NONE", "DIRECT", "INVERSE"), ("NONE", "LIVE", "TERMINAL")):
            one(3, f"SIM1 state={state} bytes={size} convention={convention} source={kind}\n".encode())
        one(3, ATR)
        for text in (RUNTIME.replace(b"finished=0", b"finished=1"), RUNTIME.replace(b"attempted=1", b"attempted=0"),
                     RUNTIME.replace(b"enabled=1", b"enabled=0"), RUNTIME.replace(b"result=0", b"result=-15"),
                     RUNTIME.replace(b"result=0", b"result="), RUNTIME + b"ignored=\xff\n",
                     RUNTIME + b"x" * 1024, RUNTIME[:-1] + b" " * 480 + b"\n"):
            one(4, text)
            c.view()
        one(4, RUNTIME)
        c.view()
        assert all(b"SYNTHETIC_RESTRICTED_FIELD" not in p.read_bytes() for p in test.rust)
        return c.stats()


def fault_paths():
    def attempt(test, injection=None):
        args = command(ORACLE) + [str(test.root)]
        if injection is not None:
            args = ["strace", "-qq", "-e", "trace=fsync", "-e",
                    f"inject=fsync:error=EIO:when={injection}", *args]
        job = subprocess.run(args, input="sample 100000000\nquit 0\n", text=True, timeout=10,
                             capture_output=True)
        assert job.returncode and job.stdout == "READY\n", job
        if injection is not None:
            assert "INJECTED" in job.stderr and "EIO" in job.stderr
        for parent in (test.rust[0].parent, test.rust[1].parent):
            assert not list(parent.glob(".*.tmp"))

    with tree() as test, process(test) as proc:
        assert send(proc, "sample 100000000") == "1 100"
        before = [file.read_bytes() for file in test.rust]
        attempt(test)
        assert before == [file.read_bytes() for file in test.rust]
    for name in ("symlink", "links", "fifo", "partial", "duplicate", "oversize"):
        with tree() as test:
            target = test.rust[1]
            decoy = test.root / "other"
            decoy.write_bytes(b"synthetic-destination")
            if name == "symlink":
                target.symlink_to(decoy)
            elif name == "links":
                target.hardlink_to(decoy)
            elif name == "fifo":
                os.mkfifo(target)
            else:
                target.write_bytes({"partial": b'{"a":', "duplicate": b'{"a":1,"a":2}',
                                    "oversize": b" " * 4097}[name])
            attempt(test)
            assert not test.rust[0].exists() and decoy.read_bytes() == b"synthetic-destination"
    invalid_rows = [b'{"bad key":"ok"}', b'{"a":"bad\\t"}', b'{"a":"\t"}', b'{"a":"\0"}',
                    b'{"a":"\xff"}', b'{"a":"\x7f"}', b'{"a":"\r"}', b'{"a":"\n"}']
    for row in invalid_rows:
        with tree() as test:
            test.rust[2].write_bytes(row)
            attempt(test)
            assert test.rust[2].read_bytes() == row and not test.rust[0].exists()
    # Fail one fsync at a time in each of the three histories. The
    # current file can appear only after durable history succeeds.
    for index in range(1, 7):
        with tree() as test:
            attempt(test, index)
            assert not test.rust[0].exists()
            for item in test.rust[1:]:
                if item.exists():
                    assert json.loads(item.read_bytes())
            with process(test) as fresh:
                assert send(fresh, "sample 200000000") == "1 100"
            assert all(file.is_file() for file in test.rust)
    return dict(blocked_second_owner=1, invalid_destinations=6, invalid_legacy=len(invalid_rows), failed_sync=6, resumed=6)


def cli():
    for argument, expected in (("--help", 0), ("--version", 0), ("--unknown", 2)):
        job = subprocess.run(command(PROGRAM) + [argument], capture_output=True, timeout=5)
        assert job.returncode == expected
        if argument == "--help":
            assert b"--collect" in job.stdout
        if argument == "--version":
            assert job.stdout == b"a22x-sim 0.1.1\n"
    binary = PROGRAM.read_bytes()
    for word in (b"/tmp/a22x-sim-lab-", b"42db674780c2cffc3c2cf0b5cad05b5a", b"/dev/tty",
                 b"org.freedesktop.", b"/sys/kernel/debug/a22x_sms", b"SIM_ORACLE"):
        assert word not in binary
    import re
    legacy_pin = re.search(rb"PHYSICAL_DIGEST = '([0-9a-f]{64})'", source())[1]
    assert legacy_pin not in binary and bytes.fromhex(legacy_pin.decode()) not in binary
    assert b"physical-sim1.json" not in binary
    return hashlib.sha256(binary).hexdigest()


if __name__ == "__main__":
    if not __debug__ or os.getuid() == 0:
        raise SystemExit("use ordinary account and enabled assertions")
    raw = source()
    program = cli()
    result = dict(lifecycle=lifecycle(raw), labels=labels(raw), faults=fault_paths())
    assert program == cli()
    print(json.dumps(dict(result="OFFLINE_PASS", program=program, source_commit=COMMIT, reference=SHA,
                          qemu=bool(SYSROOT), physical="NOT_RUN", input="synthetic", results=result,
                          oracle=hashlib.sha256(ORACLE.read_bytes()).hexdigest()), sort_keys=True))
