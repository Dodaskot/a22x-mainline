"""Private test owner. Execute the pinned D18 classes with synthetic witnesses."""
import argparse
from collections import Counter
import os
from pathlib import Path
import sys
from types import SimpleNamespace


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--fixtures", type=Path, required=True)
    parser.add_argument("--socket", type=Path, required=True)
    parser.add_argument("--reference", required=True)
    options = parser.parse_args()
    root = options.root.resolve(strict=True)
    sys.path.insert(0, str(options.fixtures / "packaging/a22x/native/tests"))
    from authority_provider import AuthorityProvider, reference
    from d18_provider import address
    from differential import frame
    from gi.repository import GLib

    if not __debug__ or not all(os.environ.get(key) == address(options.socket)
                                for key in ("DBUS_SYSTEM_BUS_ADDRESS", "DBUS_SESSION_BUS_ADDRESS")):
        raise RuntimeError("an isolated private fixture is required")
    if options.reference not in (
        "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9",
        "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9",
    ):
        raise RuntimeError("unqualified Python reference")
    source = reference(SimpleNamespace(tree=root, commit=None, daemon_sha256=options.reference))

    def guard(event, args):
        if event == "open" and isinstance(args[0], (str, bytes)):
            path = os.fsdecode(args[0])
            if path.startswith(("/sys/", "/etc/a22x", "/run/a22x", "/var/lib/a22x", "/dev/")):
                raise RuntimeError("test owner cannot open device or runtime data")
        if event in {"subprocess.Popen", "os.system", "os.exec", "os.posix_spawn"}:
            raise RuntimeError("test owner cannot spawn an external handler")

    sys.addaudithook(guard)
    filename = str(root / "packaging/a22x/modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py")
    counts = Counter()

    def trace(call, event, _):
        if event == "call" and call.f_code.co_filename == filename:
            code = call.f_code
            if "<" not in code.co_qualname:
                counts[f"{code.co_qualname}@{code.co_firstlineno}"] += 1

    class PythonOwner(AuthorityProvider):
        def __init__(self):
            super().__init__(options.socket, source, False)
            m, d = self.m, self.d
            # The existing private provider stubs card_now and exported.
            # Remove both overrides so that PerSim itself validates the
            # sample, current line object and complete synthetic status.
            del d.persim.card_now, d.persim.exported
            self.primary_event = 2
            self.primary_row = "SIM1 READY events=2 latest=INIT_COMPLETE query=READY\n"
            self.secondary_epoch = 5
            self.secondary_boundary = 9
            self.observation = None
            d.sim_prev = "READY"
            d.sim1_gen = 0
            d.sim2.line = None
            m._read_text = self.synthetic_read
            m.slot2_sample_now = lambda: self.observation
            m.PROPS[m.MODEM][m.MM_MODEM].update(UnlockRequired=GLib.Variant("u", 1))
            self.secondary("READY", initial=True)
            self.generations()
            assert d.persim.exported() and all(self.generation)

        def dispatch(self, bus, sender, path, iface, method, args, invocation):
            if iface == self.d.authority.NAME:
                # The stock provider's counter assumes any occupied guard
                # implies a forwarded inner operation. A synthetic nested
                # envelope must still enter the original owner's request
                # method, including its full authorization and guard checks.
                return self.original_call(bus, sender, path, iface, method, args, invocation)
            return super().dispatch(bus, sender, path, iface, method, args, invocation)

        def synthetic_read(self, path):
            if path == self.m.SIM_STATUS:
                return self.primary_row
            raise OSError("no synthetic value")

        def generations(self):
            self.generation = [self.d.persim.token(i) for i in range(2)]
            self.d.sms_centres = dict(enumerate(self.generation))

        def primary(self, status):
            m, d = self.m, self.d
            if d.sim_prev == "READY" and status != "READY":
                d.sim1_gen += 1
            d.sim_prev = status
            self.primary_event += 1
            self.primary_row = f"SIM1 {status} events={self.primary_event} latest={status}\n"
            unlock = {"PIN_REQUIRED": 2, "PUK_REQUIRED": 4}.get(status, 1)
            m.PROPS[m.MODEM][m.MM_MODEM]["UnlockRequired"] = GLib.Variant("u", unlock)
            self.generations()

        def secondary(self, status, initial=False, cs=6):
            m, d = self.m, self.d
            if not initial:
                # The production line withdraws its authority before it is
                # replaced, even if the new card has identical public fields.
                d.authority.withdraw(1)
                self.secondary_epoch += 1
                self.secondary_boundary += 8
            if status == "ABSENT":
                d.sim2.line = None
                d.sim2.objects = {}
                self.observation = None
            else:
                boundary = self.secondary_boundary
                active = status == "READY"
                event = dict(status=status, run_ns=41333789012, epoch=self.secondary_epoch,
                             boundary=boundary, card_event=boundary, cs=cs if active else -1,
                             ps=6 if active else -1, cs_act=33 if active and cs >= 0 else -1,
                             ps_act=33 if active else -1,
                             cs_event=boundary + 1 if active and cs >= 0 else 0,
                             ps_event=boundary + 2 if active else 0,
                             events=boundary + 2 if active else boundary)
                self.observation = ev = m.slot2_v2(frame(**event).decode("ascii"))
                assert ev is not None
                d.sim2.candidate = m.LocalSlot2.witness(ev)
                d.sim2.objects = m.slot2_objects(ev.sample)
                line = SimpleNamespace(services=d.persim, bus=self.bus, objects=d.sim2.objects)
                d.sim2.line = line
                d.persim.overlay(line, d.sim2.objects)
            self.generations()

        def fresh_card(self, lane):
            if lane:
                self.secondary("READY")
            else:
                self.primary("READY")
            self.d.authority.refresh()

        def action(self, method, args, inv):
            m, d = self.m, self.d
            if method == "Reads":
                return inv.return_value(GLib.Variant("(a{su})", (dict(counts),)))
            if method == "Plan":
                choice, = args
                if choice.startswith("first-"):
                    self.primary(choice.removeprefix("first-"))
                elif choice.startswith("second-"):
                    status = choice.removeprefix("second-")
                    self.secondary("READY" if status == "PACKET" else status, cs=-1 if status == "PACKET" else 6)
                elif choice == "repeat-row":
                    self.primary_row *= 2
                elif choice == "guard-active":
                    d.persim.guard = (0, self.generation[0])
                elif choice == "guard-idle":
                    d.persim.guard = None
                elif choice == "blocked":
                    d.blocked = True
                elif choice == "unblocked":
                    d.blocked = False
                elif choice == "legacy-send":
                    d.persim.legacy_send = True
                elif choice == "legacy-off":
                    d.persim.legacy_send = False
                elif choice == "status-inactive":
                    m.PROPS[m.SIM][m.MM_SIM]["Active"] = GLib.Variant("b", False)
                elif choice == "status-active":
                    m.PROPS[m.SIM][m.MM_SIM]["Active"] = GLib.Variant("b", True)
                elif choice == "sms-uncertain":
                    d.sms_uncertain.add(1)
                else:
                    return super().action(method, args, inv)
                return inv.return_value(None)
            return super().action(method, args, inv)

    sys.setprofile(trace)
    owner = PythonOwner()
    assert owner.bus.get_unique_name()
    print("READY", flush=True)
    GLib.MainLoop().run()


if __name__ == "__main__":
    main()
