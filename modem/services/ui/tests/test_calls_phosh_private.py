# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise Calls and Phosh widgets with real MM clients and a private synthetic service."""

import argparse
import contextlib
import json
import select
import shlex
import sqlite3
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent


def compile_client(build, app, out):
    """Reuse the target's compile and link options without modifying its objects."""
    test = "application" if app == "calls" else "test-notification-frame"
    source = "test-application" if app == "calls" else test
    entry = next(
        row
        for row in json.loads((build / "compile_commands.json").read_text())
        if row["file"].endswith("/tests/" + source + ".c")
    )
    cmd = shlex.split(entry["command"])
    obj = out / (app + "-private.o")
    cmd[cmd.index(entry["file"])] = str(HERE / (app + "-private.c"))
    cmd[cmd.index("-o") + 1] = str(obj)
    for flag in ("-MT", "-MF"):
        if flag in cmd:
            cmd[cmd.index(flag) + 1] = str(obj if flag == "-MT" else obj.with_suffix(".d"))
    subprocess.run(cmd, cwd=build, check=True)
    lines = subprocess.check_output(
        ["ninja", "-t", "commands", "tests/" + test], cwd=build, text=True
    ).splitlines()
    link = shlex.split(lines[-1])
    link[link.index(entry["output"])] = str(obj)
    binary = out / (app + "-private")
    link[link.index("-o") + 1] = str(binary)
    if app == "phosh":
        # The base notification target links stubs in place of the shell. Add
        # only the actual WWAN objects needed to test MM registration changes.
        at = link.index("-Wl,--start-group") + 1 if "-Wl,--start-group" in link else 1
        link[at:at] = [
            str(next(build.glob("src/libphosh-*.so.*.p/" + name + ".c.o")))
            for name in ("wwan_phosh-wwan-iface", "wwan_phosh-wwan-mm", "wwan_wwan-manager")
        ]
        link.extend(["-lmm-glib", "-lnm"])
    subprocess.run(link, cwd=build, check=True)
    return binary


def until(fn, timeout=35):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := fn():
            return result
        select.select([], [], [], 0.02)
    raise TimeoutError("unexpected private state")


class Client:
    def __init__(self, process):
        self.process = process

    def ask(self, line=None):
        p = self.process
        if line:
            p.stdin.write(line.encode() + b"\n")
            p.stdin.flush()
        while True:
            if not select.select([p.stdout], [], [], 30)[0]:
                raise TimeoutError("client reply")
            reply = p.stdout.readline()
            if not reply:
                raise RuntimeError(("client stopped", p.poll()))
            if reply.startswith(b"@"):
                return reply.decode().strip()[1:]

    def snapshot(self):
        reply = self.ask("s").split()
        assert reply[0] == "state", reply
        return tuple(int(x) for x in reply[1:])

    def state(self, *want):
        history = []

        def ready():
            row = self.snapshot()
            if history[-1:] != [row]:
                history.append(row)
            return row if all(x is None or x == v for x, v in zip(want, row)) else None

        try:
            return until(ready)
        except TimeoutError:
            raise AssertionError((want, history[-5:]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "calls_build", type=Path, help="Meson build tree of Calls including tests/application"
    )
    parser.add_argument(
        "phosh_build",
        type=Path,
        help="Meson build tree of Phosh including tests/test-notification-frame",
    )
    parser.add_argument(
        "native", type=Path, help="native source tree providing tests/private_fixture.py"
    )
    parser.add_argument("--program", type=Path, help="specific built replay binary")
    args = parser.parse_args()
    build = args.calls_build.resolve()
    phosh_build = args.phosh_build.resolve()
    sys.path.insert(0, str(args.native.resolve() / "tests"))
    sys.dont_write_bytecode = True
    import dbus
    from private_fixture import (
        CALL,
        MM,
        MODEM,
        MROOT,
        OM,
        PROGRAM,
        TEST,
        VOICE,
        fixture,
    )

    program = args.program.resolve() if args.program else PROGRAM
    if not __debug__:
        raise RuntimeError("Run without -O so test assertions remain active")

    @contextlib.contextmanager
    def client(f, home, app="calls"):
        target = build if app == "calls" else phosh_build
        assert (
            f.environment["DBUS_SYSTEM_BUS_ADDRESS"]
            == f.environment["DBUS_SESSION_BUS_ADDRESS"]
            == f.address
        )
        assert f.bus.get_name_owner(MM) == f.bus.get_name_owner(TEST)
        env = dict(
            f.environment,
            HOME=home,
            XDG_CONFIG_HOME=home + "/config",
            XDG_CACHE_HOME=home + "/cache",
            XDG_DATA_HOME=home + "/data",
            XDG_RUNTIME_DIR=home,
            CALLS_RECORD_DIR=home + "/db",
            GSETTINGS_SCHEMA_DIR=str(target / "data"),
            PULSE_SERVER="unix:" + home + "/no-pulse",
            PIPEWIRE_REMOTE="no-pipewire",
            CALLS_PLUGIN_DIR=str(build / "plugins"),
            GSETTINGS_BACKEND="memory",
            GTK_A11Y="none",
            NO_AT_BRIDGE="1",
            G_DEBUG="fatal-criticals",
            GIO_USE_VFS="local",
            GSK_RENDERER="cairo",
            GDK_BACKEND="x11",
            FOLKS_BACKENDS_ALLOWED="key-file",
            FOLKS_PRIMARY_STORE="key-file",
        )
        env.pop("WAYLAND_DISPLAY", None)
        with subprocess.Popen(
            [binaries[app]], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0
        ) as p:
            c = Client(p)
            try:
                assert c.ask() == "ready"
                yield c
                p.stdin.write(b"q\n")
                p.stdin.flush()
                assert p.wait(4) == 0
            finally:
                if p.poll() is None:
                    p.terminate()
                    try:
                        p.wait(2)
                    except subprocess.TimeoutExpired:
                        p.kill()

    def lines(f):
        objects = f.mm(MROOT, OM, "GetManagedObjects")
        return {
            i: next(
                p
                for p, obj in objects.items()
                if MODEM in obj and obj[MODEM]["Model"] == f"Line {i}"
            )
            for i in (1, 2)
        }

    def run_calls():
        with fixture(program=program) as f, tempfile.TemporaryDirectory() as home:
            f.line(1, 8, "home")
            f.line(2, 14, "roaming")
            modems = lines(f)
            generation = {1: 8, 2: 14}

            def check_active(path):
                for name in ("State", "StateReason", "Direction"):
                    value = f.get(path, CALL, name)
                    assert isinstance(value, dbus.Int32), (name, type(value))
                signals = [
                    (signature, args)
                    for obj, iface, name, signature, args in f.take()
                    if obj == path and iface == CALL and name == "StateChanged"
                ]
                assert signals and all(sig == "iiu" for sig, _ in signals), signals
                assert signals[-1][1][1] == 4, signals

            def hints(slot):
                service = "org.gnome.Calls"
                iface = service + ".Call"
                objects = f.call(service, "/org/gnome/Calls", OM, "GetManagedObjects")
                paths = [path for path, info in objects.items() if iface in info]
                assert len(paths) == 1
                reply = phosh.ask("l " + paths[0])
                assert reply == f"line Line {slot}", reply
                values = [info[iface]["Hints"] for info in objects.values() if iface in info]
                assert len(values) == 1, values
                assert values[0].get("origin-label") == f"Line {slot}", values
                assert set(values[0]) == {"ui-active", "origin-label"}

            def service_calls(i):
                return (
                    f.mm(modems[i], VOICE, "ListCalls")
                    if VOICE in f.mm(MROOT, OM, "GetManagedObjects").get(modems[i], {})
                    else []
                )

            def check_quiet(c):
                before = tuple(f.test("Stats"))
                for _ in range(10):
                    assert c.snapshot()[5] == 0
                    assert not service_calls(1) and not service_calls(2)
                    select.select([], [], [], 0.02)
                assert tuple(f.test("Stats")) == before

            with (
                tempfile.TemporaryDirectory() as phome,
                client(f, phome, "phosh") as phosh,
                client(f, home) as c,
            ):
                c.state(2, 3, 0)
                assert c.ask("d") == "dial"
                check_quiet(c)
                print("PASS two ready origins, no implicit first-line dial", flush=True)
                for slot in (2, 1):
                    assert c.ask(str(slot)) == "select 1"
                    c.state(2, 3, slot)
                    assert c.ask("p") == "preference"
                    c.state(2, 3, slot, 1, 0)
                    assert c.ask("r") == "remember 1"
                    f.test("SetDefault", "sy", "voice", 3 - slot)
                    f.expect(slot, generation[slot], "dial")
                    assert c.ask("d") == "dial"
                    (call,) = until(lambda: service_calls(slot))
                    until(lambda: f.get(call, CALL, "State") == 1)
                    c.state(2, 3, slot, 1, 0, 1, 3, slot)
                    f.test("Progress", "os", call, "alerting")
                    f.test("Progress", "os", call, "active")
                    c.state(2, 3, slot, 1, 0, 1, 1, slot)
                    check_active(call)
                    hints(slot)
                    assert not service_calls(3 - slot)
                    f.expect(slot, generation[slot], "hangup")
                    assert c.ask("h") == "hang"
                    until(lambda: not service_calls(slot))
                    c.state(2, 3, slot, 1, 0, 0)
                    print(
                        "PASS explicit outbound, no stored anonymous preference, active, hangup on line",
                        slot,
                        flush=True,
                    )
                    other = 3 - slot
                    incoming = f.test(
                        "IncomingCall", "ytts", other, generation[other], slot, "+15555550199"
                    )
                    c.state(2, 3, slot, 1, 0, 1, 5, other)
                    f.expect(other, generation[other], "answer")
                    assert c.ask("a") == "accept"
                    until(lambda: f.get(incoming, CALL, "State") == 4)
                    c.state(2, 3, slot, 1, 0, 1, 1, other)
                    check_active(incoming)
                    hints(other)
                    f.expect(other, generation[other], "hangup")
                    assert c.ask("h") == "hang"
                    until(lambda: not service_calls(other))
                    c.state(2, 3, slot, 1, 0, 0)
                    print("PASS inbound, active, hangup on non-preferred line", other, flush=True)

                f.line(1, 9, "pin")
                c.state(1, 2, 0)
                assert c.ask("d") == "dial"
                assert c.ask("b") == "callback"
                check_quiet(c)
                f.line(1, 10, "roaming")
                c.state(2, 3, 0)
                assert c.ask("b") == "callback"
                check_quiet(c)
                print("PASS PIN, unlock, path reuse and stale callback blocked", flush=True)
                assert c.ask("2") == "select 1"
                c.state(2, 3, 2)
                assert c.ask("r") == "remember 1"
                f.line(2, 15, "absent")
                c.state(1, 1, 0)
                before = tuple(f.test("Stats"))
                assert c.ask("d") == "dial"
                assert c.ask("b") == "callback"
                f.line(2, 16, "home")
                c.state(2, 3, 0)
                assert tuple(f.test("Stats")) == before
                check_quiet(c)
                print(
                    "PASS no fallback to remaining line or queued dial on reappearance", flush=True
                )
                assert c.ask("2") == "select 1"
                c.state(2, 3, 2)
                assert c.ask("r") == "remember 1"
                f.shutdown()
                c.state(0, 0, 0)
                f.start()
                f.line(1, 8, "home")
                f.line(2, 14, "roaming")
                c.state(2, 3, 0)
                assert c.ask("b") == "callback"
                check_quiet(c)
                print("PASS service restart and same paths require fresh selection", flush=True)
                # Authorize a synthetic Start to make any unintended attempt measurable.
                f.expect(2, 14, "dial")
                draft = f.mm(modems[2], VOICE, "CreateCall", "a{sv}", {"number": "+15555550199"})
                c.state(2, 3, 0, 0, 0, 0)
                for _ in range(10):
                    assert f.get(draft, CALL, "State") == 0
                    assert tuple(f.test("Stats")) == (0, 0)
                    assert c.snapshot()[5] == 0
                    select.select([], [], [], 0.02)
                print("PASS observing another client draft never issues Start", flush=True)
                f.mm(draft, CALL, "Start")
                until(lambda: f.get(draft, CALL, "State") == 1)
                c.state(2, 3, 0, 0, 0, 1, 3, 2)
                assert tuple(f.test("Stats")) == (1, 0)
                f.expect(2, 14, "hangup")
                f.mm(draft, CALL, "Hangup")
                until(lambda: not service_calls(2))
                c.state(2, 3, 0, 0, 0, 0)
                print("PASS independent owner can still start and hang up its call", flush=True)
            with sqlite3.connect("file:" + home + "/db/records.db?mode=ro", uri=True) as db:
                rows = db.execute(
                    'SELECT inbound, "line-id", "line-label" FROM calls ORDER BY id'
                ).fetchall()
                assert [(int(a), b) for a, _, b in rows] == [
                    (0, "Line 2"),
                    (1, "Line 1"),
                    (0, "Line 1"),
                    (1, "Line 2"),
                    (0, "Line 2"),
                ], rows
                assert all(uuid.UUID(token).version == 4 for _, token, _ in rows)
                assert rows[0][1] == rows[3][1] and rows[1][1] == rows[2][1]
                assert len({token for _, token, _ in rows}) == 3
                assert db.execute("pragma integrity_check").fetchone() == ("ok",)
                print(
                    "PASS Phosh actual GTK3 call notification, Calls line hints, five history rows, no raw identifiers, generation-bound tokens",
                    flush=True,
                )

    def run_wwan():
        with fixture(program=program) as f, tempfile.TemporaryDirectory() as home:
            f.line(1, 8, "home")
            f.line(2, 14, "roaming")
            with client(f, home, "phosh") as phosh:

                def check(want):
                    rows = []
                    deadline = time.monotonic() + 5
                    while time.monotonic() < deadline:
                        answer = phosh.ask("s").split()
                        assert answer[0] == "wwan", answer
                        if rows[-1:] != [answer]:
                            rows.append(answer)
                        if sorted(":".join(entry.split(":")[:3]) for entry in answer[2:]) == sorted(
                            want
                        ):
                            print("PASS", " ".join(answer), flush=True)
                            return
                        select.select([], [], [], 0.03)
                    raise AssertionError((want, rows[-5:]))

                check(["5:0:1", "5:0:0"])
                f.line(1, 9, "pin")
                check(["5:0:1", "1:0:0"])
                f.line(2, 15, "absent")
                check(["1:0:0"])
                f.line(1, 10, "searching")
                check(["2:0:0"])
                f.line(2, 16, "home")
                check(["2:0:0", "5:0:0"])
                f.shutdown()
                check(["0:0:0"])
                f.start()
                f.line(2, 14, "roaming")
                check(["5:0:1"])

    with tempfile.TemporaryDirectory() as output:
        binaries = {
            app: compile_client(directory, app, Path(output))
            for app, directory in (("calls", build), ("phosh", phosh_build))
        }
        run_calls()
        run_wwan()


if __name__ == "__main__":
    main()
