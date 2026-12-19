# SPDX-License-Identifier: GPL-2.0-or-later
"""Run the unmodified Python reference and the Rust test driver on a private bus."""
import contextlib
import importlib.util
import io
import os
from pathlib import Path
import platform
import shlex
import subprocess
import sys
import tempfile
from unittest.mock import patch

from gi.repository import Gio, GLib

MM = "org.freedesktop.ModemManager1"
DBUS = "org.freedesktop.DBus"
LINE = "/org/freedesktop/ModemManager1/Modem/"
SCRIPT = (Path(__file__).resolve().parents[2] /
          "modem-userspace/root-usr/lib/a22x/lib/a22x-modem/a22x-sim2-kick.py")
SPEC = importlib.util.spec_from_file_location("kick", SCRIPT)
oracle = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(oracle)

# Both implementations get the same local executables. There is no service
# directory in this daemon's configuration or fallback to a non-test address.
CONFIG = """<busconfig>
  <listen>unix:path={}/bus</listen><auth>EXTERNAL</auth>
  <policy context="default"><allow user="*"/><allow own="*"/>
  <allow send_destination="*"/><allow receive_sender="*"/></policy>
</busconfig>"""
STUB = r'''#!/bin/sh
set -eu
name=${0##*/}
{ printf '%s' "$name"; printf '|%s' "$@"; printf '\n'; } >> trace
if [ "$CASE" = deadline ]; then /usr/bin/sleep 1.8; fi
case "$name:$1" in
    systemctl:show)
        case "$CASE" in
            wrong-pid) echo 0; exit 0 ;;
            malformed-pid) echo invalid; exit 0 ;;
            long-pid) printf "%064dX\n" "$OWNER_PID"; exit 0 ;;
            show-failed) exit 1 ;;
            show-timeout) exec /usr/bin/sleep 8 ;;
            pid-change) if [ -f shown ]; then echo 0; exit 0; fi ;;
        esac
        : >shown
        echo "$OWNER_PID" ;;
    journalctl:-q)
        case "$CASE" in
            matched) exit 0 ;;
            unexpected) exit 2 ;;
            stdout) echo synthetic ;;
            stderr) echo synthetic >&2 ;;
            stamp-race) : >once ;;
            journal-timeout) exec /usr/bin/sleep 8 ;;
        esac
        exit 1 ;;
    systemctl:--no-block)
        test -f once && test ! -s once || exit 99
        case "$CASE" in
            restart-failed) exit 1 ;;
            restart-timeout) exec /usr/bin/sleep 8 ;;
        esac
        echo dispatched >>trace ;;
    *) exit 98 ;;
esac
'''


def connection(address):
    return Gio.DBusConnection.new_for_address_sync(
        address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
        Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)


@contextlib.contextmanager
def private_bus(root):
    (root / "bus.conf").write_text(CONFIG.format(root))
    with subprocess.Popen(["dbus-daemon", "--nofork", "--print-address=1",
                           "--config-file=bus.conf"], text=True, stdout=subprocess.PIPE) as daemon:
        try:
            address = daemon.stdout.readline().strip()
            assert address.startswith(f"unix:path={root}/bus")
            yield address
        finally:
            daemon.terminate()
            daemon.wait(timeout=3)


class Facade:
    def __init__(self, address, case):
        self.case, self.round, self.errors = case, 0, []
        self.bus = connection(address)
        self.token = self.bus.add_filter(self.filter)
        self.queued = None
        if case != "no-owner":
            answer = self.bus.call_sync(
                DBUS, "/org/freedesktop/DBus", DBUS, "RequestName",
                GLib.Variant("(su)", (MM, 4)), GLib.VariantType.new("(u)"),
                Gio.DBusCallFlags.NO_AUTO_START, 800, None)
            assert answer.unpack() == (1,)
        if case == "owner-change":
            # A second connection in this process can acquire the name
            # without changing MainPID. The pinned unique name must still win.
            self.queued = connection(address)
            answer = self.queued.call_sync(
                DBUS, "/org/freedesktop/DBus", DBUS, "RequestName",
                GLib.Variant("(su)", (MM, 0)), GLib.VariantType.new("(u)"),
                Gio.DBusCallFlags.NO_AUTO_START, 800, None)
            assert answer.unpack() == (2,)

    def close(self):
        self.bus.remove_filter(self.token)
        self.bus.close_sync(None)
        if self.queued is not None:
            self.queued.close_sync(None)
        assert not self.errors, self.errors

    def filter(self, bus, message, incoming):
        if not incoming or message.get_message_type() != Gio.DBusMessageType.METHOD_CALL:
            return message
        try:
            assert message.get_flags() & Gio.DBusMessageFlags.NO_AUTO_START
            assert message.get_destination() == bus.get_unique_name()
            assert message.get_interface() == DBUS + ".Properties"
            assert message.get_member() == "Get"
            interface, key = message.get_body().unpack()
            path = message.get_path()
            with open("trace", "a") as trace:
                print(path, interface, key, sep="|", file=trace)
            if self.case == "no-reply":
                return None
            value = self.property(path, interface, key)
            if value is None:
                reply = message.new_method_error_literal(DBUS + ".Error.UnknownProperty", "missing")
            else:
                reply = message.new_method_reply()
                reply.set_body(GLib.Variant("(v)", (value,)))
            bus.send_message(reply, Gio.DBusSendMessageFlags.NONE)
        except Exception as error:
            self.errors.append(repr(error))
        return None

    def property(self, path, interface, key):
        case = self.case
        if key == "AccessTechnologies":
            assert (path, interface) == (LINE + "1", MM + ".Modem")
            self.round += 1
            if case in ("owner-change", "owner-loss") and self.round == 1:
                release = Gio.DBusMessage.new_method_call(
                    DBUS, "/org/freedesktop/DBus", DBUS, "ReleaseName")
                release.set_body(GLib.Variant("(s)", (MM,)))
                self.bus.send_message(release, Gio.DBusSendMessageFlags.NONE)
            active = case == "lte" or (case == "late-lte" and self.round == 2)
            return GLib.Variant("u", (1 << 14 if active else 0) | 2)
        if interface == MM + ".Sms":
            assert key == "State" and path.startswith("/msg")
            state = (1, 3, 5)[int(path.split("_")[1]) % 3]
            if case.startswith("sms-") and path == "/msg1_2":
                state = int(case.split("-")[1])
            if case == "late-sms" and self.round == 2 and path == "/msg0_0":
                state = 4
            return GLib.Variant("u", state)

        assert path in (LINE + "0", LINE + "1")
        slot = path[-1]
        if key == "State":
            assert interface == MM + ".Modem.Modem3gpp.Ussd"
            if case == "missing" and slot == "1":
                return None
            state = 2 if case == "ussd-" + slot else 1
            if case == "late-ussd" and self.round == 2 and slot == "1":
                state = 3
            return GLib.Variant("u", state)
        if key == "Messages":
            assert interface == MM + ".Modem.Messaging"
            count = {"boundary": 32, "empty": 0, "oversize-" + slot: 33}.get(case, 3)
            return GLib.Variant("ao", [f"/msg{slot}_{i}" for i in range(count)])
        assert key == "Calls" and interface == MM + ".Modem.Voice"
        busy = case == "call-" + slot or (case == "late-call" and self.round == 2 and slot == "1")
        return GLib.Variant("ao", ["/call"] if busy else [])


def python_run(address):
    runner = subprocess.run

    def stub(args, **kwargs):
        assert args[0] in ("/usr/bin/systemctl", "/usr/bin/journalctl")
        return runner(["./" + Path(args[0]).name, *args[1:]], **kwargs)

    stdout = io.StringIO()
    client = connection(address)
    try:
        with patch.object(Gio, "bus_get_sync", return_value=client), \
             patch.object(oracle, "STAMP", Path("once")), \
             patch.object(oracle.subprocess, "run", side_effect=stub), \
             contextlib.redirect_stdout(stdout):
            try:
                oracle.main()
            except Exception as error:
                return 1, stdout.getvalue(), f"SIM2 check stopped: {type(error).__name__}\n"
            return 0, stdout.getvalue(), ""
    finally:
        client.close_sync(None)


def rust_run(driver):
    result = subprocess.run(driver, timeout=12, capture_output=True, text=True)
    return result.returncode, result.stdout, result.stderr


def trial(address, case, run):
    for name in ("once", "shown", "trace"):
        Path(name).unlink(missing_ok=True)
    if case == "already":
        Path("once").touch()
    os.environ.update(CASE=case, OWNER_PID=str(os.getpid()),
                      A22X_KICK_DRY="1" if case == "dry" else "0")
    service = Facade(address, case)
    try:
        result = run()
        stamp = Path("once").exists()
        trace = Path("trace").read_text() if Path("trace").exists() else ""
        if stamp:
            assert Path("once").stat().st_size == 0
            assert run() == (0, "", ""), case
            assert not Path("trace").exists() or Path("trace").read_text() == trace, case
        return result, stamp, trace
    finally:
        service.close()


CASES = (
    "idle", "dry", "already", "no-owner", "wrong-pid", "malformed-pid", "show-failed",
    "lte", "missing", "ussd-0", "ussd-1", "call-0", "call-1", "empty", "boundary",
    "oversize-0", "oversize-1", "sms-0", "sms-2", "sms-4", "sms-99", "matched",
    "unexpected", "stdout", "stderr", "pid-change", "owner-change", "late-lte",
    "late-call", "stamp-race", "restart-failed", "no-reply", "show-timeout",
    "journal-timeout", "restart-timeout", "deadline", "late-sms", "late-ussd",
    "owner-loss", "long-pid",
)


def main():
    driver = [sys.argv[1], "--fixture"]
    if sys.argv[2] == "aarch64" and platform.machine() != "aarch64":
        driver = shlex.split(os.environ["CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER"]) + driver
    with tempfile.TemporaryDirectory(prefix="t", dir=os.environ.get("EVIDENCE")) as tmp, \
         contextlib.chdir(tmp), private_bus(Path("/proc/self/cwd")) as address:
        for name in ("systemctl", "journalctl"):
            Path(name).write_text(STUB)
            Path(name).chmod(0o700)
        for case in CASES:
            expected = trial(address, case, lambda: python_run(address))
            actual = trial(address, case, lambda: rust_run(driver))
            assert actual == expected, (case, expected, actual)
            result, stamp, trace = actual
            if case == "deadline":
                assert result == (1, "", "SIM2 check stopped: TimeoutError\n")
            if case == "owner-change":
                assert result == (0, "", "")
            assert stamp == (case in {"idle", "empty", "boundary", "already", "stamp-race",
                                      "restart-failed", "restart-timeout"}), case
            assert trace.count("--no-block|try-restart|") == int(
                case in {"idle", "empty", "boundary", "restart-failed", "restart-timeout"}), case
            print(f"PASS {case} status={result[0]} stamp={int(stamp)}", flush=True)
        print(f"PASS {len(CASES)} differential cases on {sys.argv[2]}")


if __name__ == "__main__":
    main()
