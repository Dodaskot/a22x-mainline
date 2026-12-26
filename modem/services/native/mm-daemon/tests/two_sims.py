"""Two SIMs from the modem to the call screen. The real service and the real
Calls program share one private bus. The IMS workers are synthetic: this proves
no radio, network or sound. usage: two_sims.py --modemd PROGRAM --calls BUILD
[--shots DIR --frames FILE] [--only NAME]"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import struct
import subprocess
import sys
import time

import dbus

from io_fixture import CALL, Deferred, pair, pump
from private_fixture import MROOT, VOICE, OM, PROPS, stop
from staged import EXT, M1, M2

CALLS, CROOT, CCALL = "org.gnome.Calls", "/org/gnome/Calls", "org.gnome.Calls.Call"
DIAL, ANSWER, HANGUP, BUSY = 32, 33, 34, 35
READY, REGISTERED, LOST, INCOMING, ACTIVE, ENDED = 1, 2, 3, 4, 5, 6
PROGRESS, RINGING, ANSWERED, OUT_ENDED = 7, 8, 9, 10
# States of the public interfaces.
MM_DIALING, MM_RINGOUT, MM_RINGIN, MM_ACTIVE, MM_ENDED = 1, 2, 3, 4, 7
UI_ACTIVE, UI_CALLING, UI_INCOMING = 1, 3, 5
A, B = "+4915550000001", "+4915550000002"
MODEM = {1: M1, 2: M2}


class Lines:
    """Both synthetic IMS workers, spoken to through the modem's datagrams."""

    def __init__(self, f, peer):
        self.f, self.peer = f, peer

    def say(self, slot, code, text="", tag=0):
        head = struct.pack("<8sBBHQQII", b"A22RX001", 32, slot, code, 1, tag, 0, 0)
        self.peer.sock.sendto(head + text.encode(), self.peer.target)

    def heard(self, code, slot):
        data, _ = self.peer.sock.recvfrom(1025)
        _, op, line, _, _, _, tag, _ = struct.unpack_from("<8sBBBBQQI", data)
        assert (op, line) == (code, slot), ("command", op, line, "expected", code, slot)
        return tag, data[32:].decode()

    def quiet(self):
        self.peer.quiet(0.25)

    def online(self):
        for slot in (1, 2):
            self.say(slot, READY)
            self.say(slot, REGISTERED)
        until(lambda: self.registered() == {1: 2, 2: 2}, "both lines registered")

    def registered(self):
        _, rows = self.f.mm(MROOT, EXT, "GetImsRegistration")
        return {int(row[1]): int(row[3]) for row in rows.values()}

    def mm(self, slot):
        rows = {}
        for path in self.f.mm(MODEM[slot], VOICE, "ListCalls"):
            rows[str(path)] = (int(self.f.get(path, CALL, "State")),
                               str(self.f.get(path, CALL, "Number")))
        return rows

    def open(self, slot):
        return sorted(row for row in self.mm(slot).values() if row[0] != MM_ENDED)


class Screen:
    """What the Calls program offers to the lock screen and the call screen."""

    def __init__(self, f):
        self.f = f

    def objects(self):
        try:
            tree = self.f.call(CALLS, CROOT, OM, "GetManagedObjects")
        except dbus.DBusException:
            return {}
        return {str(p): i[CCALL] for p, i in tree.items() if CCALL in i}

    def shown(self):
        return sorted((int(c["State"]), str(c["Id"]), bool(c["Inbound"]))
                      for c in self.objects().values())

    def press(self, number, action):
        path, = [p for p, c in self.objects().items() if str(c["Id"]) == number]
        return Deferred(self.f, path, CCALL, action, name=CALLS)


def until(check, what, limit=12.0):
    end = time.monotonic() + limit
    while True:
        pump()
        value = check()
        if value:
            return value
        if time.monotonic() > end:
            raise AssertionError("not reached: " + what)
        time.sleep(0.03)


def shows(screen, rows, what):
    try:
        until(lambda: screen.shown() == sorted(rows), what)
    except AssertionError as error:
        raise AssertionError(f"{error}: {screen.shown()} instead of {sorted(rows)}") from None


@contextlib.contextmanager
def calls_program(f, build, log):
    home = f.socket.parent / "home"
    for name in ("", "run", "cache", "config", "data"):
        (home / name).mkdir(mode=0o700, exist_ok=True)
    env = dict(f.environment, HOME=str(home), XDG_RUNTIME_DIR=str(home / "run"),
               XDG_CACHE_HOME=str(home / "cache"), XDG_CONFIG_HOME=str(home / "config"),
               XDG_DATA_HOME=str(home / "data"), GSETTINGS_BACKEND="memory",
               GSETTINGS_SCHEMA_DIR=str(build / "data"), CALLS_PLUGIN_DIR=str(build / "plugins"),
               G_MESSAGES_DEBUG="all", GTK_A11Y="none", GDK_BACKEND="x11", GSK_RENDERER="cairo",
               GIO_USE_VFS="local")
    with log.open("wb") as out:
        app = subprocess.Popen([str(build / "src/gnome-calls"), "-p", "mm"], env=env,
                               stdout=out, stderr=out)
        try:
            until(lambda: f.bus.name_has_owner(CALLS), "Calls on the bus", 30)
            yield app
            assert app.poll() is None, "Calls has ended"
        finally:
            app.terminate()
            try:
                app.wait(8)
            except subprocess.TimeoutExpired:
                app.kill()
                app.wait(5)


def history(f):
    """What the user finds in the list of calls: number, incoming, answered."""
    for file in (f.socket.parent / "home").rglob("records.db"):
        with contextlib.closing(sqlite3.connect(f"file:{file}?mode=ro", uri=True)) as db:
            rows = db.execute("SELECT target, inbound, answered FROM calls ORDER BY id")
            return [(t, bool(i), bool(a)) for t, i, a in rows]
    return []


class Bench:
    def __init__(self, f, peer, options):
        self.f, self.options = f, options
        self.line, self.ui = Lines(f, peer), Screen(f)

    def shot(self, name):
        if self.options.shots:
            time.sleep(0.8)
            shutil.copyfile(self.options.frames, self.options.shots / (name + ".xwd"))

    def dial(self, slot, number):
        path = self.f.mm(MODEM[slot], VOICE, "CreateCall", "a{sv}", {"number": number})
        start = Deferred(self.f, path, CALL, "Start")
        tag, sent = self.line.heard(DIAL, slot)
        assert sent == number
        start.end()
        self.line.say(slot, PROGRESS, tag=tag)
        self.line.say(slot, RINGING, tag=tag)
        shows(self.ui, [(UI_CALLING, number, False)], "outgoing call on the screen")
        until(lambda: self.line.open(slot) == [(MM_RINGOUT, number)], "the other side rings")
        return str(path), tag

    def ring(self, slot, number):
        self.line.say(slot, INCOMING, number)
        shows(self.ui, [(UI_INCOMING, number, True)], "incoming call on the screen")

    def answer(self, slot, number):
        press = self.ui.press(number, "Accept")
        self.line.heard(ANSWER, slot)
        press.end()
        self.line.say(slot, ACTIVE)
        shows(self.ui, [(UI_ACTIVE, number, True)], "conversation on the screen")

    def rest(self):
        """Nothing is left on the screen or on a line, and both lines work."""
        shows(self.ui, [], "empty screen")
        assert not self.line.open(1) and not self.line.open(2)
        assert self.line.registered() == {1: 2, 2: 2}
        self.line.quiet()


def dial_gives_way(t, dial, called):
    """DSDS-16, DSDS-17: the unanswered call ends, the caller rings."""
    path, tag = t.dial(dial, A)
    t.line.say(called, INCOMING, B)
    t.line.heard(HANGUP, dial)
    shows(t.ui, [(UI_INCOMING, B, True)], "the caller replaces the attempt")
    if path in t.line.mm(dial):
        assert t.line.mm(dial)[path][0] == MM_ENDED
        assert t.f.get(path, CALL, "A22xYielded"), "the cause of the end"
    assert t.line.open(called) == [(MM_RINGIN, B)]
    t.line.say(dial, OUT_ENDED, "local", tag)
    t.shot(f"dsds16-sim{dial}-dials-sim{called}-rings")
    t.answer(called, B)
    press = t.ui.press(B, "Hangup")
    t.line.heard(HANGUP, called)
    press.end()
    t.line.say(called, ENDED, "local")
    t.rest()
    # The number stays there to call back, next to the answered caller.
    until(lambda: sorted(history(t.f)) == [(A, False, False), (B, True, True)],
          "both calls in the history")


def caller_leaves_early(t, dial, called):
    """DSDS-17: the caller is gone before the attempt could give way twice."""
    _, tag = t.dial(dial, A)
    t.line.say(called, INCOMING, B)
    t.line.heard(HANGUP, dial)
    t.line.say(dial, OUT_ENDED, "local", tag)
    shows(t.ui, [(UI_INCOMING, B, True)], "the caller rings")
    t.line.say(called, ENDED, "remote")
    t.rest()


def emergency_stays(t, dial, called):
    """An emergency call never gives way. The caller hears Busy."""
    _, tag = t.dial(dial, "112")
    t.line.say(called, INCOMING, B)
    t.line.heard(BUSY, called)
    t.line.say(called, ENDED, "busy")
    shows(t.ui, [(UI_CALLING, "112", False)], "the emergency call stays")
    t.line.say(dial, OUT_ENDED, "remote", tag)
    t.rest()


def conversation_stays(t, talk, called):
    """DSDS-17: an answered call never gives way to the other SIM."""
    path, tag = t.dial(talk, A)
    t.line.say(talk, ANSWERED, tag=tag)
    shows(t.ui, [(UI_ACTIVE, A, False)], "conversation")
    t.line.say(called, INCOMING, B)
    t.line.heard(BUSY, called)
    t.line.say(called, ENDED, "busy")
    until(lambda: [r for r in t.line.mm(called).values()], "a record of the caller")
    shows(t.ui, [(UI_ACTIVE, A, False)], "the conversation stays")
    assert t.line.mm(talk)[path] == (MM_ACTIVE, A)
    t.line.say(talk, OUT_ENDED, "remote", tag)
    t.rest()


def two_callers(t, first, second):
    """DSDS-13: the second caller is refused, the first keeps ringing."""
    t.ring(first, A)
    t.line.say(second, INCOMING, B)
    t.line.heard(BUSY, second)
    t.line.say(second, ENDED, "busy")
    shows(t.ui, [(UI_INCOMING, A, True)], "only the first caller")
    t.shot(f"dsds13-sim{first}-first")
    t.answer(first, A)
    t.line.say(first, ENDED, "remote")
    t.rest()


def lines_return(t, one, two):
    """DSDS-14, DSDS-26: after a call on one SIM both take new calls."""
    for busy, other in ((one, two), (two, one)):
        t.ring(busy, A)
        t.answer(busy, A)
        assert t.line.registered()[other] == 2, "the idle line stays ready"
        t.line.say(busy, ENDED, "remote")
        t.rest()
        t.ring(other, B)
        t.line.say(other, ENDED, "remote")
        t.rest()
        _, tag = t.dial(other, B)
        t.line.say(other, OUT_ENDED, "remote", tag)
        t.rest()


def one_line_lost(t, lost, kept):
    """DSDS-12: a lost registration leaves the other line and its call alone."""
    t.ring(kept, A)
    t.answer(kept, A)
    t.line.say(lost, LOST)
    until(lambda: t.line.registered() == {lost: 1, kept: 2}, "one line lost")
    shows(t.ui, [(UI_ACTIVE, A, True)], "the conversation stays")
    t.line.say(lost, REGISTERED)
    until(lambda: t.line.registered() == {1: 2, 2: 2}, "the line is back")
    shows(t.ui, [(UI_ACTIVE, A, True)], "the conversation stays")
    t.line.say(kept, ENDED, "remote")
    t.rest()
    t.ring(lost, B)
    t.line.say(lost, ENDED, "remote")
    t.rest()


def refuse_and_repeat(t, slot, other):
    """IN-01, IN-02: refuse, press twice, the same caller again, late end."""
    t.ring(slot, A)
    old, = t.line.mm(slot) and [p for p, r in t.line.mm(slot).items() if r[0] == MM_RINGIN]
    presses = [t.ui.press(A, "Hangup"), t.ui.press(A, "Hangup")]
    t.line.heard(HANGUP, slot)
    until(lambda: all(p.rows for p in presses), "both presses answered")
    t.line.say(slot, ENDED, "declined")
    t.rest()
    t.ring(slot, A)
    new, = [p for p, r in t.line.mm(slot).items() if r[0] == MM_RINGIN]
    assert new != old, "the same caller gets a new call"
    presses = [t.ui.press(A, "Accept"), t.ui.press(A, "Accept")]
    t.line.heard(ANSWER, slot)
    until(lambda: all(p.rows for p in presses), "both presses answered")
    t.line.say(slot, ACTIVE)
    shows(t.ui, [(UI_ACTIVE, A, True)], "one conversation")
    t.line.quiet()
    t.line.say(slot, ENDED, "remote")
    t.rest()


def gone_before_the_press(t, slot, other):
    """IN-02: the caller left between the look and the press."""
    t.ring(slot, A)
    path = next(p for p, c in t.ui.objects().items() if str(c["Id"]) == A)
    t.line.say(slot, ENDED, "remote")
    shows(t.ui, [], "the caller is gone")
    t.ring(other, B)
    late = Deferred(t.f, path, CCALL, "Accept", name=CALLS)
    until(lambda: late.rows, "the late press is answered")
    shows(t.ui, [(UI_INCOMING, B, True)], "another caller is not touched")
    t.line.quiet()
    t.line.say(other, ENDED, "remote")
    t.rest()


def conference_rings(t, slot, other):
    """QUEUE-28: the server of a conference is one marked call. Nothing is
    claimed about its members, and an ordinary caller has no mark."""
    def marks():
        return [bool(t.f.get(p, CALL, "A22xConference"))
                for p, r in t.line.mm(slot).items() if r[0] != MM_ENDED]
    t.line.say(slot, INCOMING, A + ";conference")
    shows(t.ui, [(UI_INCOMING, A, True)], "one conference call")
    assert marks() == [True] and t.line.open(slot) == [(MM_RINGIN, A)]
    t.answer(slot, A)
    assert marks() == [True]
    t.line.say(slot, ENDED, "remote")
    t.rest()
    t.ring(slot, B)
    assert marks() == [False]
    t.line.say(slot, ENDED, "remote")
    t.rest()
    # The end before the first look leaves nothing behind.
    t.line.say(slot, INCOMING, A + ";conference")
    t.line.say(slot, ENDED, "remote")
    t.rest()


SCENARIOS = [dial_gives_way, caller_leaves_early, emergency_stays, conversation_stays,
             two_callers, lines_return, one_line_lost, refuse_and_repeat, gone_before_the_press,
             conference_rings]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--modemd", type=Path, required=True)
    parser.add_argument("--calls", type=Path, required=True)
    parser.add_argument("--logs", type=Path, required=True)
    parser.add_argument("--shots", type=Path)
    parser.add_argument("--frames", type=Path)
    parser.add_argument("--only")
    options = parser.parse_args()
    results, failed = {}, 0
    for scenario in SCENARIOS:
        if options.only and options.only != scenario.__name__:
            continue
        for order in ((1, 2), (2, 1)):
            name = f"{scenario.__name__}-{order[0]}{order[1]}"
            try:
                with pair(options.modemd, voice=True) as (f, peer, _), \
                        calls_program(f, options.calls, options.logs / (name + ".log")):
                    t = Bench(f, peer, options)
                    t.line.online()
                    scenario(t, *order)
                    assert f.service.poll() is None, "the service has ended"
                results[name] = "PASS"
            except Exception as error:  # every scenario reports on its own
                failed += 1
                results[name] = f"FAIL {type(error).__name__}: {error}"
            print(name, results[name], flush=True)
    print(json.dumps({"result": "OFFLINE_PASS" if not failed else "FAIL", "physical": "NOT_RUN",
                      "passed": len(results) - failed, "failed": failed}))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
