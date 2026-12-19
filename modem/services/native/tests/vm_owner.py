"""Read-only opt-in rehearsal for a clean, offline RAM-only Debian ARM64 guest.

No startup, uid change, or connection is possible without the complete
guest guard. The fake MM has no hardware access or transport implementation.
"""
import hashlib
import json
import os
from pathlib import Path
import platform
import pwd
import stat
import subprocess
import sys
import time

LAB = Path("/lab/native")
SCRIPT = LAB / "vm_owner.py"
MM = "org.freedesktop.ModemManager1"
MROOT = "/org/freedesktop/ModemManager1"
AUTH = "org.a22x.ModemAuthority1"
MODEM = MM + ".Modem"
NET = MODEM + ".Modem3gpp"
VOICE = MODEM + ".Voice"
SIM = MM + ".Sim"
DBUS = "org.freedesktop.DBus"
DPATH = "/org/freedesktop/DBus"
PROPS = DBUS + ".Properties"
OM = DBUS + ".ObjectManager"
OF = "org.ofono"
MS = "a22x-modemd.service"
OS = "a22x-ofono-native.service"
SOC = "/run/dbus/system_bus_socket"
SEL = Path("/run/a22x-selected")
ELF = SEL / "libexec/a22x-ofono/a22x-ofono-owner"
PIDDIR = Path("/run/a22x-ofono-native")
STATE = Path("/var/lib/a22x-ofono-native")
UNITS = Path("/run/systemd/system")
COUNTER = Path("/run/lab-authority1")
ID = 23456
PROGRAM = "a745daa3d322149602fe816b00dacbd408f0fbc21fa727e15eeb709026c895dc"
TEMPLATE = "3a097584073ccfebb67717ffc1ff57776eb6750ded3858d4953a119bfcb792c3"
DESCRIPTOR = "6f31e0d8a0ee5d95fc6f4d2efa54321ee7bddc034fda8d3128ed06c97ad5ead9"


def digest(path):
    assert not path.is_symlink() and path.is_file()
    return hashlib.sha256(path.read_bytes()).hexdigest()


def guest():
    if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
        raise SystemExit("use isolated assertions and no bytecode")
    if len(sys.argv) != 2 or sys.argv[1] not in ("--run", "--provider", "--client"):
        raise SystemExit("synthetic guest only")
    assert platform.machine() == "aarch64"
    assert Path(__file__).resolve(strict=True) == SCRIPT
    assert Path("/lab/native-test-only").read_bytes() == b"Synthetic Authority1 guest\n"
    assert Path("/proc/device-tree/model").read_bytes().rstrip(b"\0") == b"linux,dummy-virt"
    assert Path("/proc/1/comm").read_text().strip() == "systemd"
    assert {x.name for x in Path("/sys/class/net").iterdir()} == {"lo"}
    assert not os.path.lexists("/run/a22x")
    assert os.getuid() == os.geteuid() == (ID if sys.argv[1] == "--client" else 0)
    assert os.getgid() == os.getegid() == os.getuid()
    assert pwd.getpwuid(ID).pw_name == "a22x-test" and pwd.getpwuid(ID).pw_gid == ID
    assert digest(LAB / ELF.name) == PROGRAM
    assert digest(LAB / (OS + ".in")) == TEMPLATE
    assert digest(LAB / (MM + ".service")) == DESCRIPTOR
    assert digest(Path("/usr/share/dbus-1/system-services") / (MM + ".service")) == DESCRIPTOR
    assert Path("/etc/systemd/system/ModemManager.service").readlink() == Path("/dev/null")
    assert Path(SOC).is_socket()
    if sys.argv[1] == "--run":
        for path in (SEL, PIDDIR, STATE, COUNTER, UNITS / MS, UNITS / OS):
            assert not os.path.lexists(path), path
        for base in ("/usr/lib/systemd/system", "/etc/systemd/system"):
            assert all(not os.path.lexists(Path(base) / name) for name in (MS, OS))


def connect():
    return Gio.DBusConnection.new_for_address_sync(
        "unix:path=" + SOC,
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
        None, None)


def call(bus, name, path, interface, method, signature="", *args):
    return bus.call_sync(name, path, interface, method, V("(" + signature + ")", args),
                         None, Gio.DBusCallFlags.NO_AUTO_START, 30000, None).unpack()


def dbus(bus, member, signature="", *args):
    result, = call(bus, DBUS, DPATH, DBUS, member, signature, *args)
    return result


def create(path, body, mode=0o644):
    with open(path, "xb", opener=lambda name, flags: os.open(name, flags, mode)) as out:
        out.write(body)
    assert stat.S_IMODE(path.stat().st_mode) == mode


def provider():
    bus = connect()
    assert not dbus(bus, "NameHasOwner", "s", MM)
    lines = {}
    objects = {}
    props = {}
    for number, slot, index in ((42, 1, 19), (17, 2, 7)):
        path = f"{MROOT}/Modem/{number}"
        card = f"{MROOT}/SIM/{index}"
        lines[path] = card, slot, 10 + slot, 71
        objects[path] = {MODEM: {
            "DeviceIdentifier": V("s", "a22x-modem" if slot == 1 else "a22x-slot2"),
            "Plugin": V("s", "a22x" if slot == 1 else "a22x-ipc1"),
            "State": V("i", 8), "PowerState": V("u", 3 if slot == 1 else 0),
            "Sim": V("o", card), "UnlockRequired": V("u", 1), "AccessTechnologies": V("u", 16384),
            "SignalQuality": V("(ub)", (81, slot == 1)), "CurrentCapabilities": V("u", 8)},
            NET: {"RegistrationState": V("u", 1 if slot == 1 else 5), "EnabledFacilityLocks": V("u", 0)}}
        props[card] = {(SIM, "Active"): V("b", True), (SIM, "EmergencyNumbers"): V("as", [])}
        props[path] = {(NET + ".Ussd", "State"): V("u", 1)}

    def serve(_connection, _sender, path, interface, method, values, invocation):
        message = invocation.get_message()
        if (message.get_destination() != bus.get_unique_name() or
                not message.get_flags() & Gio.DBusMessageFlags.NO_AUTO_START):
            with (COUNTER / "refused").open("ab") as out:
                out.write(b"!")
            return invocation.return_dbus_error(DBUS + ".Error.AccessDenied", "pinned reads only")
        if path == MROOT and interface == AUTH and method == "GetSnapshot":
            result = V("(ua{o(outu)}a{o(utb)})", (1, lines, {}))
        elif path == MROOT and interface == OM and method == "GetManagedObjects":
            result = V("(a{oa{sa{sv}}})", (objects,))
        elif interface == PROPS and method == "Get" and values.unpack() in props[path]:
            result = V("(v)", (props[path][values.unpack()],))
        elif path in lines and interface == VOICE and method == "ListCalls":
            result = V("(ao)", ([],))
        else:
            with (COUNTER / "refused").open("ab") as out:
                out.write(b"!")
            return invocation.return_dbus_error(DBUS + ".Error.AccessDenied", "no operations")
        with (COUNTER / "reads").open("ab") as out:
            out.write(b".")
        return invocation.return_value(result)

    def register(path, interface, methods):
        xml = f'<node><interface name="{interface}">'
        for member, inputs, outputs in methods:
            fields = "".join(f'<arg direction="in" type="{t}"/>' for t in inputs)
            fields += "".join(f'<arg direction="out" type="{t}"/>' for t in outputs)
            xml += f'<method name="{member}">{fields}</method>'
        info = Gio.DBusNodeInfo.new_for_xml(xml + "</interface></node>").interfaces[0]
        assert bus.register_object(path, info, serve, None, None)

    register(MROOT, OM, [("GetManagedObjects", (), ["a{oa{sa{sv}}}"])])
    register(MROOT, AUTH, [("GetSnapshot", (), ["u", "a{o(outu)}", "a{o(utb)}"]),
                           ("Invoke", ["o", "t", "o", "s", "av"], ["av"])])
    for path in props:
        register(path, PROPS, [("Get", ["s", "s"], ["v"])])
    for path in lines:
        register(path, VOICE, [("ListCalls", (), ["ao"])])
    assert dbus(bus, "RequestName", "su", MM, 4) == 1
    GLib.MainLoop().run()


def client():
    bus = connect()
    owner = dbus(bus, "GetNameOwner", "s", OF)
    assert dbus(bus, "GetConnectionUnixUser", "s", owner) == 0
    assert dbus(bus, "GetConnectionUnixUser", "s", bus.get_unique_name()) == ID
    rows, = call(bus, owner, "/", OF + ".Manager", "GetModems")
    assert len(rows) == 2
    for path, fields in rows:
        assert fields["Type"] == "hardware" and fields["Online"]
        assert set(fields["Interfaces"]) == {OF + "." + iface for iface in
            ("SimManager", "NetworkRegistration", "VoiceCallManager", "MessageManager", "SupplementaryServices")}
        sim, = call(bus, owner, path, OF + ".SimManager", "GetProperties")
        assert sim["Present"] and sim["PinRequired"] == "none"
        net, = call(bus, owner, path, OF + ".NetworkRegistration", "GetProperties")
        assert net["Technology"] == "lte"
        assert not call(bus, owner, path, OF + ".VoiceCallManager", "GetCalls")[0]
        assert not call(bus, owner, path, OF + ".MessageManager", "GetMessages")[0]
    assert dbus(bus, "GetNameOwner", "s", OF) == owner
    print("SLOTS=2")


def run():
    env = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C", "SYSTEMD_COLORS": "0"}
    os.umask(0o022)
    bus = connect()

    def control(action, unit=None):
        assert (unit in (MS, OS) and action in ("start", "stop")) or (unit is None and action == "daemon-reload")
        args = ["/usr/bin/systemctl", "--system", "--no-ask-password", action]
        if unit is not None:
            args.append(unit)
        subprocess.run(args, timeout=100, check=True, env=env)

    def prepare(action, rest, expected):
        status = subprocess.run([ELF, action, "--bus-socket", SOC, *rest], env=env, text=True,
                                stdout=subprocess.PIPE, timeout=90, check=True)
        assert status.stdout == expected + "\n"

    assert not any(dbus(bus, "NameHasOwner", "s", name) for name in (MM, OF))
    activation = dbus(bus, "ListActivatableNames")
    assert MM in activation and OF not in activation
    UNITS.mkdir(exist_ok=True)
    COUNTER.mkdir(mode=0o700)
    ELF.parent.mkdir(parents=True)
    for name in ("ofono.enabled", "ofono.native"):
        create(SEL / name, b"1\n")
    create(ELF, (LAB / ELF.name).read_bytes(), 0o755)
    assert digest(ELF) == PROGRAM
    create(UNITS / OS, (LAB / (OS + ".in")).read_bytes())
    assert digest(UNITS / OS) == TEMPLATE
    create(UNITS / MS, b"""[Unit]
Description=Offline read-only synthetic authority
After=dbus.service
Requisite=dbus.service

[Service]
Type=dbus
BusName=org.freedesktop.ModemManager1
ExecStart=/usr/bin/python3 -IB /lab/native/vm_owner.py --provider
Restart=no
NoNewPrivileges=yes
CapabilityBoundingSet=
PrivateDevices=yes
PrivateTmp=yes
ProtectSystem=strict
ReadWritePaths=/run/lab-authority1
RestrictAddressFamilies=AF_UNIX
""")
    print("GUEST_SETUP_OK", flush=True)
    control("daemon-reload")
    control("start", MS)
    peer = dbus(bus, "GetNameOwner", "s", MM)
    pid = dbus(bus, "GetConnectionUnixProcessID", "s", peer)
    assert dbus(bus, "GetConnectionUnixUser", "s", peer) == 0
    print("SYNTHETIC_MM_OK", flush=True)
    prepare("--prepare", ["--mm-owner", peer, "--mm-pid", str(pid), "--client-uid", str(ID)], "PREPARED")
    prepared = PIDDIR / "prepared.v1"
    active = STATE / "active.v1"
    assert prepared.read_text().startswith("2 ") and not active.exists()
    print("PREPARED_MASKED_OK", flush=True)
    control("start", OS)
    assert active.is_file() and not prepared.exists()
    adapter = dbus(bus, "GetNameOwner", "s", OF)
    assert dbus(bus, "GetConnectionUnixUser", "s", adapter) == 0
    print("SUPERVISED_OWNER_OK", flush=True)
    try:
        call(bus, adapter, "/", OF + ".Manager", "GetModems")
    except GLib.Error as error:
        assert Gio.DBusError.get_remote_error(error) == DBUS + ".Error.AccessDenied"
    else:
        raise AssertionError("an unselected client gained access")
    result = subprocess.run(["/usr/bin/python3", "-IB", SCRIPT, "--client"], user=ID, group=ID, extra_groups=[],
                            env=env, timeout=90, stdout=subprocess.PIPE, check=True, text=True)
    assert result.stdout == "SLOTS=2\n"
    print("CLIENT_OK", flush=True)
    assert dbus(bus, "GetNameOwner", "s", OF) == adapter
    control("stop", OS)
    assert not dbus(bus, "NameHasOwner", "s", OF) and active.is_file()
    prepare("--retire", ["--acknowledge-quiescent"], "RETIRED")
    assert not active.exists() and not prepared.exists()
    assert dbus(bus, "GetNameOwner", "s", MM) == peer
    assert dbus(bus, "GetConnectionUnixProcessID", "s", peer) == pid
    control("stop", MS)
    assert not dbus(bus, "NameHasOwner", "s", MM)
    assert not (COUNTER / "refused").exists()
    reads = (COUNTER / "reads").stat().st_size
    assert reads >= 20
    print("A22X_SERVICE_VM", json.dumps(dict(result="OFFLINE_PASS", program=PROGRAM, service=TEMPLATE,
          manager="guest systemd", transport="none", selected_uid=ID, unsolicited_root_denied=True,
          slots=2, invoke=0, pinned_reads=reads, physical="NOT_RUN", guard="retired"), sort_keys=True),
          flush=True)


if __name__ == "__main__":
    guest()
    from gi.repository import Gio, GLib
    V = GLib.Variant
    {"--run": run, "--provider": provider, "--client": client}[sys.argv[1]]()
