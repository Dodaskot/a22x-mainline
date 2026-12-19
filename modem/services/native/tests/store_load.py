"""Exercise both private APIs while the disk worker awaits its owner."""
import hashlib
import json
from statistics import median
import subprocess
import time

import dbus

from private_fixture import fixture, MM, OF, MROOT, TEST, MODEM, CALL, SMS, MSG, VOICE, PROGRAM
from runner import SYSROOT

NUMBER = "00000001"
M1, M2 = MROOT + "/Modem/42", MROOT + "/Modem/17"


def refused(f, method, name):
    try:
        f.test(method)
    except dbus.DBusException as error:
        assert error.get_dbus_name() == TEST + ".Error." + name
        return
    raise AssertionError("unexpected acceptance")


def setup(f):
    f.command.append("--synthetic-inbox")
    f.start()
    f.line(1,8,"home")
    f.line(2,14,"roaming")
    assert f.bus.get_name_owner(MM) == f.bus.get_name_owner(OF)


def blocked(f):
    f.test("StoreBatch")
    end = time.monotonic() + 8
    while not (f.socket.parent / "confirming.v1").is_file():
        assert time.monotonic() < end
        time.sleep(.002)
    refused(f, "StoreBatch", "InProgress")


def cycle(f, index):
    m, slot, generation = (M2, 2, 14) if index % 2 else (M1, 1, 8)
    f.cli("-m",m,"--voice-create-call=number="+NUMBER)
    call, = f.mm(m,VOICE,"ListCalls")
    f.expect(slot,generation,"dial")
    f.cli("-o",call,"--start")
    assert f.get(call,CALL,"State") == 1
    radio = "/radio_orange" if slot==2 else "/radio_blue"
    (child, _), = f.of(radio,"VoiceCallManager","GetCalls")
    f.expect(slot,generation,"hangup")
    f.of(child,"VoiceCall","Hangup")
    assert f.get(call,CALL,"State") == 7
    f.mm(m,VOICE,"DeleteCall","o",call)
    sms = f.mm(m,MSG,"Create","a{sv}", {"number":NUMBER,"text":"fixture"})
    f.expect(slot,generation,"send")
    f.cli("-s",sms,"--send")
    assert f.get(sms,SMS,"State") == 5
    f.mm(m,MSG,"Delete","o",sms)


def pressure(f):
    setup(f)
    reads = []
    calls = 0
    for index in range(8):
        blocked(f)
        count = index * 16
        assert f.test("StoreCount") == count
        cycle(f,index)
        assert f.test("StoreCount") == count  # No caller-owned ACK was executed by the worker.
        deadline = time.monotonic() + 15
        while True:
            start = time.monotonic_ns()
            assert f.get(M2,MODEM,"State") == 8
            assert len(f.of("/","Manager","GetModems")) == 2
            reads.append(time.monotonic_ns() - start)
            phase,current = f.test("StoreAdvance")
            calls += 1
            if phase == 1:
                count += 1
            assert current == count
            if phase == 2:
                break
            assert phase in (0,1) and time.monotonic() < deadline
        assert count == (index + 1) * 16
        assert f.test("Stats") == ((index + 1) * 3, 0)
    assert len(list((f.socket.parent/"inbox").glob("*.hex"))) == 128
    assert not (f.socket.parent/"confirming.v1").exists()
    assert len((f.socket.parent/"status").read_bytes().splitlines()) == 129
    return dict(acks=128, files=128, calls=8, sends=8, rejected_concurrent_batches=8,
                client_read_pairs=calls, median_pair_ns=median(reads), max_pair_ns=max(reads))


def faults():
    for event in ("hotplug", "process-exit"):
        with fixture(start=False) as f:
            setup(f)
            blocked(f)
            if event == "hotplug":
                f.line(2,15,"home")
                end = time.monotonic() + 5
                while True:
                    try:
                        result = f.test("StoreAdvance")
                        assert result == (0,0) and time.monotonic() < end
                    except dbus.DBusException as error:
                        assert error.get_dbus_name() == TEST + ".Error.Aborted"
                        break
                assert f.test("StoreCount") == 0
                refused(f, "StoreBatch", "Aborted")
                assert len(f.of("/","Manager","GetModems")) == 2
            f.shutdown()
            ret = subprocess.run(f.command, env=f.environment, capture_output=True, timeout=10)
            assert ret.returncode != 0 and b"store unavailable" in ret.stderr
            assert not f.bus.name_has_owner(MM) and not f.bus.name_has_owner(OF)
            assert len((f.socket.parent/"status").read_bytes().splitlines()) == 1


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("use Python without -O")
    with fixture(start=False) as f:
        result = pressure(f)
    faults()
    print(json.dumps(dict(**result, result="OFFLINE_PASS", physical="NOT_RUN",
                          architecture="arm64-qemu" if SYSROOT else "native",
                          restart_blocks=2, premature_acks=0,
                          elf=hashlib.sha256(PROGRAM.read_bytes()).hexdigest()), sort_keys=True))
