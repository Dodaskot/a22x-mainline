"""Two calls of one SIM and their conference, on the service's own bus. The IMS
worker is synthetic: this proves no radio, network or sound.
usage: two_calls.py --modemd PROGRAM"""
import argparse
from pathlib import Path
import sys
import traceback

from io_fixture import CALL, Deferred, pair
from private_fixture import PROPS, VOICE
from two_sims import (A, ACTIVE, ANSWER, ANSWERED, B, DIAL, INCOMING, MM_ACTIVE, MM_ENDED, MODEM,
                      Lines, until)

HANGUP, ENABLE, MULTI, DIAL_LEG, JOIN, DROP_ALL = 34, 36, 37, 38, 39, 40
MULTI_READY, LEG, REFUSED, DONE, SERVER = 12, 13, 14, 15, 16
MM_HELD, MM_WAITING = 5, 6
ROOM = "sip:mmtel@conf-factory.ims.example.invalid"


class Line:
    def __init__(self, f, peer, slot):
        self.f, self.lines, self.slot = f, Lines(f, peer), slot
        self.signals = []
        f.bus.add_signal_receiver(self.changed, "PropertiesChanged", PROPS, path_keyword="path")

    def changed(self, interface, fields, _gone, path):
        if interface == CALL:
            self.signals.append((str(path), {str(k): fields[k] for k in fields}))

    def say(self, code, text="", tag=0):
        self.lines.say(self.slot, code, text, tag)

    def leg(self, text, tag=0):
        self.say(LEG, text, tag)

    def get(self, path, name):
        return self.f.get(path, CALL, name)

    def press(self, path, member, *args):
        return Deferred(self.f, path, CALL, member, "b" if args else "", *args)

    def state(self, *paths):
        return [int(self.get(p, "State")) for p in paths]

    def marks(self, name, *paths):
        return [bool(self.get(p, name)) for p in paths]

    def two(self, server=ROOM):
        """One call on hold and one conversation. Returns both paths."""
        # The first look at the words of the worker is the request for groups.
        for slot in (1, 2):
            tag, _ = self.lines.heard(ENABLE, slot)
            self.lines.say(slot, MULTI_READY, tag=tag)
        if server:
            self.say(SERVER, server)
        self.say(INCOMING, A)
        first, = until(lambda: [p for p, r in self.lines.mm(self.slot).items()], "a caller")
        press = self.press(first, "Accept")
        self.lines.heard(ANSWER, self.slot)
        press.end()
        self.say(ACTIVE)
        self.leg("1-50 active")
        until(lambda: self.get(first, "A22xCanHold"), "one settled conversation")
        assert self.marks("A22xCanJoin", first) == [False]
        self.leg("2-51 waiting " + B)
        second = until(lambda: [p for p in self.lines.mm(self.slot) if p != first],
                       "a waiting caller")[0]
        assert self.state(second) == [MM_WAITING]
        press = self.press(second, "Accept")
        tag, words = self.lines.heard(MULTI, self.slot)
        assert words == "accept 2-51"
        press.end()
        self.leg("1-50 held")
        self.leg("2-51 active", tag)
        until(lambda: self.state(first, second) == [MM_HELD, MM_ACTIVE], "two calls")
        return first, second

    def join(self, held, active):
        until(lambda: self.get(held, "A22xCanJoin"), "the offer to join")
        assert self.marks("A22xCanJoin", active) == [False]
        press = self.press(held, "JoinMultiparty")
        tag, words = self.lines.heard(JOIN, self.slot)
        assert words == ROOM
        press.end()
        until(lambda: self.marks("A22xJoining", held, active) == [True, True], "joining")
        assert self.marks("A22xCanJoin", held, active) == [False, False]
        return tag

    def refused(self, path, member, *args):
        press = self.press(path, member, *args)
        until(lambda: press.rows, member + " is answered")
        assert "ModemManager1.Error" in str(press.rows[0]), (member, press.rows)

    def rest(self):
        until(lambda: all(r[0] == MM_ENDED for r in self.lines.mm(self.slot).values()), "the end")
        self.lines.quiet()


def conference(t):
    """QUEUE-14, 15, 16: join, hold, return, one leaves, everything ends."""
    a, b = t.two()
    t.refused(b, "JoinMultiparty")
    tag = t.join(a, b)
    t.leg("3-60 dialing", tag)
    t.leg("2-51 held")
    until(lambda: t.state(a, b) == [MM_HELD, MM_HELD], "the conversation waits")
    for path in (a, b):
        t.refused(path, "Hangup")
        t.refused(path, "A22xSetHeld", False)
    t.leg("3-60 active")
    t.signals.clear()
    t.leg("2-51 joined")
    until(lambda: t.marks("Multiparty", a, b) == [False, True], "the first member")
    assert t.marks("A22xJoining", a, b) == [True, True]
    t.leg("1-50 joined")
    until(lambda: t.marks("A22xJoining", a, b) == [False, False], "the end of the join")
    assert t.marks("Multiparty", a, b) == [True, True]
    assert t.state(a, b) == [MM_ACTIVE, MM_ACTIVE]
    # A client which acts on the end of the join already knows the members.
    seen = {a: {}, b: {}}
    until(lambda: sum("A22xJoining" in f for _, f in t.signals) == 2, "both signals")
    for path, fields in t.signals:
        seen[path].update(fields)
        if "A22xJoining" in fields and path == a:
            assert fields.get("Multiparty"), "one signal carries both"
    assert all(s.get("Multiparty") for s in seen.values())

    press = t.press(a, "A22xSetHeld", True)
    tag, words = t.lines.heard(MULTI, t.slot)
    assert words == "hold 1-50"
    press.end()
    t.leg("2-51 held manual")
    t.leg("1-50 held manual", tag)
    until(lambda: t.state(a, b) == [MM_HELD, MM_HELD], "the conference waits")
    until(lambda: t.marks("A22xCanHold", a, b) == [True, True], "it can return")
    assert t.marks("A22xCanJoin", a, b) == [False, False]
    press = t.press(b, "A22xSetHeld", False)
    tag, words = t.lines.heard(MULTI, t.slot)
    assert words == "accept 2-51"
    press.end()
    t.leg("2-51 active", tag)
    t.leg("1-50 active")
    until(lambda: t.state(a, b) == [MM_ACTIVE, MM_ACTIVE], "the conference returns")

    press = t.press(b, "Hangup")
    tag, words = t.lines.heard(MULTI, t.slot)
    assert words == "drop 2-51"
    press.end()
    t.leg("2-51 ended local", tag)
    until(lambda: t.state(a) == [MM_ACTIVE] and t.lines.open(t.slot) == [(MM_ACTIVE, A)],
          "one member is left")
    press = Deferred(t.f, MODEM[t.slot], VOICE, "HangupAll")
    tag, _ = t.lines.heard(DROP_ALL, t.slot)
    press.end()
    t.leg("1-50 ended local")
    t.leg("3-60 ended local")
    t.say(DONE, tag=tag)
    t.rest()


def refused_join(t):
    """The network refuses: two calls as before, and it can be tried again."""
    a, b = t.two()
    tag = t.join(a, b)
    t.say(REFUSED, "state", tag)
    until(lambda: t.marks("A22xJoining", a, b) == [False, False], "refused at once")
    assert t.state(a, b) == [MM_HELD, MM_ACTIVE]
    tag = t.join(a, b)
    t.leg("3-60 dialing", tag)
    t.leg("2-51 held")
    t.leg("3-60 ended failed:403")
    t.leg("2-51 active")
    until(lambda: t.marks("A22xJoining", a, b) == [False, False], "refused by the server")
    until(lambda: t.state(a, b) == [MM_HELD, MM_ACTIVE], "the conversation returns")
    assert t.marks("Multiparty", a, b) == [False, False]
    # Only one is taken over. The other one stays on hold beside it.
    tag = t.join(a, b)
    t.leg("3-61 dialing", tag)
    t.leg("2-51 held")
    t.leg("3-61 active")
    t.leg("2-51 joined")
    t.leg("1-50 failed join")
    until(lambda: t.marks("A22xJoining", a, b) == [False, False], "half a conference")
    assert t.marks("Multiparty", a, b) == [False, True]
    assert t.state(a, b) == [MM_HELD, MM_ACTIVE]
    for text in ("2-51 ended remote", "3-61 ended remote", "1-50 ended remote"):
        t.leg(text)
    t.say(DONE)
    t.rest()


def unknown_operator(t):
    """Nobody has named a server: no offer, and the method starts nothing."""
    a, b = t.two(server=None)
    until(lambda: t.marks("A22xCanHold", a, b) == [True, True], "two settled calls")
    assert t.marks("A22xCanJoin", a, b) == [False, False]
    t.refused(a, "JoinMultiparty")
    t.lines.quiet()
    assert t.state(a, b) == [MM_HELD, MM_ACTIVE]


def emergency_talk(t):
    """No program on the bus can put an emergency call aside, nor can a caller."""
    for slot in (1, 2):
        tag, _ = t.lines.heard(ENABLE, slot)
        t.lines.say(slot, MULTI_READY, tag=tag)
    t.say(SERVER, ROOM)
    path = str(t.f.mm(MODEM[t.slot], VOICE, "CreateCall", "a{sv}", {"number": "112"}))
    press = t.press(path, "Start")
    tag, number = t.lines.heard(DIAL, t.slot)
    assert number == "112"
    press.end()
    t.say(ANSWERED, tag=tag)
    t.leg("1-50 active")
    until(lambda: t.state(path) == [MM_ACTIVE], "the emergency conversation")
    t.leg("2-51 waiting " + B)
    other = until(lambda: [p for p in t.lines.mm(t.slot) if p != path], "a waiting caller")[0]
    assert t.marks("A22xCanHold", path, other) == [False, False]
    assert t.marks("A22xCanJoin", path, other) == [False, False]
    assert t.marks("A22xCanAcceptWaiting", other) == [False]
    assert not t.f.get(MODEM[t.slot], VOICE, "A22xCanAddCall")
    t.refused(path, "A22xSetHeld", True)
    t.refused(other, "Accept")
    t.refused(other, "JoinMultiparty")
    t.lines.quiet()
    assert t.state(path, other) == [MM_ACTIVE, MM_WAITING]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--modemd", type=Path, required=True)
    options, _ = parser.parse_known_args()
    failed = 0
    for scenario in (conference, refused_join, unknown_operator, emergency_talk):
        for slot in (1, 2):
            try:
                with pair(options.modemd, voice="groups") as (f, peer, _):
                    t = Line(f, peer, slot)
                    t.lines.online()
                    scenario(t)
                    assert f.service.poll() is None, "the service has ended"
                result = "PASS"
            except Exception as error:  # every scenario reports on its own
                at = traceback.extract_tb(error.__traceback__)[-1]
                failed, result = failed + 1, f"FAIL {type(error).__name__}: {error} at {at.line}"
            print(f"{scenario.__name__}-sim{slot}", result, flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
