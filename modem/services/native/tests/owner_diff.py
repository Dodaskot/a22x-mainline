"""Black-box Python oFono / Rust owner comparison. Private MM handlers only.

Every group reuses one isolated bus and replays its events on fresh, mutually
exclusive MM processes. Both adapters run unmodified. Call and line callbacks
are counted on the reference script only, separate from the comparison.
"""
import argparse
from collections import Counter
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
from xml.etree import ElementTree

import dbus
from gi.repository import GLib

from authority_provider import arguments, reference
from bridge_ussd import actions, event, state
from d18_provider import address, MARKER
from external_ofono import OFONO_FILE, OFONO_VOICE_ACK_SHA, wait
from ofono_bridge import (NUMBER, bridge, control, modems, names, phone, plan,
                          properties, resolve, stats, submitted, take)
from ofono_owner import DBUS, PROGRAM, owner_args
from private_fixture import (CALL, INTROSPECT, MM, MSG, OF, SMS, VOICE, fixture,
                             launch, stop)
from runner import SYSROOT, command

MODEM, SIM, NET = "Modem", "SimManager", "NetworkRegistration"
VC, VOICE_CHILD = "VoiceCallManager", "VoiceCall"
SM, MESSAGE, SUP = "MessageManager", "Message", "SupplementaryServices"
PROVIDER = Path(__file__).with_name("owner_diff_provider.py")
PYTHON = "a22x-ofono.py"
DIGEST = "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def traced(path):
    """Count execution in the exact source. No monkeypatch of either adapter."""
    addr = address(path)
    assert os.environ["A22X_OFONO_BUS"] == addr == os.environ["DBUS_SYSTEM_BUS_ADDRESS"]
    script = path.parent / PYTHON
    code = script.read_bytes()
    assert hashlib.sha256(code).hexdigest() == OFONO_VOICE_ACK_SHA
    code = compile(code, str(script), "exec")
    calls, lines = Counter(), set()

    def trace(frame, action, _):
        if frame.f_code.co_filename != str(script):
            return None
        if action == "call":
            calls[frame.f_code.co_firstlineno] += 1
        elif action == "line":
            lines.add(frame.f_lineno)
        return trace

    sys.argv = [str(script)]
    sys.settrace(trace)
    try:
        exec(code, {"__name__": "__main__", "__file__": str(script)})
    finally:
        sys.settrace(None)
        (path.parent / "trace.json").write_text(json.dumps(dict(calls=calls, lines=sorted(lines))))


@contextlib.contextmanager
def legacy(f, source):
    script = f.socket.parent / PYTHON
    script.write_bytes(source.read(OFONO_FILE, OFONO_VOICE_ACK_SHA))
    assert f.address == address(f.socket)
    env = dict(f.environment, A22X_OFONO_BUS=f.address)
    proc = subprocess.Popen([sys.executable, "-B", __file__, "--trace", str(f.socket)],
                            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    try:
        wait(lambda: proc.poll() is not None or f.bus.name_has_owner(OF))
        assert proc.poll() is None
        wait(lambda: len(modems(f)) == 2)
        yield proc
    finally:
        if proc.poll() is None:
            proc.terminate()
        _, err = proc.communicate(timeout=5)
        assert not err and proc.returncode == 0, (proc.returncode, err[:500])


@contextlib.contextmanager
def provider(f, options, additional=False):
    args = [sys.executable, "-B", PROVIDER, "--private-socket", str(f.socket),
            "--daemon-sha256", options.daemon_sha256, "--tree", options.tree]
    proc, ready = launch(args + (["--additional"] if additional else []), f.environment)
    try:
        assert ready == "READY"
        params = owner_args(f, options.program)
        assert int(params[-3]) == proc.pid
        yield proc, params
    finally:
        stop(proc)


def members(f, path):
    xml = f.call(OF, path, INTROSPECT, "Introspect")
    registry = {}
    for iface in ElementTree.fromstring(xml).findall("interface"):
        name = iface.get("name")
        if not name.startswith(OF + "."):
            continue
        for item in iface:
            assert item.tag in ("method", "signal")
            key = ".".join([name.removeprefix(OF + "."), item.get("name")])
            args = [(arg.get("type"), arg.get("direction", "out" if item.tag == "signal" else "in"))
                    for arg in item.findall("arg")]
            assert key not in registry
            registry[key] = [item.tag, "".join(t for t, d in args if d == "in"),
                             "".join(t for t, d in args if d == "out")]
    return registry


def canonical(obj, key=None):
    if isinstance(obj, dbus.ObjectPath):
        match = re.fullmatch(r"/a22x_sim([12])(?:_m\d+_g\d+)?(?:/(voicecall|message_)[\d_]+)?", str(obj))
        assert match, obj
        return "line" + match[1] + ("/" + match[2].rstrip("_") if match[2] else "")
    if isinstance(obj, (tuple, list)):
        row = [canonical(v) for v in obj]
        return sorted(row) if key in ("Interfaces", "Features", "EmergencyNumbers", "LockedPins") else row
    if isinstance(obj, dict):
        return {str(k): canonical(v, str(k)) for k, v in obj.items()}
    if isinstance(obj, dbus.Boolean):
        return bool(obj)
    if isinstance(obj, dbus.Byte):
        return {"y": int(obj)}
    if isinstance(obj, str):
        if key in ("StartTime", "SentTime", "LocalSentTime"):
            # Only a synthetic fixed date or the current wall clock is allowed.
            if not obj.startswith("2025-02-01"):
                import datetime
                stamp = datetime.datetime.strptime(obj, "%Y-%m-%dT%H:%M:%S%z")
                assert abs(stamp.timestamp() - time.time()) < 30
                return "<observed-now>"
        return str(obj)
    if obj is None or isinstance(obj, int):
        return obj
    raise TypeError(type(obj))


def out(value):
    return {"ok": canonical(value)}


def fail(error):
    return {"error": str(error.get_dbus_name())}


class Probe:
    def __init__(self, f, reference):
        self.f = f
        self.reference = reference
        self.radios = names(f)
        assert set(self.radios) == {1, 2}
        self.registry = {}
        self.visited = set()
        self.cases = {}
        self.recorded = []
        self.inputs = []
        self.register("/")
        for radio in self.radios.values():
            self.register(radio)
        take(f)

    def register(self, path):
        for key, shape in members(self.f, path).items():
            assert self.registry.setdefault(key, shape) == shape

    def put(self, slot, kind, value):
        key = str(slot) + "." + kind
        assert key not in self.cases, key
        self.cases[key] = value

    def request(self, slot, reason, iface, method, signature="", *args, child=None):
        target = child or (self.radios[slot] if slot else "/")
        key = iface + "." + method
        assert self.registry[key][:2] == ["method", signature], (key, signature)
        self.visited.add(key)
        self.inputs.append([slot, reason, key, signature, canonical(args)])
        try:
            result = self.f.of(target, iface, method, signature, *args)
            self.put(slot, key + "." + reason, out(result))
            return result
        except dbus.DBusException as error:
            self.put(slot, key + "." + reason, fail(error))
            return None

    def signals(self, slot, label):
        rows = []
        for path, iface, member, signature, args in take(self.f):
            key = iface.removeprefix(OF + ".") + "." + member
            assert self.registry[key] == ["signal", "", signature], (key, signature)
            self.recorded.append(key)
            values = canonical(args)
            if member == "PropertyChanged":
                values = [str(args[0]), canonical(args[1], str(args[0]))]
            normalized = "/" if path == "/" else canonical(dbus.ObjectPath(path))
            rows.append([normalized, key, values])
        self.put(slot, "signals." + label, rows)
        return rows


def basic(p):
    p.request(0, "inventory", "Manager", "GetModems")
    for slot in (1, 2):
        for iface in (MODEM, SIM, NET, VC, SM, SUP):
            p.request(slot, "initial", iface, "GetProperties")
        for field in ("Powered", "Online"):
            for name, value in (("current", True), ("change", False), ("type", "yes")):
                p.request(slot, field + name, MODEM, "SetProperty", "sv", field, value)
        p.request(slot, "fixed", MODEM, "SetProperty", "sv", "Lockdown", False)
        p.request(slot, "name", MODEM, "SetProperty", "sv", "Name", "new")
        p.request(slot, "readonly", SIM, "SetProperty", "sv", "SubscriberNumbers", dbus.Array([], signature="s"))
        for method, kind, sig in [("EnterPin", "pin", "ss"), ("ResetPin", "puk", "sss"),
                                  ("ChangePin", "pin", "sss"), ("LockPin", "pin", "ss"),
                                  ("UnlockPin", "pin", "ss")]:
            for typ in (kind, "unsupported"):
                # Deliberately non-credential sentinels. The synthetic MM
                # does not register any SIM control method or transport.
                p.request(slot, typ, SIM, method, sig, typ, *(["synthetic"] * (len(sig) - 1)))
        for method in ("GetOperators", "Scan", "Register"):
            p.request(slot, "initial", NET, method)
        p.request(slot, "empty", VC, "GetCalls")
        for method in ("DialLast", "ReleaseAndAnswer", "HoldAndAnswer", "ReleaseAndSwap",
                       "Transfer", "SwapCalls", "CreateMultiparty", "HangupMultiparty"):
            p.request(slot, "unavailable", VC, method)
        p.request(slot, "memory", VC, "DialMemory", "ss", "1", "default")
        p.request(slot, "private", VC, "PrivateChat", "o", dbus.ObjectPath(p.radios[slot]))
        for fmt, number, clir in (("invalid", "abc", ""), ("hidden", NUMBER, "enabled"),
                                  ("unknown", NUMBER, "?"), ("oversize", "9" * 81, "default")):
            p.request(slot, fmt, VC, "Dial", "ss", number, clir)
        for tag, text in (("invalid", "Q"), ("idle", "1")):
            p.request(slot, tag, VC, "SendTones", "s", text)
        p.request(slot, "empty", SM, "GetMessages")
        for name, value in (("Alphabet", "default"), ("Bearer", "cs"), ("ServiceCenterAddress", "x"),
                            ("Unsupported", False), ("UseDeliveryReports", "true")):
            p.request(slot, name, SM, "SetProperty", "sv", name, value)
        for label, to, text in (("address", "++", "a"), ("blank", NUMBER, ""), ("length", "0" * 21, "a")):
            p.request(slot, label, SM, "SendMessage", "ss", to, text)
        p.request(slot, "blank", SUP, "Initiate", "s", "")
        p.request(slot, "idle", SUP, "Respond", "s", "1")
        p.request(slot, "idle", SUP, "Cancel")
    assert not any(re.search(r"[12]$", k) for k in actions(p.f))
    p.signals(0, "readonly")



def calls(p):
    f = p.f
    for slot, radio in sorted(p.radios.items()):
        other = p.radios[3-slot]
        path = p.request(slot, "new", VC, "Dial", "ss", NUMBER, "default")
        assert path and path.startswith(radio + "/") and not f.of(other, VC, "GetCalls")
        p.register(path)
        p.request(slot, "dialing", VC, "GetCalls")
        p.request(slot, "dialing", VOICE_CHILD, "GetProperties", child=path)
        p.request(slot, "outgoing", VOICE_CHILD, "Answer", child=path)
        p.request(slot, "unsupported", VOICE_CHILD, "Deflect", "s", NUMBER, child=path)
        current, = [c for c in f.mm(phone(slot), VOICE, "ListCalls") if f.get(c, CALL, "State") == 1]
        control(f, "Step", "os", current, "alerting")
        wait(lambda: properties(f, path, VOICE_CHILD)["State"] == "alerting")
        p.request(slot, "alerting", VOICE_CHILD, "GetProperties", child=path)
        p.request(slot, "release", VOICE_CHILD, "Hangup", child=path)
        wait(lambda: not f.of(radio, VC, "GetCalls"))
        p.signals(slot, "outbound")
        p.request(slot, "gone", VOICE_CHILD, "GetProperties", child=path)
        control(f, "Step", "os", current, "deleted")
        source = control(f, "Incoming", "ys", slot, "call")
        path = wait(lambda: f.of(radio, VC, "GetCalls"))[0][0]
        p.request(slot, "incoming", VOICE_CHILD, "GetProperties", child=path)
        p.request(slot, "incoming", VOICE_CHILD, "Answer", child=path)
        assert f.get(source, CALL, "State") == 3
        control(f, "Step", "os", source, "active")
        wait(lambda: properties(f, path, VOICE_CHILD)["State"] == "active")
        p.request(slot, "active", VOICE_CHILD, "GetProperties", child=path)
        p.request(slot, "active", VC, "SendTones", "s", "1a")
        p.request(slot, "active", VC, "HangupAll")
        # No blanket fallback or retry. A provider with no HangupAll route
        # can still report an unrelated remote release.
        if f.get(source, CALL, "State") != 7:
            control(f, "Step", "os", source, "ended")
        wait(lambda: not f.of(radio, VC, "GetCalls"))
        p.signals(slot, "inbound")
    assert all(stats(f)[verb + str(i)] == 1 for verb in ("dial", "answer") for i in (1, 2))


def messages(p):
    f = p.f
    for slot, radio in sorted(p.radios.items()):
        p.request(slot, "set", SM, "SetProperty", "sv", "UseDeliveryReports", True)
        p.request(slot, "same", SM, "SetProperty", "sv", "UseDeliveryReports", True)
        p.request(slot, "set", SM, "GetProperties")
        p.signals(slot, "reports")
        for i, result in enumerate(("ok", "negative", "timeout"), 1):
            path = p.request(slot, result, SM, "SendMessage", "ss", NUMBER, "synthetic")
            assert path and path.startswith(radio + "/")
            submitted(f, slot, i)
            p.register(path)
            p.request(slot, result, SM, "GetMessages")
            p.request(slot, result, MESSAGE, "GetProperties", child=path)
            p.request(slot, result, MESSAGE, "Cancel", child=path)
            current, = [m for m in f.mm(phone(slot), MSG, "List") if f.get(m, SMS, "State") == 4]
            assert f.get(current, SMS, "DeliveryReportRequest")
            resolve(f, result)
            wait(lambda: not f.of(radio, SM, "GetMessages"))
            p.signals(slot, result)
            p.request(slot, result + "-gone", MESSAGE, "GetProperties", child=path)
    assert all(stats(f)["submit" + str(i)] == 3 for i in (1, 2))


def incoming(p):
    f = p.f
    for slot in (1, 2):
        for kind in ("receiving", "dated", "flash", "damaged", "report", "binary", "empty"):
            current = control(f, "Incoming", "ys", slot, kind)
            if kind == "receiving":
                # A RECEIVING object must not produce an early delivery.
                time.sleep(.05)
                assert not p.signals(slot, "receiving-incomplete")
                control(f, "Step", "os", current, "received")
            control(f, "Step", "os", current, "repeat")
            if kind not in ("report", "binary", "empty"):
                def signalled():
                    f.of("/", "Manager", "GetModems")
                    loop = GLib.MainContext.default()
                    while loop.pending():
                        loop.iteration(False)
                    return any(s[1].startswith(OF + ".") for s in f.signals)
                wait(signalled, seconds=3)
            time.sleep(.04)
            rows = p.signals(slot, "rx-" + kind)
            if kind in ("report", "binary"):
                assert not rows
            elif kind != "empty":
                assert len(rows) == 1 and rows[0][0] == "line" + str(slot), rows
            control(f, "Step", "os", current, "deleted")
    assert not actions(f)



def supplementary(p):
    f = p.f
    for slot, radio in sorted(p.radios.items()):
        def exchange(reason, member, request, response):
            key = SUP + "." + member
            p.visited.add(key)
            p.inputs.append([slot, reason, key, "s", [request]])
            entries = []
            before = stats(f).get(member.lower() + str(slot), 0)
            f.bus.call_async(OF, radio, OF + "." + SUP, member, "s", (request,),
                             lambda *args: entries.append(out(args[0] if len(args) == 1 else args)),
                             lambda exc: entries.append(fail(exc)), timeout=5)
            wait(lambda: stats(f).get(member.lower() + str(slot)) == before + 1 and
                 state(f, radio) == "active")
            p.request(slot, reason + "-busy", SUP, "Initiate", "s", "*123#")
            if response == "cancel":
                p.request(slot, "active", SUP, "Cancel")
            else:
                event(f, slot, response)

            def done():
                loop = GLib.MainContext.default()
                while loop.pending():
                    loop.iteration(False)
                return entries
            wait(done, seconds=4)
            assert len(entries) == 1
            p.put(slot, key + "." + reason, entries[0])
            wait(lambda: state(f, radio) == ("user-response" if response == "request" else "idle"))
            p.signals(slot, "ussd-" + reason)

        exchange("start", "Initiate", "*123#", "request")
        exchange("reply", "Respond", "1", "end")
        exchange("abort", "Initiate", "*123#", "cancel")
        exchange("error", "Initiate", "*123#", "error")
        event(f, slot, "network-request")
        wait(lambda: state(f, radio) == "user-response")
        p.signals(slot, "network-request")
        exchange("network-reply", "Respond", "1", "end")
        event(f, slot, "network-notification")
        time.sleep(.05)
        p.signals(slot, "network-notification")
        assert stats(f)["respond" + str(slot)] == 2
        assert stats(f)["initiate" + str(slot)] == 3
        assert stats(f)["cancel" + str(slot)] == 1


def turnover(p):
    f = p.f
    prev = dict(p.radios)
    p.request(2, "card-specific", SM, "SetProperty", "sv", "UseDeliveryReports", True)
    take(f)
    plan(f, "remove2")
    wait(lambda: len(names(f)) == 1)
    assert names(f)[1] == prev[1]
    p.request(0, "one", "Manager", "GetModems")
    p.signals(2, "removal")
    p.request(2, "gone", SM, "GetMessages")
    plan(f, "return2")
    wait(lambda: len(names(f)) == 2)
    assert names(f)[1] == prev[1]
    p.radios = names(f)
    p.put(2, "reused", prev[2] == p.radios[2])
    p.request(2, "fresh", SM, "GetProperties")
    p.signals(2, "return")
    assert not actions(f)


def generation(p):
    f = p.f
    old = dict(p.radios)
    p.request(2, "set", SM, "SetProperty", "sv", "UseDeliveryReports", True)
    path = p.request(2, "pending", SM, "SendMessage", "ss", NUMBER, "synthetic")
    p.register(path)
    submitted(f, 2, 1)
    p.signals(2, "queued")
    plan(f, "replace2")
    if not p.reference:
        wait(lambda: names(f).get(2, old[2]) != old[2])
    assert names(f)[1] == old[1]
    p.radios = names(f)
    p.put(2, "reused", p.radios[2] == old[2])
    p.request(2, "fresh", SM, "GetProperties")
    p.request(2, "old", MESSAGE, "GetProperties", child=path)
    p.signals(2, "replacement")
    resolve(f, "ok")
    wait(lambda: not f.of(p.radios[2], SM, "GetMessages"))
    p.signals(2, "late")
    assert stats(f)["Create"] == stats(f)["Send"] == stats(f)["submit2"] == 1


def locked(p):
    f = p.f
    for choice in ("primary-pin", "primary-puk", "secondary-pin", "secondary-puk", "unlocked"):
        plan(f, choice)
        if p.reference:
            time.sleep(.06)
        else:
            wait(lambda: properties(f, names(f)[2], SIM).get("PinRequired") ==
                 {"primary-pin": "pin", "primary-puk": "puk", "secondary-pin": "pin2",
                  "secondary-puk": "puk2", "unlocked": "none"}[choice])
        assert names(f)[1] == p.radios[1]
        p.radios = names(f)
        p.request(2, choice, SIM, "GetProperties")
        p.request(2, choice, MODEM, "GetProperties")
        p.signals(2, choice)
    assert not actions(f)


def uncertainty(p):
    f = p.f
    source = control(f, "Incoming", "ys", 2, "call")
    path = wait(lambda: f.of(p.radios[2], VC, "GetCalls"))[0][0]
    p.register(path)
    p.signals(2, "incoming")
    plan(f, "uncertain-hangup")
    p.request(2, "uncertain", VOICE_CHILD, "Hangup", child=path)
    p.request(2, "still-live", VOICE_CHILD, "GetProperties", child=path)
    control(f, "Step", "os", source, "ended")
    wait(lambda: not f.of(p.radios[2], VC, "GetCalls"))
    p.signals(2, "remote-end")
    assert stats(f)["hangup2"] == 1


def departure(p):
    f = p.f
    # The outer scope expects the MM name to vanish in this case.
    p.backend.terminate()
    p.backend.wait(timeout=5)
    if p.reference:
        wait(lambda: not modems(f))
        p.signals(0, "mm-exit")
    else:
        wait(lambda: not f.bus.name_has_owner(OF))
        p.put(0, "signals.mm-exit", [])
    p.put(0, "withdrawn", not f.bus.name_has_owner(OF) or not modems(f))
    p.put(0, "name-released", not f.bus.name_has_owner(OF))



def radio(p):
    f = p.f
    plan(f, "radio-update")
    wait(lambda: properties(f, p.radios[1], NET)["Name"] == "Synthetic network")
    wait(lambda: "000" in properties(f, p.radios[1], VC)["EmergencyNumbers"])
    for iface in (NET, VC):
        p.request(1, "updated", iface, "GetProperties")
    events = p.signals(1, "network")
    assert len(events) == 2, events
    assert not actions(f)


def no_ack(p):
    f = p.f
    # Introspect the queued Message from a separate confirmed control.
    confirmed = p.request(2, "control", SM, "SendMessage", "ss", NUMBER, "control")
    submitted(f, 2, 1)
    p.register(confirmed)
    resolve(f, "ok")
    wait(lambda: not f.of(p.radios[2], SM, "GetMessages"))
    p.signals(2, "control")
    plan(f, "missing-ack")
    path = p.request(1, "unconfirmed", SM, "SendMessage", "ss", NUMBER, "synthetic")
    wait(lambda: stats(f).get("missing-ack") == 1)
    if p.reference:
        p.register(path)
        time.sleep(.1)
    else:
        wait(lambda: not f.of(p.radios[1], SM, "GetMessages"))
    p.request(1, "unconfirmed", SM, "GetMessages")
    p.signals(1, "unconfirmed")
    assert not stats(f).get("submit1")


def competition(options, source, withdraw):
    pairs = []
    with fixture(start=False) as f:
        if not withdraw:
            assert f.bus.request_name(OF, 4) == 1
        for is_python in (True, False):
            with provider(f, options) as (_, args):
                if withdraw:
                    plan(f, "withdraw-mm")
                env = dict(f.environment, A22X_OFONO_BUS=f.address)
                if is_python:
                    (f.socket.parent / PYTHON).write_bytes(source.read(OFONO_FILE, OFONO_VOICE_ACK_SHA))
                    args = [sys.executable, "-B", __file__, "--trace", str(f.socket)]
                proc = subprocess.Popen(args, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                try:
                    if withdraw and is_python:
                        wait(lambda: not f.bus.name_has_owner(MM))
                        assert not modems(f)
                        time.sleep(.1)
                        proc.terminate()
                    stdout, stderr = proc.communicate(timeout=6)
                    if is_python:
                        assert proc.returncode == (0 if withdraw else 73) and not stderr
                    else:
                        assert proc.returncode != 0 and not stdout, stderr
                finally:
                    if proc.poll() is None:
                        proc.terminate()
                        proc.wait(timeout=5)
                if withdraw:
                    assert not f.bus.name_has_owner(MM) and not f.bus.name_has_owner(OF)
                else:
                    assert f.bus.get_name_owner(OF) == f.bus.get_unique_name()
                    assert not actions(f) and not control(f, "Reads").get("Invoke", 0)
                pairs.append({"0.owned-conflict" if not withdraw else "0.stale-discovery":
                              {"adapter_exited": True, "actuated": False}})
        trace = json.loads((f.socket.parent / "trace.json").read_text())
        return dict(inputs=[], registry={}, methods=[], python_trace=trace, python=pairs[0],
                    rust=pairs[1], signals=[[], []], stats=[{}, {}], invocations=[0, 0])



def controls(p):
    for slot in (1, 2):
        for method, kind, sig in [("EnterPin", "pin", "ss"), ("ResetPin", "puk", "sss"),
                                  ("ChangePin", "pin", "sss"), ("LockPin", "pin", "ss"),
                                  ("UnlockPin", "pin", "ss")]:
            p.request(slot, "typed-sink", SIM, method, sig, kind, *(["synthetic"] * (len(sig) - 1)))
        for method in ("HoldAndAnswer", "ReleaseAndAnswer"):
            p.request(slot, "typed-sink", VC, method)
    expected = {"fixture" + method + str(i): 1 for method in
                ("SendPin", "SendPuk", "ChangePin", "EnablePin", "DisablePin",
                 "HoldAndAccept", "HangupAndAccept") for i in (1, 2)}
    assert actions(p.f) == (expected if p.reference else {})


def run_case(options, source, check):
    sessions = []
    with fixture(start=False) as f:
        bus = f.call(DBUS, "/org/freedesktop/DBus", DBUS, "GetId")
        for is_python in (True, False):
            with provider(f, options, check == controls) as (mm, args):
                peer = f.bus.get_name_owner(MM)
                with (legacy(f, source) if is_python else bridge(f, args)) as proc:
                    probe = Probe(f, is_python)
                    probe.backend = mm
                    if check == departure:
                        probe.stats = actions(f)
                        probe.invocations = int(control(f, "Reads").get("Invoke", 0))
                        check(probe)
                    else:
                        check(probe)
                        assert proc.poll() is None and f.bus.get_name_owner(MM) == peer
                        probe.stats = actions(f)
                        probe.invocations = int(control(f, "Reads").get("Invoke", 0))
                    probe.put(0, "transport", {k: v for k, v in probe.stats.items() if k[-1] in "12"})
                    assert f.call(DBUS, "/org/freedesktop/DBus", DBUS, "GetId") == bus
                assert not f.bus.name_has_owner(OF)
            assert not f.bus.name_has_owner(MM)
            sessions.append(probe)
        py, rs = sessions
        trace = json.loads((f.socket.parent / "trace.json").read_text())
        assert py.inputs == rs.inputs
        assert py.registry == rs.registry
        assert py.cases.keys() == rs.cases.keys()
        return dict(inputs=py.inputs, registry=py.registry, methods=sorted(py.visited),
                    python_trace=trace, python=py.cases, rust=rs.cases,
                    signals=[py.recorded, rs.recorded], stats=[py.stats, rs.stats],
                    invocations=[py.invocations, rs.invocations])


def main():
    if not __debug__ or os.getuid() == 0:
        raise SystemExit("use ordinary account and enabled assertions")
    if len(sys.argv) == 3 and sys.argv[1] == "--trace":
        return traced(Path(sys.argv[2]))
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--program", type=Path, default=PROGRAM)
    parser.add_argument("--only", action="append", default=[])
    options = parser.parse_args()
    if not options.tree or options.daemon_sha256 != DIGEST:
        parser.error("use the pinned private tree")
    source = reference(options)
    script = source.read(OFONO_FILE, OFONO_VOICE_ACK_SHA)
    assert len(script.splitlines()) == 1181
    sha = digest(options.program)
    version = subprocess.run(command(options.program) + ["--version"], capture_output=True,
                             text=True, timeout=5, check=True).stdout.strip()
    groups = {}
    tests = [basic, calls, messages, incoming, supplementary, turnover, generation, locked, uncertainty, departure, radio, no_ack, controls]
    assert set(options.only).issubset({t.__name__ for t in tests})
    for test in tests:
        if not options.only or test.__name__ in options.only:
            print("checking", test.__name__, file=sys.stderr, flush=True)
            groups[test.__name__] = run_case(options, source, test)
    if not options.only:
        for withdraw in (False, True):
            group = "withdrawal" if withdraw else "competition"
            print("checking", group, file=sys.stderr, flush=True)
            groups[group] = competition(options, source, withdraw)
    assert sha == digest(options.program)
    print(json.dumps(dict(program=sha, version=version, source=OFONO_VOICE_ACK_SHA,
                          daemon=DIGEST, qemu=bool(SYSROOT), physical="NOT_RUN",
                          groups=groups), sort_keys=True))


if __name__ == "__main__":
    main()
