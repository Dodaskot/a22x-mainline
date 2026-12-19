"""Synthetic edge cases for comparing two real oFono adapters.

No provider constructor, transport, user subscription or activation service.
The only parent accepted by the adapters is this test's pinned private owner.
"""
import argparse
from pathlib import Path

from gi.repository import Gio, GLib

from authority_provider import AuthorityProvider, arguments, reference
from bridge_provider import NUMBER, V
from d18_provider import address


class ComparisonProvider(AuthorityProvider):
    """Use the same normal handlers for both clients, on a fresh MM owner."""

    def __init__(self, path, source, additional=False):
        address(path)
        # Ordinary MM requests for the legacy process and the same MM
        # operations through the typed Authority1 surface for Rust.
        super().__init__(path, source, legacy=True)
        self.allowed[self.d.persim.VOICE].add("HangupAll")
        self.m.PROPS[self.m.MODEM][self.m.MM_3GPP]["OperatorCode"] = V("s", "00101")
        self.d.sim2.objects[self.m.MODEM2][self.m.MM_3GPP].update(
            OperatorCode=V("s", "001010"), RegistrationState=V("u", 5))
        self.additional = additional
        if additional:
            for card in (self.m.SIM, self.m.SIM2):
                info = self.m.info(self.m.MM_SIM, self.m.XML[self.m.MM_SIM])
                assert self.bus.register_object(card, info, self.call, None, None)
        self.rx = None
        self.allowed[self.m.I + ".Call"].add("SendDtmf")
        self.d.cs_action = self.d.dtmf_on = None
        self.d.dtmf_next = self.tone

    def tone(self):
        # The real send_dtmf method validates the active call before this
        # counter replaces the tone output. The sink never records digits.
        lane = self.d.persim.lane_of(self.d.dtmf_path)
        assert self.d.dtmf == ["1", "A"]
        self.count["tone" + str(lane + 1)] += 1
        self.d.dtmf, self.d.dtmf_path = [], None

    def dispatch(self, bus, sender, path, iface, method, args, invocation):
        if self.plan == "missing-ack" and method == "Send":
            self.count["missing-ack"] += 1
            self.plan = ""
            return invocation.return_dbus_error("org.freedesktop.DBus.Error.NoReply", "synthetic")
        return super().dispatch(bus, sender, path, iface, method, args, invocation)

    def call(self, bus, sender, path, iface, method, args, invocation):
        if self.additional and (iface == self.m.MM_SIM or (
                iface == self.d.persim.VOICE and method in ("HoldAndAccept", "HangupAndAccept"))):
            # Capability probe only. No SIM handlers or call-management
            # code paths are attached, only a typed acknowledgement sink.
            name = "org.freedesktop.DBus"
            owner = bus.call_sync(name, "/org/freedesktop/DBus", name, "GetNameOwner",
                                  V("(s)", ("org.ofono",)), GLib.VariantType.new("(s)"),
                                  Gio.DBusCallFlags.NO_AUTO_START, 1000, None)
            assert owner.unpack() == (sender,)
            if iface == self.m.MM_SIM:
                shape = {"SendPin": ("synthetic",), "SendPuk": ("synthetic", "synthetic"),
                         "ChangePin": ("synthetic", "synthetic"), "EnablePin": ("synthetic", True)}
                assert args.unpack() == shape[method] or (
                    method == "EnablePin" and args.unpack() == ("synthetic", False))
                slot = (self.m.SIM, self.m.SIM2).index(path) + 1
                if method == "EnablePin" and not args.unpack()[1]:
                    method = "DisablePin"
            else:
                assert not args.unpack()
                slot = (self.m.MODEM, self.m.MODEM2).index(path) + 1
            self.count["fixture" + method + str(slot)] += 1
            return invocation.return_value(None)
        if self.plan == "withdraw-mm" and method == "GetManagedObjects":
            self.plan = ""
            name = "org.freedesktop.DBus"
            result = bus.call_sync(name, "/org/freedesktop/DBus", name, "ReleaseName",
                                   V("(s)", (self.m.I,)), GLib.VariantType.new("(u)"),
                                   Gio.DBusCallFlags.NO_AUTO_START, 1000, None)
            assert result.unpack() == (1,)
        return super().call(bus, sender, path, iface, method, args, invocation)

    def incoming(self, lane, kind):
        if kind in ("sms", "call", "receiving"):
            return super().incoming(lane, kind)
        if kind not in ("flash", "binary", "report", "dated", "empty", "damaged"):
            raise ValueError("unexpected test SMS")
        m, d = self.m, self.d
        props = dict(m.SMS_PROPS, Number=V("s", NUMBER), State=V("u", 3),
                     Text=V("s", "" if kind in ("empty", "binary") else "synthetic"),
                     Timestamp=V("s", "broken" if kind == "damaged" else "2025-02-01T04:05:06+02:30"),
                     PduType=V("u", 3 if kind == "report" else 1))
        if kind == "flash":
            props["Class"] = V("i", 0)
        if kind == "binary":
            props["Data"] = V("ay", [1])
        path = d.add("Sms", props)
        d.sms[path] = {}
        d.persim.own(path, lane, self.generation[lane])
        d.sms_list()
        d.persim.message_signal(path, "Added", V("(ob)", (path, True)))
        return path

    def step(self, path, kind):
        d = self.d
        if kind == "deleted" and path in d.sms:
            d.persim.message_signal(path, "Deleted", V("(o)", (path,)))
        elif kind == "deleted" and path in d.calls:
            p = d.persim.lane_of(path)
            self.emit((self.m.MODEM, self.m.MODEM2)[p], d.persim.VOICE,
                      "CallDeleted", V("(o)", (path,)))
        else:
            super().step(path, kind)

    def action(self, method, args, inv):
        m, d = self.m, self.d
        if method == "Plan" and args[0] in ("missing-ack", "withdraw-mm"):
            self.plan = args[0]
            return inv.return_value(None)
        if method == "Plan" and args[0] == "radio-update":
            for path, iface, key, value in (
                    (m.MODEM, m.MM_3GPP, "OperatorName", V("s", "Synthetic network")),
                    (m.SIM, m.MM_SIM, "EmergencyNumbers", V("as", ["000", "112"]))):
                m.PROPS[path][iface][key] = value
                self.emit(path, m.DBUS_PROPS, "PropertiesChanged",
                          V("(sa{sv}as)", (iface, {key: value}, [])))
            return inv.return_value(None)
        if method == "Plan" and args[0] in ("remove2", "return2"):
            if args[0] == "remove2":
                old, d.sim2.objects = d.sim2.objects, {}
                self.emit(m.ROOT, m.DBUS_OM, "InterfacesRemoved",
                          V("(oas)", (m.MODEM2, list(old[m.MODEM2]))))
                self.rx = old
                d.authority.refresh()
            else:
                self.generation[1] += 10
                d.sms_centres[1] = self.generation[1]
                d.sim2.objects = d.persim.overlay(self.generation[1], self.rx)
                d.authority.refresh()
                self.emit(m.ROOT, m.DBUS_OM, "InterfacesAdded",
                          V("(oa{sa{sv}})", (m.MODEM2, d.sim2.objects[m.MODEM2])))
            return inv.return_value(None)
        return super().action(method, args, inv)


if __name__ == "__main__":
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("--private-socket", type=Path, required=True)
    parser.add_argument("--additional", action="store_true")
    opt = parser.parse_args()
    provider = ComparisonProvider(opt.private_socket, reference(opt), opt.additional)
    print("READY", flush=True)
    GLib.MainLoop().run()
