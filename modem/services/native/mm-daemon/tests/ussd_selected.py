"""Real mmcli, selected private MM, simulated systemd and n084 FIFOs only."""
import argparse
import contextlib
import json
from pathlib import Path
import subprocess

from staged import EXT, MROOT, MM, PROGRAM, SYSROOT, sha, snapshot, wait
from audio import pair
from io_fixture import USSD
from n084 import own, CORE
from ussd import SLOTS, check_frame


@contextlib.contextmanager
def command(f, modem, option):
    assert f.environment["DBUS_SESSION_BUS_ADDRESS"] == f.environment["DBUS_SYSTEM_BUS_ADDRESS"] == f.address
    assert f.address == "unix:path=" + str(f.socket) and f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
    args = ["mmcli", "--test-session", "--timeout=6", "-m", modem, option]
    with subprocess.Popen(args, env=f.environment, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True) as proc:
        try:
            yield proc
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=2)


def finished(process, *, cancelled=False):
    out, err = process.communicate(timeout=6)
    if cancelled:
        assert process.returncode != 0 and not out and CORE+"Failed" in err and "USSD: cancelled" in err
    else:
        assert process.returncode == 0 and not err
    return out


def exercise(options):
    counts = 0
    with pair(options) as (f, nodes, root):
        def pending():
            return list((root/"var/lib/a22x-mm-native").glob("pending.*"))

        original = f.bus.get_name_owner(MM)
        for slot, modem, other in SLOTS:
            own(f, MROOT, EXT, "Invoke", CORE+"Unauthorized", "otosav", modem, 1, modem, "Cancel", [])
            assert "status: idle" in f.cli("-m", modem, "--3gpp-ussd-status")
            assert "successfully cancelled" in f.cli("-m", modem, "--3gpp-ussd-cancel")
            assert not pending()
            nodes.quiet()
            for cancel in (True, False):
                with command(f, modem, "--3gpp-ussd-initiate=*123#") as first:
                    check_frame(nodes.read(slot, "0c0801"), "Initiate")
                    wait(lambda: f.get(modem, USSD, "State") == 2)
                    assert snapshot(f)[0][modem][3] & 8 and len(pending()) == 1
                    assert f.get(other, USSD, "State") == 1
                    assert "status: active" in f.cli("-m", modem, "--3gpp-ussd-status")
                    if cancel:
                        assert "successfully cancelled" in f.cli("-m", modem, "--3gpp-ussd-cancel")
                        check_frame(nodes.read(slot, "0c0801"), "Cancel")
                        finished(first, cancelled=True)
                    else:
                        nodes.sec(slot, "0c08/3", "0244044d656e75")
                        assert "Menu" in finished(first)
                        assert len(pending()) == 1
                        assert f.get(modem, USSD, "State") == 3
                        with command(f, modem, "--3gpp-ussd-respond=1") as answer:
                            check_frame(nodes.read(slot, "0c0801"), "Respond")
                            wait(lambda: f.get(modem, USSD, "State") == 2)
                            nodes.sec(slot, "0c08/3", "014404446f6e65")
                            assert "Done" in finished(answer)
                assert f.get(modem, USSD, "State") == 1 and not snapshot(f)[0][modem][3] & 8
                assert not pending()
                nodes.quiet()
            counts += 8
        assert f.bus.get_name_owner(MM) == original and nodes.count == 8
        assert f.service.poll() is None
        return counts


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    total = exercise(parser.parse_args())
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), slots=2, result="OFFLINE_PASS",
                          mmcli=total, commands=8, physical="NOT_RUN", retries=0, invoke_refused=2),
                     sort_keys=True))
