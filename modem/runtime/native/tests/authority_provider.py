"""Real, SHA-checked Authority1 and MM handlers. All transport stays synthetic.

Modemd is never constructed. The parent fixture registers the limited set of
ordinary methods needed for the Python reference. In the native tests only
read-only standard methods and the actual Authority1 interface can be used.
"""
import argparse
import contextlib
from dataclasses import replace
import io
from pathlib import Path
import re

from gi.repository import Gio, GLib

from bridge_provider import ACTIONS, ActiveProvider, EXT, DBUS, V
from reference import SOURCES, Source


def arguments(parser):
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--tree", type=Path)
    source.add_argument("--commit")
    parser.add_argument("--daemon-sha256", required=True)
    return parser


def reference(args):
    if (not re.fullmatch("[0-9a-f]{64}", args.daemon_sha256)
            or args.commit is not None and not re.fullmatch("[0-9a-f]{40}", args.commit)):
        raise ValueError("the exact daemon SHA-256 and tree or commit are required")
    SOURCES["authority"] = replace(SOURCES["release-ack"],
                                   commit=args.commit or "uncommitted",
                                   daemon=args.daemon_sha256)
    return Source("authority", args.tree, git_snapshot=args.commit is not None)


class AuthorityProvider(ActiveProvider):
    def __init__(self, socket, source, legacy):
        super().__init__(socket, source)
        m, d = self.m, self.d
        self.legacy = legacy
        self.readers = {}
        d.authority = auth = m.ModemAuthority(d)
        d.voice_attempts = {}
        d.ussi_probe = None
        self.original_snapshot = auth.snapshot
        auth.snapshot = self.snapshot
        self.original_call = d.call
        d.call = self.dispatch
        self.original_get = d.get
        d.get = self.read_property
        self.bad_binding = None
        if not self.bus.register_object(m.ROOT, m.info(auth.NAME, auth.BODY),
                                        self.call, None, None):
            raise RuntimeError("private authority registration failed")

    def read_property(self, bus, sender, path, iface, name):
        # Turn over SIM2 while the frontend reads an already discovered
        # child. Return the original value and leave the old object on MM.
        value = self.original_get(bus, sender, path, iface, name)
        if (self.plan in ("hotplug-call", "rebind-call") and path in self.d.calls
                and name == "State" and self.d.persim.lane_of(path) == 1):
            if self.plan == "hotplug-call":
                self.fresh_card(1)
            else:
                self.bad_binding = path
            self.plan = ""
            self.reads["DuringCall"] += 1
        return value

    def snapshot(self):
        # Corrupt only deliberately selected test rows, after running the
        # real mapper. No valid snapshot is fabricated here.
        m = self.m
        lines, children = self.original_snapshot()
        if self.bad_binding is not None:
            # One validly typed but contradictory row, after GetAll.
            children[self.bad_binding] = (1, 1, False)
        if self.plan == "rewind-gate":
            sim, slot, epoch, flags = lines[m.MODEM2]
            assert epoch == 2
            lines[m.MODEM2] = sim, slot, 1, flags
        if self.plan in ("bad-slot", "bad-generation", "bad-flag", "bad-card", "bad-release",
                          "bad-ussd", "zero-generation"):
            sim, slot, epoch, flags = lines[m.MODEM2]
            if self.plan == "bad-slot":
                slot = 1
            if self.plan == "bad-card":
                sim = m.SIM
            if self.plan == "bad-flag":
                flags |= 128
            if self.plan == "bad-release":
                flags &= ~1
            if self.plan == "bad-ussd":
                flags = 8
            if self.plan == "zero-generation":
                epoch = 0
            if self.plan == "bad-generation":
                children[m.ROOT + "/SMS/17"] = (2, epoch + 1, False)
            lines[m.MODEM2] = sim, slot, epoch, flags
        if self.plan == "both-ussd":
            lines = {k: (s, i, g, flags | 8) for k, (s, i, g, flags) in lines.items()}
        return lines, children

    def dispatch(self, bus, sender, path, iface, method, args, invocation):
        # Count exactly the ordinary handler invocations forwarded by
        # Authority, not the number of submitted RPCs.
        m, d = self.m, self.d
        through_authority = d.persim.guard is not None
        if through_authority:
            assert method in m.ModemAuthority.ROUTES
            self.count[method] += 1
            if self.plan == "during-handler":
                self.plan = ""
                self.fresh_card(d.persim.guard[0])
        self.original_call(bus, sender, path, iface, method, args, invocation)
        if through_authority and ((method == "Create" and self.plan == "after-sms") or
                                  (method == "CreateCall" and self.plan == "after-call")):
            self.plan = ""
            self.fresh_card(d.persim.lane_for(path))

    def fresh_card(self, lane):
        self.generation[lane] += 10
        self.d.sms_centres[lane] = self.generation[lane]
        self.d.authority.refresh()

    def ussd_event(self, slot, mode):
        if mode == "network-request":
            self.d.ussd_gen = self.generation[slot - 1]
        super().ussd_event(slot, mode)

    def action(self, method, args, inv):
        m, d = self.m, self.d
        if method == "Plan":
            choice, = args
            if choice in ("hotplug-active", "hotplug-gate", "permanent-active", "rewind-gate"):
                self.plan = choice
                self.emit(m.ROOT, d.authority.NAME, "Changed", V("()", ()))
                return inv.return_value(None)
            if choice in ("hotplug-call", "rebind-call", "bad-slot", "bad-generation", "bad-flag",
                          "bad-card", "bad-release", "bad-ussd", "both-ussd", "zero-generation",
                          "before-invoke",
                          "during-handler", "wrong-version", "bad-uid", "during-check",
                          "after-preflight", "trial-pinned"):
                self.plan = choice
                return inv.return_value(None)
            if choice in ("primary-pin", "primary-puk", "secondary-pin", "secondary-puk",
                          "unlocked"):
                code = {"primary-pin": 2, "primary-puk": 4, "secondary-pin": 3,
                        "secondary-puk": 5, "unlocked": 1}[choice]
                props = d.sim2.objects[m.MODEM2][m.MM_MODEM]
                props["UnlockRequired"] = V("u", code)
                props["State"] = V("i", 2 if code in (2, 4) else 8)
                d.authority.refresh()
                self.emit(m.MODEM2, m.DBUS_PROPS, "PropertiesChanged",
                          V("(sa{sv}as)", (m.MM_MODEM, {}, ["UnlockRequired", "State"])))
                return inv.return_value(None)
            if choice == "legacy-sms":
                d.persim.legacy_send = True
                self.emit(m.ROOT, d.authority.NAME, "Changed", V("()", ()))
                return inv.return_value(None)
        return super().action(method, args, inv)

    def call(self, bus, sender, path, iface, method, args, invocation):
        m, d = self.m, self.d
        if (self.plan in ("hotplug-active", "permanent-active")
                and iface == m.DBUS_PROPS and path == m.SIM2 and method == "Get"
                and args.unpack() == (m.MM_SIM, "Active")):
            self.reads["MissingActive"] += 1
            if self.plan == "hotplug-active":
                self.plan = ""
                self.fresh_card(1)
            return invocation.return_dbus_error(DBUS + ".Error.UnknownObject", "withdrawn")
        if self.plan == "trial-pinned" and iface != ACTIONS:
            message = invocation.get_message()
            if (message.get_destination() != self.bus.get_unique_name() or
                    not message.get_flags() & Gio.DBusMessageFlags.NO_AUTO_START):
                self.reads["NotPinned"] += 1
                return invocation.return_dbus_error(DBUS + ".Error.AccessDenied", "pinned reads only")
            self.reads["Pinned"] += 1
        if iface == d.authority.NAME:
            self.reads[method] += 1
            if method == "GetSnapshot":
                index = self.readers.setdefault(sender, len(self.readers))
                self.reads[f"Reader{index}"] += 1
            if self.plan == "wrong-version" and method == "GetSnapshot":
                return invocation.return_value(V(d.authority.SIGNATURE, (2, {}, {})))
            # Rotate during the preflight or immediately after its
            # second snapshot, before the name would be claimed.
            if method == "GetSnapshot" and (self.plan in ("during-check", "hotplug-gate") or (
                    self.plan == "after-preflight" and self.reads[f"Reader{index}"] == 2)):
                self.plan = ""
                d.call(bus, sender, path, iface, method, args, invocation)
                self.fresh_card(1)
                return
            if self.plan == "bad-uid":
                d.authority.UID = m.ModemAuthority.UID + 1
            if self.plan == "before-invoke" and method == "Invoke":
                self.plan = ""
                self.fresh_card(d.persim.lane_for(args.get_child_value(0).unpack()))
            with contextlib.redirect_stdout(io.StringIO()):
                return d.call(bus, sender, path, iface, method, args, invocation)
        if (iface == m.DBUS_PROPS and path in (m.SIM, m.SIM2) and method == "Get"
                and args.unpack() == (m.MM_SIM, "EmergencyNumbers")):
            self.reads["EmergencyNumbers"] += 1
            props = m.PROPS if path == m.SIM else d.sim2.objects
            return invocation.return_value(V("(v)", (props[path][m.MM_SIM]["EmergencyNumbers"],)))
        if (iface == EXT or (iface == m.DBUS_PROPS and path == m.ROOT)
                or (not self.legacy and iface in self.allowed and method not in ("List", "ListCalls"))):
            self.count["disallowed"] += 1
            return invocation.return_dbus_error(DBUS + ".Error.AccessDenied", "unsupported route")
        return super().call(bus, sender, path, iface, method, args, invocation)


if __name__ == "__main__":
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--private-socket", type=Path, required=True)
    parser.add_argument("--legacy", action="store_true")
    options = parser.parse_args()
    provider = AuthorityProvider(options.private_socket, reference(options), options.legacy)
    print("READY", flush=True)
    GLib.MainLoop().run()
