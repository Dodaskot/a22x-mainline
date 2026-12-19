"""Check the real Rust MM process and a separately built Rust oFono owner."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile
import time
import xml.etree.ElementTree as ET

import dbus
from gi.repository import GLib

from staged import (PINS, EXT, FIRST, HERE, M1, M2, MROOT, MM, MODEM, OF, OM, PROGRAM, REG, RUN,
                    S1, S2, SIM, SIMPLE, SYSROOT, adapter, card, client, fixture, owner_cmd,
                    pair, prepare, refused, script_output, secondary, sha, snapshot, state,
                    wait, write)
from private_fixture import INTROSPECT, PROPS
from ofono_client import clients, ARCHIVE_SHA256


def signals(f):
    f.mm(MROOT, OM, "GetManagedObjects")
    context = GLib.MainContext.default()
    while context.pending():
        context.iteration(False)
    frames, f.signals = f.signals, []
    return [(p, i, m, sig) for p, i, m, sig, _ in frames]


def own(f, path, interface, method, expected, signature="", *args):
    try:
        f.mm(path, interface, method, signature, *args)
    except dbus.DBusException as error:
        assert error.get_dbus_name() == expected, error
    else:
        raise AssertionError("request should not be accepted")


def check(f, directory, mask):
    argv = owner_cmd(f, directory, "a22x-mm-check") + ["--observe"]
    data = json.loads(subprocess.check_output(argv, env=f.environment, timeout=9))
    assert data["result"] == "OBSERVED" and data["read_only"]
    assert data["slot_mask"] == mask and data["pending_children"] == 0
    assert data["ofono_present"] == f.bus.name_has_owner(OF)
    assert all(not data[key] for key in ("voice_mask", "sms_mask", "ussd_mask", "release_mask",
                                        "voice_work_mask", "sms_work_mask", "ussd_work_mask",
                                        "uncertain_mask", "activatable", "published"))


def views(f, binary):
    lines, objects = snapshot(f)
    assert lines == {M1: (S1, 1, 1, 0), M2: (S2, 2, 1, 0)} and not objects
    assert set(f.mm(MROOT, OM, "GetManagedObjects")) == {M1, M2}
    assert sorted(x.split()[0] for x in f.cli("-L").splitlines()) == [M1, M2]
    for slot, modem, sim, reg in [(1, M1, S1, 1), (2, M2, S2, 5)]:
        cli = dict(tuple(part.strip() for part in row.split(":", 1))
                   for row in f.cli("-m", modem, "-K").splitlines() if ":" in row)
        assert cli["modem.generic.state"] == "registered"
        assert cli["modem.generic.access-technologies.value[1]"] == "lte"
        assert cli["modem.3gpp.registration-state"] == ("home" if slot == 1 else "roaming")
        assert f.get(modem, MODEM, "Sim") == sim and f.get(sim, SIM, "Active")
        assert not f.get(sim, SIM, "Imsi") and not f.get(sim, SIM, "SimIdentifier")
        simple = f.mm(modem, SIMPLE, "GetStatus")
        assert type(simple["state"]) is dbus.UInt32 and simple["state"] == 8
        assert type(f.get(modem, MODEM, "State")) is dbus.Int32
        assert simple["m3gpp-registration-state"] == reg
        assert simple["access-technologies"] == 16384
        assert not f.mm(modem, MODEM, "ListBearers")
    assert subprocess.check_output([binary], env=f.environment, text=True, timeout=10).strip() == "MM_CLIENT_OK"
    root = ET.fromstring(f.mm(MROOT, INTROSPECT, "Introspect"))
    assert not any(i.attrib["name"].startswith(("org.a22x.Telephony", "org.a22x.Replay"))
                   for i in root.findall("interface"))
    ext, = root.findall(f"interface[@name='{EXT}']")
    assert {node.attrib["name"]: [(arg.attrib["type"], arg.attrib["direction"])
            for arg in node.findall("arg")] for node in ext.findall("method")} == {
        "GetSnapshot": [("u", "out"), ("a{o(outu)}", "out"), ("a{o(utb)}", "out")],
        "Invoke": [("o", "in"), ("t", "in"), ("o", "in"), ("s", "in"),
                   ("av", "in"), ("av", "out")]}
    own(f, MROOT, EXT, "Invoke", MM+".Error.Core.Unauthorized", "otosav", M1, 1, M1, "Cancel", [])
    own(f, MROOT, EXT, "GetSnapshot", "org.freedesktop.DBus.Error.InvalidArgs", "s", "")
    own(f, M1, MODEM, "Enable", MM+".Error.Core.Unsupported", "b", True)
    own(f, M1, PROPS, "Set", "org.freedesktop.DBus.Error.PropertyReadOnly", "ssv",
        MODEM, "State", dbus.Int32(8))


def lifecycle(f, root, owner, scripts):
    check(f, owner, 3)
    initial = f.bus.get_name_owner(MM)
    refused(f)
    assert f.bus.get_name_owner(MM) == initial
    with adapter(f, owner) as of:
        check(f, owner, 3)
        both = script_output(f)
        assert set(both) == {"A22x SIM 1", "A22x SIM 2"}
        listing = client(f, scripts, "list-modems")
        assert listing.count("Technology = lte") == 2
        assert "Status = registered" in listing and "Status = roaming" in listing
        assert "org.ofono.MessageManager" not in listing and "org.ofono.VoiceCallManager" not in listing
        signals(f)
        secondary(root, epoch=6, boundary=12, status="PIN_REQUIRED")
        check(f, owner, 1)
        assert f.get(M2, MODEM, "UnlockRequired") == 2 and f.get(M2, MODEM, "State") == 2
        wait(lambda: script_output(f).get("A22x SIM 2", "").endswith("_g0"))
        locked = client(f, scripts, "list-modems")
        assert "PinRequired = pin" in locked and locked.count("Technology = lte") == 1
        secondary(root, epoch=7, boundary=13, cs=-1, ps=-1)
        lines, _ = snapshot(f)
        assert lines[M1][2] == 1 and lines[M2][2] > 1
        assert f.get(M2, MODEM, "State") == 6 and f.get(M2, REG, "RegistrationState") == 4
        fresh = lines[M2][2]
        secondary(root, epoch=7, boundary=13, event=15)
        assert snapshot(f)[0][M2][2] == fresh
        wait(lambda: script_output(f).get("A22x SIM 2", "").endswith("_g"+str(fresh)))
        assert script_output(f)["A22x SIM 1"] == both["A22x SIM 1"]
        assert script_output(f)["A22x SIM 2"] != both["A22x SIM 2"]
        assert "Status = roaming" in client(f, scripts, "list-modems")
        # A conflicting registration is not permission to assume home.
        secondary(root, epoch=7, boundary=13, event=17, cs=2, ps=6)
        assert snapshot(f)[0][M2][2] == fresh
        assert f.get(M2, REG, "RegistrationState") == 4
        assert f.get(M2, MODEM, "AccessTechnologies") == 16384
        # A regressing event cannot be accepted, even after withdrawal.
        secondary(root)
        assert set(snapshot(f)[0]) == {M1}
        assert set(f.mm(MROOT, OM, "GetManagedObjects")) == {M1}
        wait(lambda: len(script_output(f)) == 1)
        assert set(snapshot(f)[0]) == {M1}
        secondary(root, epoch=8, boundary=19)
        last_secondary = snapshot(f)[0][M2]
        assert last_secondary[2] > fresh
        wait(lambda: script_output(f).get("A22x SIM 2", "").endswith("_g"+str(last_secondary[2])))
        stable = script_output(f)["A22x SIM 2"]
        card(root, status="CARD_NOT_PRESENT", event=3)
        assert set(snapshot(f)[0]) == {M2}
        wait(lambda: len(script_output(f)) == 1)
        card(root, status="PUK_REQUIRED", event=4)
        assert set(snapshot(f)[0]) == {M2}
        assert f.get(M1, MODEM, "UnlockRequired") == 4
        card(root, event=5)
        returned = int(snapshot(f)[0][M1][2])
        # Two reads straddling a PUK -> READY file replacement can
        # withdraw the witness once more. Compare the exact MM generation
        # and the oFono path rather than assuming a fixed visible counter.
        assert returned in (4, 5), returned
        observed = set()
        def returned_seen():
            suffix = str(script_output(f).get("A22x SIM 1", "")).rpartition("_g")[2]
            observed.add(int(suffix) if suffix.isdecimal() else -1)
            return suffix == str(returned)
        try:
            wait(returned_seen)
        except AssertionError as error:
            raise AssertionError(("SIM1 reappearance",returned,sorted(observed),
                    int(snapshot(f)[0][M1][2]),of.poll())) from error
        lines = snapshot(f)[0]
        assert int(lines[M1][2]) == returned and lines[M2] == last_secondary
        assert script_output(f)["A22x SIM 2"] == stable
        state(root, registration=4, domain=3, code=0)
        snapshot(f)
        assert f.get(M1, REG, "RegistrationState") == 4 and f.get(M1, MODEM, "AccessTechnologies") == 0
        state(root)
        check(f, owner, 3)
        assert f.bus.get_name_owner(MM) == initial and of.poll() is None
        frames = signals(f)
        assert (MROOT, EXT, "Changed", "") in frames
        assert (MROOT, OM, "InterfacesRemoved", "oas") in frames
        assert (MROOT, OM, "InterfacesAdded", "oa{sa{sv}}") in frames
        assert (M2, MODEM, "StateChanged", "iiu") in frames
        assert (M1, PROPS, "PropertiesChanged", "sa{sv}as") in frames
        # A full-run change with the same truncated milliseconds invalidates
        # the entire authority and retires the dependent owner.
        state(root, run=RUN+1)
        assert f.service.wait(timeout=5) == 73
        assert of.wait(timeout=5) != 0
        wait(lambda: not f.bus.name_has_owner(OF) and not f.bus.name_has_owner(MM))
    return dict(changes=sum(i == EXT and m == "Changed" for _, i, m, _ in frames),
                slots=2, epochs=1, primary_restored=returned, secondary_stable=True,
                physical="NOT_RUN", commands=0, owner_retired=True)


def boundaries():
    for name in (OF, MM):
        for active in (True, False):
            with fixture(start=False, activatable=None if active else name) as f:
                prepare(f)
                if active:
                    assert f.bus.request_name(name, dbus.bus.NAME_FLAG_DO_NOT_QUEUE) == 1
                refused(f)
    with fixture(start=False) as f:
        root = prepare(f)
        state(root, stop=1)
        refused(f)
        state(root)
        f.command[-1] = str(FIRST+1)
        refused(f)
        f.command[-1] = str(FIRST)
        write(root / "state", "d17q_v=1\n")
        refused(f)
    with pair() as (f, root):
        write(root / "sim-card-status", "SIM1 READY events=2 latest=READY\n")
        assert set(snapshot(f)[0]) == {M2}
        card(root)
        assert snapshot(f)[0][M1][2] > 1
        secondary(root, run=RUN+1)
        assert set(snapshot(f)[0]) == {M1}
        secondary(root)
        assert snapshot(f)[0][M2][2] > 1
        # Force the extra withdrawal between PUK and READY and check that
        # a mixed read cannot leave a previous generation in effect.
        fixed = snapshot(f)[0][M2]
        card(root, status="PUK_REQUIRED", event=3)
        assert set(snapshot(f)[0]) == {M2}
        assert f.get(M1, MODEM, "UnlockRequired") == 4
        write(root / "sim-card-status", "SIM1 READY events=4 latest=READY\n")
        assert set(snapshot(f)[0]) == {M2}
        assert set(f.mm(MROOT, OM, "GetManagedObjects")) == {M2}
        card(root, event=4)
        after = snapshot(f)[0]
        assert after[M2] == fixed and after[M1][2] in (6, 7)
        # Same public values after an interruption require new generations.
        old = snapshot(f)[0]
        write(root / "sim2_v2", "version=2\n")
        assert set(snapshot(f)[0]) == {M1}
        secondary(root)
        assert snapshot(f)[0][M2][2] > old[M2][2]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--owner-dir", type=Path, required=True)
    parser.add_argument("--ofono", type=Path, required=True)
    parser.add_argument("--owner-api", choices=["0.1.2", "0.1.5"], default="0.1.2")
    args = parser.parse_args()
    if args.owner_api == "0.1.5":
        from voice_owner import PIN
        PINS["a22x-ofono-owner"] = PIN
    scripts = clients(args.ofono)
    flags = subprocess.check_output(["pkg-config","--cflags","--libs","mm-glib"], text=True).split()
    version = subprocess.check_output(["pkg-config","--modversion","mm-glib"], text=True).strip()
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="a22x-mm-client-") as tmp, pair() as (f, root):
        binary = Path(tmp) / "client"
        subprocess.run(["gcc","-O2","-Wall","-Wextra","-Werror",HERE / "tests/client.c",
                         *flags,"-o",binary], check=True)
        views(f, binary)
        evidence = lifecycle(f, root, args.owner_dir, scripts)
        evidence["start_us"] = f.start_us
        evidence["owner"] = PINS["a22x-ofono-owner"][int(bool(SYSROOT))]
    boundaries()
    print(json.dumps(dict(result="OFFLINE_PASS", platform="arm64 QEMU-user" if SYSROOT else "x86_64",
                          elf=sha(PROGRAM), source="n084 synthetic", libmm_glib=version,
                          ofono=ARCHIVE_SHA256, **evidence), sort_keys=True))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    main()
