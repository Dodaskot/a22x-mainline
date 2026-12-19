"""Observe real MM expiry and a late acknowledgement on the isolated A fixture."""
import time

from ofono_owner import AUTHORITY, ERR, NUMBER, bridge, names, owner_args, refused, take, wait
from ofono_bridge import sent_events
from owner_combined import SYNTHETIC, main, publish
from private_fixture import MM, MROOT, MSG, OF, SMS


def exercise(f, program, _checker, profile=None):
    peer = str(f.bus.get_name_owner(MM))
    args = owner_args(f, program)
    def flags():
        return f.call(peer, MROOT, AUTHORITY, "GetSnapshot")[1][f.paths[1]][3]
    def blocked(radio):
        refused(f, ERR + "NotAvailable", radio, "MessageManager", "SendMessage",
                "ss", NUMBER, "synthetic")
        assert f.counters() == [[0, 1], [0, 1], [0, 0]]
    with publish(f, args, profile, uncertain=True):
        radio = names(f)[2]
        f.mm(MROOT, SYNTHETIC, "Behavior", "s", "timeout")
        take(f)
        start = time.monotonic()
        path = f.of(radio, "MessageManager", "SendMessage", "ss", NUMBER, "synthetic")
        wait(lambda: f.counters()[0][1] == 1)
        assert flags() & 16
        draft, = f.mm(f.paths[1], MSG, "List")
        assert f.get(draft, SMS, "State") == 4
        refused(f, ERR + "InProgress", radio, "MessageManager", "SendMessage",
                "ss", NUMBER, "synthetic")
        # No mock clock and no repeated control action. The service uses
        # its own CLOCK_BOOTTIME deadline.
        time.sleep(29)
        wait(lambda: not f.of(radio, "MessageManager", "GetMessages"))
        elapsed = time.monotonic() - start
        assert 30 <= elapsed < 35
        sent_events(f, radio, path, "failed")
        assert f.get(draft, SMS, "State") == 0 and flags() & 48 == 32
        blocked(radio)
        f.mm(MROOT, SYNTHETIC, "Late", "u", 1)
        assert f.get(draft, SMS, "State") == 0
        assert f.get(draft, SMS, "DeliveryState") == 0x100
        assert flags() & 48 == 32
        assert not take(f)
    wait(lambda: not f.bus.name_has_owner(OF))
    if profile is None:
        with bridge(f, args):
            assert names(f)[2] == radio and not f.of(radio, "MessageManager", "GetMessages")
            blocked(radio)
    else:
        assert profile.active.exists() and profile.denied == 4
        assert f.counters() == [[0, 1], [0, 1], [0, 0]]
    return dict(expiry_s=round(elapsed, 4), late_accepted=False, accepted_commands=1,
                restart_submissions=0, uncertain=True)


if __name__ == "__main__":
    main(exercise)
