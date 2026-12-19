"""Private, explicitly synthetic profile for the three exact-target operations.

Only orchestration is new here. Authorized commands reach the original D18
handlers from the SHA-locked source. Terminate media, radio and timer I/O at
counting sinks. Never instantiate a physical provider or disclose tones.
"""
import argparse
from pathlib import Path

from gi.repository import Gio, GLib

from authority_provider import AuthorityProvider, arguments, reference
from bridge_provider import NUMBER, V
from d18_provider import address


PROFILES = {
    "supported": ("(uu)", ((1, 7),)),
    "none": ("(uu)", ((1, 0),)),
    "version": ("(uu)", ((2, 7),)),
    "flags": ("(uu)", ((1, 15),)),
    "split": ("uu", (1, 7)),
    "wide": ("(ut)", ((1, 7),)),
    "trailing": ("(uu)s", ((1, 7), "extra")),
}


class ProfileSource:
    def __init__(self, source, shape):
        self.source, self.shape = source, shape

    def modules(self):
        module, profile = self.source.modules()
        output = {"uu": ["u", "u"], "(uu)s": ["(uu)", "s"]}.get(self.shape, [self.shape])
        args = "".join(f'<arg type="{t}" direction="out"/>' for t in output)
        module.ModemAuthority.BODY += f'<method name="VoiceOperations">{args}</method>'
        return module, profile


class Receipt:
    """Only alter successful replies *after* the actual test transport ran."""

    def __init__(self, provider, lane, invocation):
        self.provider, self.lane, self.invocation = provider, lane, invocation

    def return_value(self, reply):
        p = self.provider
        assert reply.get_type_string() == "(av)" and reply.unpack() == ([],)
        assert p.count["transport"] == p.count["replies"] + 1
        p.count["replies"] += 1
        if p.plan == "unacknowledged":
            p.lost = self.invocation
            return
        if p.plan == "timeout":
            return self.invocation.return_dbus_error(p.m.I + ".Error.Core.Timeout", "unknown")
        if p.plan == "invalid-ack":
            return self.invocation.return_value(V("(av)", ([V("b", True)],)))
        if p.plan == "replace-after":
            p.fresh_card(self.lane)
        return self.invocation.return_value(reply)

    def return_dbus_error(self, name, reason):
        self.invocation.return_dbus_error(name, reason)


class VoiceProvider(AuthorityProvider):
    def __init__(self, socket, source, profile):
        address(socket)
        self.shape, self.output = PROFILES[profile]
        super().__init__(socket, ProfileSource(source, self.shape), legacy=False)
        m, d = self.m, self.d
        self.original_invoke = d.authority.invoke
        d.authority.invoke = self.invoke
        d.authority.ROUTES.update({
            "SendDtmf": (m.I + ".Call", ("s",)),
            "HoldAndAccept": (d.persim.VOICE, ()),
            "HangupAndAccept": (d.persim.VOICE, ()),
        })
        d.cs_action = d.cs_query = None
        d.cs_admit = lambda: True
        d.dtmf_on = False
        d._sec_head = lambda: 1
        d.require_local_audio = lambda: None
        d.ask_list = d.cs_action_expired = lambda *_: False
        d.command = self.manage
        d.dtmf_next = self.tones
        self.operation = None

    def tones(self):
        target, lane, method = self.operation
        d = self.d
        assert method == "SendDtmf" and d.dtmf_path == target
        assert 1 <= len(d.dtmf) <= 4096 and all(item in "0123456789*#ABCD" for item in d.dtmf)
        self.count[f"tones{lane + 1}"] += len(d.dtmf)
        self.count["transport"] += 1
        d.dtmf, d.dtmf_path = [], None

    def manage(self, frame):
        _, lane, method = self.operation
        code = {"HoldAndAccept": 4, "HangupAndAccept": 2}[method]
        assert frame == "raw 0c0703" + bytes([code, 255, 0]).hex() + "00" * 82
        self.count[f"{method}Sim{lane + 1}"] += 1
        self.count["transport"] += 1

    def invoke(self, bus, sender, args, invocation):
        # Validate the new wire profile at the last possible moment, then
        # delegate to the production binding check, guard and MM handler.
        d, m = self.d, self.m
        modem, generation, active, method, _ = args.unpack()
        lane = d.persim.lane_for(modem)
        values = args.get_child_value(4)
        assert values.n_children() == 1
        argument = values.get_child_value(0).get_variant()
        lines, children = d.authority.snapshot()
        expected = lane + 1, generation, False
        typed = argument.get_type_string()
        live = {path for path in d.calls if d.call_value(path) != d.TERMINATED}
        wanted = {active}
        if method == "SendDtmf":
            assert typed == "s" and argument.unpack() == argument.unpack().upper()
        else:
            assert method in ("HoldAndAccept", "HangupAndAccept") and typed == "o"
            waiting = argument.unpack()
            wanted.add(waiting)
            if self.plan == "waiting-replaced":
                self.step(waiting, "ended")
                self.incoming(lane, "waiting")
                live = set(d.call_live())
                self.count["replacement"] += 1
            if (waiting == active or children.get(waiting) != expected or waiting not in live
                    or d.call_value(waiting) != d.WAITING):
                raise m.PerSimRefused("WrongState", "waiting call changed")
            args = V("(otosav)", (modem, generation, modem, method, []))
        if (lines[modem][2] != generation or children.get(active) != expected or live != wanted
                or d.call_value(active) != d.ACTIVE):
            raise m.PerSimRefused("WrongState", "active call changed")
        if self.plan == "reject":
            raise m.PerSimRefused("InProgress", "synthetic queue busy")
        assert self.operation is None
        self.operation = active, lane, method
        try:
            self.original_invoke(bus, sender, args, Receipt(self, lane, invocation))
        finally:
            self.operation = None

    def incoming(self, lane, kind):
        if kind == "draft":
            path = self.d.call_add(2, NUMBER, lane=lane, gen=self.generation[lane])
            assert self.d.call_value(path) == 0
            self.d.announce(path)
            return path
        if kind not in ("waiting", "held", "extra"):
            return super().incoming(lane, kind)
        d = self.d
        path = d.call_add(1, NUMBER, lane=lane, gen=self.generation[lane])
        d.call_state(path, {"held": d.HELD, "waiting": d.WAITING, "extra": d.ACTIVE}[kind], 2)
        d.announce(path)
        return path

    def read_property(self, bus, sender, path, iface, name):
        value = super().read_property(bus, sender, path, iface, name)
        if path in self.d.calls:
            if self.plan == "multiparty" and name == "Multiparty":
                return V("b", True)
            if (self.plan == "outgoing-waiting" and name == "Direction"
                    and self.d.call_value(path) == self.d.WAITING):
                return V("i", 2)
        return value

    def action(self, method, args, invocation):
        if method == "Plan":
            choice, = args
            if choice in ("timeout", "reject", "invalid-ack", "replace-after", "waiting-replaced",
                          "dual-pending", "pending", "tone-only", "hold-only", "release-only",
                          "multiparty", "outgoing-waiting", "late-child", "denied", "unacknowledged"):
                self.plan = choice
                return invocation.return_value(None)
        return super().action(method, args, invocation)

    def snapshot(self):
        lines, children = super().snapshot()
        if self.plan == "late-child":
            children[self.m.ROOT + "/Call/unseen"] = (2, lines[self.m.MODEM2][2], False)
        if self.plan in ("pending", "dual-pending"):
            state = self.d.ACTIVE if self.plan == "pending" else self.d.WAITING
            for path, (slot, generation, _) in list(children.items()):
                if path in self.d.calls and self.d.call_value(path) == state:
                    children[path] = slot, generation, True
        return lines, children

    def call(self, bus, sender, path, iface, method, args, invocation):
        if iface == self.d.authority.NAME and method in ("VoiceOperations", "Invoke"):
            self.d.authority.authorize(bus, sender, True)
            message = invocation.get_message()
            assert message.get_destination() == self.bus.get_unique_name()
            assert message.get_flags() & Gio.DBusMessageFlags.NO_AUTO_START
            if method == "VoiceOperations":
                assert not args.unpack()
                self.reads[method] += 1
                if self.plan == "denied":
                    return invocation.return_dbus_error("org.freedesktop.DBus.Error.AccessDenied", "denied")
                mask = {"tone-only": 1, "hold-only": 2, "release-only": 4}.get(self.plan)
                output = ((1, mask),) if mask else self.output
                return invocation.return_value(V("(" + self.shape + ")", output))
        return super().call(bus, sender, path, iface, method, args, invocation)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--private-socket", type=Path, required=True)
    parser.add_argument("--profile", choices=PROFILES, required=True)
    options = parser.parse_args()
    provider = VoiceProvider(options.private_socket, reference(options), options.profile)
    print("READY", flush=True)
    GLib.MainLoop().run()
