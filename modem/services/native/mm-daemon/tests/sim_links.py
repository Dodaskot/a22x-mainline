"""Verify the dynamic SIM paths on one private bus, without an I/O transport."""
import json

import dbus

from staged import (M1, M2, MM, MODEM, MROOT, OM, PROGRAM, S1, S2, SIM,
                    SYSROOT, card, pair, secondary, sha, snapshot)
from private_fixture import PROPS


def visible(f, modem, sim):
    assert f.get(modem, MODEM, "Sim") == sim
    # Both holders on each modem; the own one is the primary slot.
    own = (sim, "/") if modem == M1 else ("/", sim)
    assert tuple(f.get(modem, MODEM, "SimSlots")) == own
    assert f.get(modem, MODEM, "PrimarySimSlot") == (1 if modem == M1 else 2)
    props = f.mm(sim, PROPS, "GetAll", "s", SIM)
    assert props["Active"] and not props["SimIdentifier"] and not props["Imsi"]


def hidden(f, modem, sim):
    assert modem not in f.mm(MROOT, OM, "GetManagedObjects")
    try:
        f.mm(sim, PROPS, "GetAll", "s", SIM)
    except dbus.DBusException as error:
        assert error.get_dbus_name() == "org.freedesktop.DBus.Error.UnknownObject"
    else:
        raise AssertionError("withdrawn SIM was still exported")


def check(f, bus_owner, peer, fixed):
    lines, children = snapshot(f)
    assert not children and lines[peer] == fixed
    assert f.bus.get_name_owner(MM) == bus_owner
    visible(f, peer, fixed[0])
    return lines


def main():
    generations = []
    with pair() as (f, root):
        bus_owner = f.bus.get_name_owner(MM)
        for slot, modem, sim, peer in [(1, M1, S1, M2), (2, M2, S2, M1)]:
            old, _ = snapshot(f)
            fixed = old[peer]
            visible(f, modem, sim)
            generation = old[modem][2]

            def replace(step, status):
                if slot == 1:
                    card(root, event=2+step, status=status)
                else:
                    secondary(root, epoch=5+step, boundary=9+3*step, status=status)
                return check(f, bus_owner, peer, fixed)

            assert set(replace(1, "CARD_NOT_PRESENT")) == {peer}
            hidden(f, modem, sim)
            lock, expected = ("PUK_REQUIRED", 4) if slot == 1 else ("PIN_REQUIRED", 2)
            assert set(replace(2, lock)) == {peer}
            visible(f, modem, sim)
            assert f.get(modem, MODEM, "UnlockRequired") == expected
            seen = [int(generation)]
            for step in (3, 4):
                fresh = replace(step, "READY")
                current = fresh[modem]
                assert current[:2] == (sim, slot) and current[2] > seen[-1] and current[3] == 0
                seen.append(int(current[2]))
                visible(f, modem, sim)
                listing = f.cli("-m", modem, "-K")
                assert sum(sim == row.partition(":")[2].strip() for row in listing.splitlines()) >= 1
                assert check(f, bus_owner, peer, fixed) == fresh
            generations.append(seen)
        assert f.bus.get_name_owner(MM) == bus_owner
    print(json.dumps({"result": "OFFLINE_PASS", "physical": "NOT_RUN",
                      "program": sha(PROGRAM), "qemu": bool(SYSROOT),
                      "generations": generations, "mmcli": 4,
                      "withdrawn": 2, "locked": 2, "direct_replacements": 2,
                      "issuer_changes": 0}, sort_keys=True))


if __name__ == "__main__":
    main()
