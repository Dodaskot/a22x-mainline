#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""One-shot BOOT selector. No calls, radio operations or service restarts."""
from dataclasses import dataclass
import argparse
import ctypes
import fcntl
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import payload as p

BOOT = "run/a22x"
PACKAGE = "usr/lib/a22x"
SELECTED = "run/a22x-selected"
SELECTION_LOCK = "run/a22x-selector.lock"
PREFERENCE = "etc/a22x/runtime.json"
DEFAULT = BOOT + "/standalone.json"
PLATFORM = BOOT + "/platform.json"
SYSUSERS = BOOT + "/share/sysusers.d/a22x-modem.conf"
GROUP = "lib/a22x-modem/kernel-16609"
GUARD = "libexec/a22x-device-check.sh"
BINDING = "lib/a22x-modem/device-binding"
KERNEL_SET = GROUP + "/kernel-set.json"
DAEMON_UNIT = "a22x-modemd.service"
MM_UNIT = "run/systemd/system/" + DAEMON_UNIT
MM_UNIT_SHA256 = "2c94f76cb85b6cff01702f6c805af5ec6ddaad7abe0f98077d4c10be56c92abf"
MM_DROPIN_SHA256 = "67c3caa5aea512e2a4454089f30097f8484a3fb30dd67303e8b44e9b21ced35c"
MM_STATE = "var/lib/a22x-mm-native"
MM_MARKER = "mm.native"
INBOX_MARKER = "mm.inbox.native"
DATA_MARKER = "mm.data.native"
INBOX_MM_SHA256 = "d3d2455471d3ced1e677c16ad5eab07d7a1a8fae8fb7a6d0243026d70e8c13ac"
STORE_UNIT = "a22x-sms-store.service"
STORE_PATH = "run/systemd/system/" + STORE_UNIT
STORE_SHA256 = "a19d8edfe85d8ccacf35133cb1e2db8e1e4a73a4c03c6f8cc44bc557d48687fe"
WRITER_PATH = BOOT + "/libexec/a22x-sms-writer"
WRITER_SHA256 = "d5edb52c83ad27ca546744f95c875a03f30a655a9eb48d69e48f39bdd7fae9b4"
MM_DISPATCH = BOOT + "/libexec/mm_dispatch.py"
MM_DISPATCH_SHA256 = "b335fb4bacd9ace46e7f9b9660881f5d2ec2f5f9ad261ec1e9aa4daef12b24cc"
MM_GENERATION = BOOT + "/libexec/a22x-mm-generation.py"
# A supplies a separately reviewed generation reader. No implicit default.
MM_GENERATION_SHA256 = "2f21737f4b241e344e87b00b92ddc456241b1ee9c22744c9c02404a502f94ad9"
MM = "org.freedesktop.ModemManager1"
OFONO = "org.ofono"
NATIVE_UNIT = "a22x-ofono-native.service"
NATIVE_UNITS = {
    NATIVE_UNIT: "a7e3f9d1ed89380321acb77e8384a6acbf090a567cd88f0fa39db82633bb5641",
    "a22x-ofono.service": "e199151cde5b165ad60373f748ba09c658646483031a2e53f6551acd5aa29764",
}
NATIVE_READY = BOOT + "/libexec/a22x-ofono-ready.py"
NATIVE_READY_SHA256 = "34d85c232d8f8ccca7b31f1c306b6d1e1882699bdf9ae42fb3d01de71c5d913c"
NATIVE_LOCKS = ("run/a22x-ofono-native/prepared.v1", "var/lib/a22x-ofono-native/active.v1")
STORE_LOCKS = ("var/lib/a22x-sms/confirming.v1", "var/lib/a22x-sms/archive-pending.v1")
KICK_UNIT = "run/systemd/system/a22x-sim2-kick.service"
KICK_UNIT_SHA256 = "bfd986121e54726ab7d965c5151e7e30bf7dd54341a7b490ca41720b4b539075"
PROVIDERS = {MM: "ModemManager.service", OFONO: "ofono.service"}
MM_ALIAS = "dbus-org.freedesktop.ModemManager1.service"
DEBIAN_MM = "6f31e0d8a0ee5d95fc6f4d2efa54321ee7bddc034fda8d3128ed06c97ad5ead9"
ACTIVATION_DIRS = ("etc/dbus-1/system-services", "run/dbus-1/system-services",
                   "usr/local/share/dbus-1/system-services", "usr/share/dbus-1/system-services",
                   "lib/dbus-1/system-services")
UNIT_DIRS = ("etc/systemd/system.control", "run/systemd/system.control",
             "run/systemd/transient", "run/systemd/generator.early",
             "etc/systemd/system", "etc/systemd/system.attached",
             "run/systemd/system", "run/systemd/system.attached", "run/systemd/generator",
             "usr/local/lib/systemd/system", "usr/lib/systemd/system", "run/systemd/generator.late")
COMPATIBLE = "7.2.0-a22x-camid-r1-e4bt"
BUILD = "#16609 SMP PREEMPT Mon Dec 14 06:57:37 UTC 2026"
PRIMARY = "45f81bc59cb2c68ff4673203bed0ab201ab924ea93203af91ee4d1f686023588"
RESERVE = "9cb2d079fc99156a35ef70830c3277fba6715b1d256abd229b7edbe946f14857"
CHECK = "81f5a32055bfd5335e36203e5d04867107db8a960a5fa12e394d612dec73d9bc"
UNITS = ("a22x-modem.service", "a22x-modemd.service", "a22x-sim.service", "a22x-sms-store.service",
         "a22x-ims-net.service", "a22x-sim2-kick.service", "a22x-sim2-kick.timer",
         "a22x-ofono.service", "a22x-select.service", "a22x-provision.service", "a22x-uapi.service", "a22x-binding.service")
COMPANION_UNITS = ("a22x-conn.service", "a22x-sram.service", "a22x-usbnet.service",
                   "a22x-wmt-launcher.service", "a22x-charger-mode.service",
                   "a22x-deep-sleep.service", "t2-powerd.service")
CHECKED_UNITS = UNITS + COMPANION_UNITS
CONDITION = "00-a22x-boot-layout.conf"
CONDITIONAL = COMPANION_UNITS + ("a22x-modem.service", "a22x-modemd.service", "a22x-ofono.service")
MODULE_NOTE = (bytes.fromhex("040000001400000003000000474e5500")
               + bytes.fromhex("2f9c066513575b529d0591b3afcf9a7d8a8ec04a"))
MODULE_PATH = "sys/module/a22x_ccci_runtime_probe"
ATTEMPTS = "var/lib/a22x-modem/attempts"


@dataclass(frozen=True)
class Choice:
    source: str
    enable_ofono: bool
    pin: str | None = None
    fallback: bool = False
    ofono_native_sha256: str | None = None
    mm_native_sha256: str | None = None
    mm_inbox_native: bool = False
    mm_data_native: bool = False


def preference(raw):
    obj = p.decode(raw)
    fields = {"mode", "source", "ofono"}
    manager = obj.get("mm_native_sha256")
    if "mm_native_sha256" in obj:
        p.need(p.sha(manager) and obj.get("ofono") is False and "ofono_native_sha256" not in obj
               and obj.get("fallback", "refuse") == "refuse", "invalid-native-mm-choice")
        fields.add("mm_native_sha256")
    inbox = "mm_inbox_native" in obj
    if inbox:
        p.need(obj["mm_inbox_native"] is True and manager is not None, "invalid-inbox-choice")
        fields.add("mm_inbox_native")
    data = "mm_data_native" in obj
    if data:
        p.need(obj["mm_data_native"] is True and inbox, "invalid-data-choice")
        fields.add("mm_data_native")
    p.need(obj.get("mode") == "standalone", "standalone-not-selected")
    p.need(type(obj.get("ofono")) is bool, "invalid-ofono-choice")
    native = obj.get("ofono_native_sha256")
    if "ofono_native_sha256" in obj:
        p.need(p.sha(native) and obj["ofono"] and obj.get("fallback", "refuse") == "refuse",
               "invalid-native-ofono-choice")
        fields.add("ofono_native_sha256")
    if obj.get("source") == "boot":
        p.need(obj.keys() == fields, "invalid-boot-choice")
        return Choice("boot", obj["ofono"], ofono_native_sha256=native,
                      mm_native_sha256=manager, mm_inbox_native=inbox, mm_data_native=data)
    p.need(obj.keys() == fields | {"manifest_sha256", "fallback"}
           and obj["source"] == "package" and p.sha(obj["manifest_sha256"])
           and obj["fallback"] in ("boot", "refuse"), "invalid-package-choice")
    return Choice("package", obj["ofono"], obj["manifest_sha256"], obj["fallback"] == "boot",
                  native, manager, inbox, data)


def choice(root, owner):
    # A bad local preference, including a symlink, must not activate a default.
    path = root / PREFERENCE
    try:
        path.lstat()
        key = PREFERENCE
    except FileNotFoundError:
        key = DEFAULT
    return preference(p.read(root, key, owner=owner, limit=1024))


def check_module(root):
    """The qualified launcher can use its reserve after a previous attempt.
    Never attribute n084 semantics or launch its clients on an older module.
    """
    path = root / MODULE_PATH
    before = path.stat()
    p.need((path / "initstate").read_bytes() == b"live\n", "module-not-live")
    p.need((path / "notes/.note.gnu.build-id").read_bytes() == MODULE_NOTE, "wrong-loaded-module")
    p.need((path / "initstate").read_bytes() == b"live\n"
           and os.path.samestat(path.stat(), before), "module-changed")


def check_counter(root, owner):
    count = p.read(root, ATTEMPTS, owner=owner, limit=2).removesuffix(b"\n")
    p.need(count in (b"0", b"1", b"2"), "attempt-limit-or-unknown")


def unit_mask(root, unit, owner):
    """Return the effective mask's exact path, or an empty string for absence."""
    for folder in UNIT_DIRS:
        path = root / folder / unit
        if not os.path.lexists(path):
            continue
        st = path.lstat()
        p.need(stat.S_ISLNK(st.st_mode) and st.st_uid == owner and st.st_nlink == 1
               and os.readlink(path) == "/dev/null", "stock-unit-" + unit)
        for parent in path.parents:
            p.metadata(parent.lstat(), owner, True)
            if parent == root:
                break
        return "/" + folder + "/" + unit
    return ""


def systemd_activation(root, name, unit, *, owner=0):
    """Only allow the vetted Debian descriptor, never infer activation from comments."""
    files = [d + "/" + name + ".service" for d in ACTIVATION_DIRS
             if os.path.lexists(root / d / (name + ".service"))]
    if not files:
        return None
    reason = "stock-activation-" + unit
    p.need(name == MM and unit == PROVIDERS[MM] and
           files == ["usr/share/dbus-1/system-services/" + MM + ".service"], reason)
    raw = p.read(root, files[0], owner=owner, limit=8192)
    p.need(p.digest(raw) == DEBIAN_MM, reason)
    active = [line for line in raw.decode("ascii").splitlines() if line and not line.startswith("#")]
    p.need(active == ["[D-BUS Service]", "Name=" + name, "Exec=/usr/sbin/ModemManager",
                      "User=root", "SystemdService=" + MM_ALIAS], reason)
    return MM_ALIAS


def stock_files(root, name, *, owner=0):
    unit = PROVIDERS[name]
    masks = {unit: unit_mask(root, unit, owner)}
    if name == MM:
        masks[MM_ALIAS] = unit_mask(root, MM_ALIAS, owner)
    activation = systemd_activation(root, name, unit, owner=owner)
    if activation:
        p.need(masks[unit] and activation in masks, "stock-activation-" + unit)
    return activation, masks


def ensure_group(root, owner):
    import grp
    try:
        grp.getgrnam("a22x-phone")
    except KeyError:
        # The distro sysusers.service may be skipped on an already booted
        # system. Invoke only this BOOT's fixed group declaration.
        p.need(root == Path("/") and owner == 0
               and p.read(root, SYSUSERS, owner=owner, limit=128) == b"g a22x-phone -\n",
               "unqualified-group")
        subprocess.run(["/usr/bin/systemd-sysusers", "/" + SYSUSERS], timeout=15, check=True,
                       stdin=subprocess.DEVNULL, capture_output=True)
        grp.getgrnam("a22x-phone")


def prepare(root, owner, options, *, group=None):
    """Before the bus starts, provision missing policy on a standalone root.
    Never rewrite host policy, preferences, group membership or attempt counts.
    """
    check_counter(root, owner)
    for service in (MM, OFONO) if options.enable_ofono else (MM,):
        stock_files(root, service, owner=owner)
    changes = []
    folder = root / "etc/dbus-1/system.d"
    for name in ("a22x-modemd.conf", "a22x-ofono.conf") if options.enable_ofono else ("a22x-modemd.conf",):
        raw = p.read(root, f"{BOOT}/share/dbus-1/system.d/{name}", owner=owner, limit=8192)
        paths = [base / name for base in (folder, root / "usr/share/dbus-1/system.d")]
        installed = [q for q in paths if os.path.lexists(q)]
        if installed:
            p.need(len(installed) == 1 and p.read(root, str(installed[0].relative_to(root)),
                                                  owner=owner, limit=8192) == raw, "different-bus-policy")
        else:
            changes.append((folder / name, raw))
    if group:
        group(root, owner)
    for d in (root / "etc", root / "etc/dbus-1", folder):
        if not os.path.lexists(d):
            d.mkdir()
            d.chmod(0o755)
        p.metadata(d.lstat(), owner, True)
    for path, raw in changes:
        # A partial policy must never become visible, even across a crash.
        with tempfile.TemporaryDirectory(dir=folder) as temp:
            file = Path(temp) / "policy"
            with file.open("xb") as f:
                f.write(raw)
                f.flush()
                os.fchmod(f.fileno(), 0o644)
                os.fsync(f.fileno())
            os.link(file, path)
            file.unlink()
        fd = os.open(folder, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def check_provider(name, load, active, owned, activatable, systemd_activation):
    # A disabled service can still be started via D-Bus. A pre-existing mask
    # only covers a matching systemd activation, never a direct Exec provider.
    p.need(not owned, "occupied-" + name)
    p.need(active == "inactive" and load in ("masked", "not-found"), "competing-" + name)
    p.need(not activatable or (load == "masked" and systemd_activation), "activatable-" + name)


def unit_records(names, *fields):
    # One manager transaction can include the entire BOOT layout. Bound
    # its total duration instead of applying the single-unit budget to all.
    budget = min(30, 5 + 2 * (len(names) - 1))
    result = subprocess.run(
        ["/usr/bin/systemctl", "show", "--no-pager", *["--property=" + key for key in fields], *names],
        stdin=subprocess.DEVNULL, capture_output=True, timeout=budget, check=False)
    rows = result.stdout.decode("utf-8").rstrip("\n").split("\n\n")
    p.need(result.returncode == 0 and len(rows) == len(names), "unknown-unit-" + names[0])
    for row in rows:
        lines = row.splitlines()
        values = dict(line.split("=", 1) for line in lines if "=" in line)
        p.need(len(lines) == len(fields) and values.keys() == set(fields), "incomplete-unit")
        yield tuple(values[k] for k in fields)


def unit_fields(name, *fields):
    return next(unit_records((name,), *fields))


def stock_units(root, name, *, owner=0):
    activation, masks = stock_files(root, name, owner=owner)
    for unit, fragment in masks.items():
        actual = unit_fields(unit, "LoadState", "ActiveState", "FragmentPath", "DropInPaths")
        expected = ("masked" if fragment else "not-found", "inactive", fragment, "")
        p.need(actual == expected, "competing-" + unit)
    return activation, "masked" if masks[PROVIDERS[name]] else "not-found"


def system_bus_activation(root, daemon_pid, manager_pid, *, owner=0):
    """Prove that the bus answering these calls hands system activation to PID 1."""
    reason = "unverified-system-bus"
    p.need(type(daemon_pid) is int and daemon_pid > 1 and manager_pid == 1, reason)
    fields = ("LoadState", "ActiveState", "MainPID", "Type", "FragmentPath", "DropInPaths")
    expected = ("loaded", "active", str(daemon_pid), "notify",
                "/usr/lib/systemd/system/dbus.service", "")
    p.need(unit_fields("dbus.service", *fields) == expected, reason)
    binary = root / "usr/bin/dbus-daemon"
    proc = root / "proc" / str(daemon_pid)
    before = proc.stat()
    trusted = binary.lstat()
    p.metadata(trusted, owner, False)
    p.need(bool(trusted.st_mode & 0o111) and os.path.samestat((proc / "exe").stat(), trusted), reason)
    with (proc / "cmdline").open("rb") as f:
        args = f.read(1025)
    p.need(0 < len(args) <= 1024 and args.endswith(b"\0"), reason)
    program, *flags = args[:-1].split(b"\0")
    required = {b"--system", b"--address=systemd:", b"--systemd-activation"}
    allowed = required | {b"--nofork", b"--nopidfile", b"--syslog-only"}
    p.need(program == b"/usr/bin/dbus-daemon" and required <= set(flags) <= allowed
           and len(flags) == len(set(flags)), reason)
    p.need(os.path.samestat(proc.stat(), before)
           and unit_fields("dbus.service", *fields) == expected, reason)


def check_names(options):
    from gi.repository import Gio, GLib
    bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)

    def call(method, args, reply):
        return bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                             method, args, GLib.VariantType.new(reply),
                             Gio.DBusCallFlags.NO_AUTO_START, 3000, None).unpack()[0]

    names = call("ListActivatableNames", None, "(as)")
    for name in (MM, OFONO) if options.enable_ofono else (MM,):
        owned = call("NameHasOwner", GLib.Variant("(s)", (name,)), "(b)")
        p.need(not owned, "occupied-" + name)
        activation, load = stock_units(Path("/"), name)
        p.need(bool(activation) == (name in names), "unexpected-activation-" + name)
        if activation:
            def pid_of(service):
                return call("GetConnectionUnixProcessID", GLib.Variant("(s)", (service,)), "(u)")
            system_bus_activation(Path("/"), pid_of("org.freedesktop.DBus"),
                                  pid_of("org.freedesktop.systemd1"))
        check_provider(name, load, "inactive", owned, name in names, bool(activation))


def expected_dropins(name):
    base = "/run/systemd/system/" + name + ".d/"
    paths = [base + CONDITION] if name in CONDITIONAL else []
    if name in ("a22x-modem.service", "a22x-conn.service"):
        paths.append(base + "90-e4bt-selection.conf")
    return " ".join(paths)


def native_idle(root, owner):
    """Do not change owners while a handover or an uncertain result is recorded."""
    absent_records(root, owner, NATIVE_LOCKS, "ofono-transition-pending")


def absent_records(root, owner, records, reason):
    for path in records:
        parent = root
        try:
            for name in Path(path).parent.parts:
                parent /= name
                p.metadata(parent.lstat(), owner, True)
            (root / path).lstat()
        except FileNotFoundError:
            continue
        raise p.Refused(reason)


def mm_idle(root, owner):
    """Block both providers on any unreviewed outcome. Never read or remove a journal."""
    absent_records(root, owner, STORE_LOCKS, "store-transition-pending")
    for name in (MM_STATE, MM_STATE + "/inbox.v1"):
        check_journal(root, owner, name)


def check_journal(root, owner, name):
    at = root
    for part in name.split("/"):
        at /= part
        try:
            st = at.lstat()
        except FileNotFoundError:
            return
        p.metadata(st, owner, True)
    p.need(stat.S_IMODE(st.st_mode) == 0o700, "mm-state-mode")
    fd = os.open(at, os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY | os.O_CLOEXEC)
    try:
        p.need(os.path.samestat(st, os.fstat(fd)), "mm-state-changed")
        entries = os.listdir(fd)
        p.need(not entries if name != MM_STATE else not any(key.startswith("pending.") for key in entries),
               "mm-transition-pending")
        end = at.lstat()
        p.need(os.path.samestat(st, end) and st.st_ctime_ns == end.st_ctime_ns, "mm-state-changed")
    finally:
        os.close(fd)


def mm_layout(root, owner, *, inbox=None):
    """Validate the unit pair before accepting either side of an inbox handover."""
    def checked(path, mode=0o644, limit=4096):
        raw = p.read(root, path, owner=owner, limit=limit)
        p.need(stat.S_IMODE((root / path).lstat().st_mode) == mode, "wrong-mm-unit")
        return p.digest(raw)
    pin = checked(MM_UNIT)
    current = pin == INBOX_MM_SHA256
    p.need((current or pin == MM_UNIT_SHA256) and (inbox is None or inbox is current)
           and checked(MM_UNIT + ".d/" + CONDITION) == MM_DROPIN_SHA256, "wrong-mm-unit")
    if current:
        p.need(checked(STORE_PATH) == STORE_SHA256
               and checked(WRITER_PATH, 0o755, 1 << 20) == WRITER_SHA256, "wrong-store-unit")
    return current


def store_inactive():
    # A previously queued job waiting for this selector is expected at boot.
    # Never wait for its completion here.
    status = unit_fields(STORE_UNIT, "Id", "LoadState", "ActiveState", "SubState",
                         "FragmentPath", "DropInPaths", "MainPID", "ControlPID")
    p.need(status == (STORE_UNIT, "loaded", "inactive", "dead",
                      "/" + STORE_PATH, "", "0", "0"), "store-already-active")


def store_condition(job, result, conditions):
    expected = ("ConditionPathExists", False, True, "/" + SELECTED + "/" + INBOX_MARKER, -1)
    p.need(job == (0, "/") and result is False and conditions == [expected], "store-not-skipped")


def store_skipped():
    """Only before MM exec. Query PID 1, never start or mask a provider."""
    from gi.repository import Gio, GLib
    bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
    def call(target, path, interface, method, signature, args, reply):
        return bus.call_sync(target, path, interface, method, GLib.Variant(signature, args),
                             GLib.VariantType.new(reply), Gio.DBusCallFlags.NO_AUTO_START,
                             5000, None).unpack()[0]
    systemd = "org.freedesktop.systemd1"
    daemon, base = "org.freedesktop.DBus", "/org/freedesktop/DBus"
    peer = call(daemon, base, daemon, "GetNameOwner", "(s)", (systemd,), "(s)")
    p.need(peer.startswith(":") and call(daemon, base, daemon, "GetConnectionUnixProcessID",
                                         "(s)", (peer,), "(u)") == 1, "wrong-systemd-owner")
    unit = call(peer, "/org/freedesktop/systemd1", systemd + ".Manager", "GetUnit",
                "(s)", (STORE_UNIT,), "(o)")
    def prop(name):
        return call(peer, unit, "org.freedesktop.DBus.Properties", "Get", "(ss)",
                    (systemd + ".Unit", name), "(v)")
    store_condition(prop("Job"), prop("ConditionResult"), prop("Conditions"))
    store_inactive()


def mm_generation_source(root, owner):
    p.need(p.sha(MM_GENERATION_SHA256), "mm-generation-unavailable")
    raw = p.read(root, MM_GENERATION, owner=owner, limit=65536)
    p.need(p.digest(raw) == MM_GENERATION_SHA256
           and stat.S_IMODE((root / MM_GENERATION).lstat().st_mode) == 0o644, "wrong-mm-generation")
    return raw


def mm_dispatch_source(root, owner):
    raw = p.read(root, MM_DISPATCH, owner=owner, limit=32768)
    p.need(p.digest(raw) == MM_DISPATCH_SHA256, "wrong-mm-dispatch")
    return raw


def mm_dispatch(root, owner):
    """Load only the verified helper bytes, without import caches or a second file read."""
    import types
    dispatch = types.ModuleType("mm_dispatch")
    code = compile(mm_dispatch_source(root, owner), "/" + MM_DISPATCH, "exec", dont_inherit=True)
    exec(code, dispatch.__dict__)
    return dispatch


def mm_ready(root, owner, *, inbox=False):
    mm_layout(root, owner, inbox=inbox)
    mm_dispatch_source(root, owner)
    mm_generation_source(root, owner)


def mm_receipt(source, version, manifest, component, *, inbox=False, data=False):
    p.need(type(data) is bool and type(inbox) is bool and (not data or inbox), "invalid-data-choice")
    p.need(source in ("boot", "package") and p.valid_version(version) and p.sha(manifest)
           and p.sha(component), "wrong-mm-selection")
    return {
        "schema": p.MM_RECEIPT, "state": "selected", "source": source, "reason": source + "-selected",
        "version": version, "uapi": p.ABI, "state_schema": p.STATE, "ofono": False,
        "origin": "/" + (BOOT if source == "boot" else PACKAGE), "root": "/" + SELECTED,
        "entry": "/" + SELECTED + "/" + p.MM_BINARY, "manifest_sha256": manifest,
        "userspace_schema": p.SCHEMA_V2, "mm_component": p.MM_SCHEMA, "mm_native_sha256": component,
        **({"mm_data_native": True} if data else {}),
        **({"mm_inbox_native": True} if inbox else {}),
    }


def mm_selection(folder, owner, status, raw):
    """Distinguish a validated opt-in from an ordinary Python selection."""
    if status.get("schema") == "a22x-selection-v1":
        p.need(status.get("entry") == "/" + SELECTED + "/" + p.ENTRY
               and "mm_native_sha256" not in status and "mm_component" not in status
               and "mm_inbox_native" not in status and not os.path.lexists(folder / INBOX_MARKER)
               and "mm_data_native" not in status and not os.path.lexists(folder / DATA_MARKER)
               and not os.path.lexists(folder / MM_MARKER)
               and not os.path.lexists(folder / Path(p.MM_BINARY).parent), "wrong-mm-selection")
        return False
    pin = status.get("mm_native_sha256")
    inbox = status.get("mm_inbox_native") is True
    data = status.get("mm_data_native") is True
    expected = mm_receipt(status.get("source"), status.get("version"),
                          status.get("manifest_sha256"), pin, inbox=inbox, data=data)
    p.need(raw == p.canonical(expected), "wrong-mm-selection")
    p.need(p.read(folder, MM_MARKER, owner=owner, limit=2) == b"1\n"
           and stat.S_IMODE((folder / MM_MARKER).lstat().st_mode) == 0o644, "mm-native-marker")
    for enabled, marker, reason in ((inbox, INBOX_MARKER, "mm-inbox-marker"),
                                     (data, DATA_MARKER, "mm-data-marker")):
        if enabled:
            p.need(p.read(folder, marker, owner=owner, limit=2) == b"1\n"
                   and stat.S_IMODE((folder / marker).lstat().st_mode) == 0o644, reason)
        else:
            p.need(not os.path.lexists(folder / marker), reason)
    p.native_mm(folder, pin, owner=owner, inbox=inbox, data=data)
    return True


def native_layout(root, owner):
    """Only an explicitly provisioned BOOT may advertise the new opt-in."""
    location = "run/systemd/system/"
    try:
        (root / (location + NATIVE_UNIT)).lstat()
    except FileNotFoundError:
        return False
    for unit, expected in NATIVE_UNITS.items():
        raw = p.read(root, location + unit, owner=owner, limit=4096)
        p.need(p.digest(raw) == expected, "wrong-ofono-unit")
    p.need(p.digest(p.read(root, NATIVE_READY, owner=owner, limit=8192)) == NATIVE_READY_SHA256,
           "wrong-ofono-ready")
    return True


def kick_layout(root, owner):
    p.need(p.digest(p.read(root, KICK_UNIT, owner=owner, limit=4096)) == KICK_UNIT_SHA256,
           "wrong-sim2-unit")


def selected_schema(receipt, manifest):
    schema = manifest.get("schema")
    p.inventory(schema)
    if schema == p.SCHEMA_V2:
        p.need(receipt.get("userspace_schema") == schema, "snapshot-schema")
    else:
        p.need("userspace_schema" not in receipt, "snapshot-schema")
    return schema


def sim2_command(root, owner):
    """Choose one verified helper from the immutable selection, never from /usr/lib."""
    kick_layout(root, owner)
    def read(path, limit):
        return p.read(root, SELECTED + "/" + path, owner=owner, limit=limit)

    raw = read("selection.json", 2048)
    lock = p.read(root, SELECTION_LOCK, owner=owner, private=True, limit=64)
    p.need(lock == p.digest(raw).encode("ascii"), "selection-receipt")
    receipt = p.decode(raw)
    mm_selection(root / SELECTED, owner, receipt, raw)
    p.need(receipt.get("state") == "selected"
           and receipt.get("root") == "/" + SELECTED and receipt.get("uapi") == p.ABI
           and receipt.get("state_schema") == p.STATE and receipt.get("source") in ("boot", "package"),
           "wrong-selection")
    raw = read(p.MANIFEST, 32768)
    p.need(p.digest(raw) == receipt.get("manifest_sha256"), "snapshot-integrity")
    manifest = p.decode(raw)
    schema = selected_schema(receipt, manifest)
    p.need(p.valid_version(manifest.get("version")) and manifest["version"] == receipt.get("version")
           and manifest.get("requires") == p.requirements(schema)
           and set(manifest["files"]) == set(p.inventory(schema)), "snapshot-inventory")
    native = schema == p.SCHEMA_V2
    name = p.KICK if native else p.KICK + ".py"
    other = p.KICK + ".py" if native else p.KICK
    path = SELECTED + "/" + name
    program = read(name, p.MAX_FILE)
    p.need(not os.path.lexists(root / SELECTED / other)
           and p.record(program) == manifest["files"][name]
           and stat.S_IMODE((root / path).lstat().st_mode) == p.mode(name), "wrong-sim2-helper")
    if native:
        p.check_arm64(program, "wrong-userspace-elf")
        return ["/" + path]
    return ["/usr/bin/python3", "-IB", "/" + path]


def check_v2_dependencies(root):
    p.validate_libc(os.confstr("CS_GNU_LIBC_VERSION"))
    for tool in p.V2_COMMANDS:
        p.need(os.access(root / "usr/bin" / tool, os.X_OK), "missing-command-" + tool)
    for library in p.V2_LIBRARIES:
        try:
            ctypes.CDLL(library)
        except OSError:
            raise p.Refused("missing-library-" + library) from None


def check_layout(*, native=False):
    checked = CHECKED_UNITS + ((NATIVE_UNIT,) if native else ())
    pending = set(checked)
    for name, load, fragment, drops in unit_records(
            checked, "Id", "LoadState", "FragmentPath", "DropInPaths"):
        p.need(name in pending, "unknown-unit")
        pending.remove(name)
        p.need(load == "loaded" and fragment == "/run/systemd/system/" + name, "shadowed-" + name)
        p.need(drops == expected_dropins(name), "overridden-" + name)
    p.need(not pending, "missing-unit")


def validate_host(root):
    p.need(os.uname().machine == p.REQUIRES["arch"] and sys.version_info >= (3, 12)
           and hasattr(os, "unshare") and hasattr(os, "CLONE_NEWNET"), "wrong-host-abi")
    for tool in p.REQUIRES["commands"]:
        found = (os.access(root / "usr/bin" / tool, os.X_OK)
                 if tool in {"pw-record", "pw-dump", "amixer"} else shutil.which(tool))
        p.need(found, "missing-command-" + tool)
    for lib in p.REQUIRES["libraries"]:
        try:
            ctypes.CDLL(lib)
        except OSError:
            raise p.Refused("missing-library-" + lib) from None
    for service in p.REQUIRES["services"]:
        p.need(unit_fields(service, "LoadState") == ("loaded",), "missing-service-" + service)
    for service in p.REQUIRES["user_services"]:
        p.need((root / "usr/lib/systemd/user" / service).is_file(), "missing-user-service-" + service)
    for f in ("serviceproviders.xml", "apns-conf.xml"):
        p.need((root / "usr/share/mobile-broadband-provider-info" / f).is_file(), "missing-" + f)
    check_layout()


def platform(root, owner, kernel):
    """Check BOOT against the actual kernel. The #16609 launcher independently
    checks kernel notes, modules, group digest and companion hashes before use.
    Only immutable BOOT components are permitted to supply private inputs.
    """
    raw = p.read(root, PLATFORM, owner=owner, limit=4096, private=True)
    obj = p.decode(raw)
    p.need(obj.keys() == {"schema", "release", "build", "uapi", "manifest_sha256", "local"}
           and obj["schema"] == "a22x-bound-platform-v1" and obj["uapi"] == p.ABI
           and kernel == (obj["release"], obj["build"]) == (COMPATIBLE, BUILD)
           and p.sha(obj["manifest_sha256"]), "unsupported-platform")
    local = obj["local"]
    p.need(type(local) is dict and local.keys() == {GUARD, BINDING, KERNEL_SET, *p.MEDIA}
           and local[GUARD] == CHECK, "wrong-local-inventory")
    files = {}
    for name, pin in local.items():
        b = p.read(root, f"{BOOT}/{name}", owner=owner, limit=256 << 10,
                   private=name != GUARD)
        p.need(p.digest(b) == pin, "local-integrity")
        files[name] = b
    group = p.decode(files[KERNEL_SET])
    hashes = group.get("sha256")
    p.need((group.get("release"), group.get("version")) == kernel and type(hashes) is dict
           and hashes.get("runtime.ko") == PRIMARY and hashes.get("runtime-good.ko") == RESERVE,
           "wrong-module-group")
    for name in p.MEDIA:
        media = p.decode(files[name])
        for key in ("call_info", "codec", "codec_nb", "dtmf", "media_end", "media_reset",
                    "media_tail", "rtcp", "rtcp_mt"):
            p.need(type(media.get(key)) is str and media[key], "missing-ims-profile")
        for key in ("data_profiles_v1", "mno_by_plmn", "ussi_by_plmn", "voice_by_plmn"):
            p.need(type(media.get(key)) is dict, "missing-ims-table")
    return obj["manifest_sha256"], {name: files[name] for name in p.MEDIA}


def choose(root, owner, boot_pin, options):
    # Refuse a broken fallback before attempting to select an alternative.
    trusted_root(root, BOOT, owner)
    fallback = p.verify(root / BOOT, boot_pin, owner=owner)
    if options.source == "boot":
        return "boot", "boot-selected", fallback
    try:
        trusted_root(root, PACKAGE, owner)
        package = p.verify(root / PACKAGE, options.pin, owner=owner)
    except p.Refused as error:
        if not options.fallback:
            raise
        return "boot", "package-refused-" + str(error), fallback
    return "package", "package-selected", package


def trusted_root(root, rel, owner):
    """Reject a relocated provider, including a symlinked parent."""
    at = root
    try:
        for component in rel.split("/"):
            at /= component
            p.metadata(at.lstat(), owner, True)
    except OSError:
        raise p.Refused("missing-provider") from None


def target(name):
    # Match the successful proto5 bind layout: local notification, SMS, MMS
    # and voice helpers resolve relative to the daemon's actual __file__.
    return p.ENTRY if name == p.DAEMON else name


def snapshot(root, owner, boot_pin, media, options, *, check_v2=None, check_store=None):
    """Atomically publish a complete snapshot once. No update touches /var or /etc."""
    run = root / "run"
    p.metadata(run.lstat(), owner, True)
    p.need(set(media) == set(p.MEDIA), "incomplete-media")
    mm_idle(root, owner)
    p.need(type(options.mm_data_native) is bool and (not options.mm_data_native or options.mm_inbox_native),
           "invalid-data-choice")
    if options.mm_inbox_native:
        p.need(options.mm_native_sha256 and callable(check_store), "inbox-needs-store-check")
        check_store()
    fd = os.open(root / SELECTION_LOCK, os.O_CREAT | os.O_RDWR | os.O_CLOEXEC |
                 os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
    with os.fdopen(fd, "r+b", buffering=0) as lock:
        p.metadata(os.fstat(lock.fileno()), owner, False)
        p.need(stat.S_IMODE(os.fstat(lock.fileno()).st_mode) == 0o600, "lock-mode")
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise p.Refused("selection-busy") from None
        active = root / SELECTED
        p.need(not os.path.lexists(active), "already-selected")
        source, reason, image = choose(root, owner, boot_pin, options)
        if image.schema == p.SCHEMA_V2:
            kick_layout(root, owner)
            if check_v2 is not None:
                check_v2(root)
        has_native = native_layout(root, owner)
        component = {}
        if options.ofono_native_sha256 is not None:
            p.need(has_native and options.enable_ofono and not options.fallback
                   and source == options.source, "native-ofono-unavailable")
            component = p.native_ofono(root / (BOOT if source == "boot" else PACKAGE),
                                       options.ofono_native_sha256, owner=owner)
        decision = {
            "schema": "a22x-selection-v1", "state": "selected", "source": source, "reason": reason,
            "version": image.version, "uapi": p.ABI, "state_schema": p.STATE,
            "ofono": options.enable_ofono, "origin": "/" + (BOOT if source == "boot" else PACKAGE),
            "root": "/" + SELECTED, "entry": "/" + SELECTED + "/" + p.ENTRY,
            "manifest_sha256": p.digest(image.manifest),
        }
        if image.schema == p.SCHEMA_V2:
            decision["userspace_schema"] = image.schema
        if has_native:
            decision["ofono_component"] = p.NATIVE_SCHEMA
        if component:
            decision["ofono_native_sha256"] = options.ofono_native_sha256
        manager = options.mm_native_sha256
        if manager is not None:
            p.need(image.schema == p.SCHEMA_V2 and not options.enable_ofono and not component
                   and not options.fallback and source == options.source, "native-mm-unavailable")
            native_idle(root, owner)
            mm_ready(root, owner, inbox=options.mm_inbox_native)
            component = p.native_mm(root / (BOOT if source == "boot" else PACKAGE),
                                    manager, owner=owner, inbox=options.mm_inbox_native,
                                    data=options.mm_data_native)
            decision = mm_receipt(source, image.version, p.digest(image.manifest), manager,
                                  inbox=options.mm_inbox_native, data=options.mm_data_native)
        temp = Path(tempfile.mkdtemp(dir=run, prefix=".a22x-stage-"))
        try:
            for name, blob in {**image.files, **media, **component}.items():
                dest = temp / target(name)
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(blob)
                dest.chmod(0o600 if name in media else p.mode(name))
            (temp / p.MANIFEST).write_bytes(image.manifest)
            if options.enable_ofono:
                (temp / "ofono.enabled").write_bytes(b"1\n")
                (temp / "ofono.enabled").chmod(0o644)
            if component:
                marker = MM_MARKER if manager is not None else "ofono.native"
                (temp / marker).write_bytes(b"1\n")
                (temp / marker).chmod(0o644)
            for enabled, marker in ((options.mm_inbox_native, INBOX_MARKER),
                                    (options.mm_data_native, DATA_MARKER)):
                if enabled:
                    (temp / marker).write_bytes(b"1\n")
                    (temp / marker).chmod(0o644)
            receipt = p.canonical(decision)
            (temp / "selection.json").write_bytes(receipt)
            # The HFP bridge drops privileges before exec. Allow directory
            # traversal for that executable, never grant access to the profiles.
            for path in temp.rglob("*"):
                if path.is_dir():
                    path.chmod(0o755)
            for name in ("selection.json", p.MANIFEST):
                (temp / name).chmod(0o644)
            temp.chmod(0o755)
            # Save the receipt digest outside the published tree. A later
            # preference or package update applies to the next boot only.
            lock.truncate(0)
            p.need(lock.write(p.digest(receipt).encode("ascii")) == 64, "receipt-lock")
            verify_snapshot(temp, owner, media, boot_pin=boot_pin)
            mm_idle(root, owner)
            if options.mm_inbox_native:
                check_store()
            temp.rename(active)
        except BaseException:
            shutil.rmtree(temp)
            raise
        return decision


def verify_snapshot(folder, owner, media, *, boot_pin=None):
    receipt = p.read(folder, "selection.json", owner=owner, limit=2048)
    pin = p.read(folder.parent, Path(SELECTION_LOCK).name, owner=owner, private=True, limit=64)
    p.need(p.digest(receipt).encode("ascii") == pin, "selection-receipt")
    status = p.decode(receipt)
    raw = p.read(folder, p.MANIFEST, owner=owner, limit=32768)
    p.need(status.get("manifest_sha256") == p.digest(raw), "snapshot-integrity")
    if boot_pin and status["source"] == "boot":
        p.need(p.digest(raw) == boot_pin, "snapshot-boot-pin")
    manifest = p.decode(raw)
    schema = selected_schema(status, manifest)
    files = p.inventory(schema)
    p.need(set(manifest["files"]) == set(files) and manifest["requires"] == p.requirements(schema)
           and manifest["version"] == status["version"],
           "snapshot-inventory")
    inventory = {target(name) for name in files} | {*p.MEDIA, p.MANIFEST, "selection.json"}
    if mm_selection(folder, owner, status, receipt):
        p.need(schema == p.SCHEMA_V2, "native-mm-unavailable")
        inventory.update((*p.MM_FILES, MM_MARKER))
        if status.get("mm_inbox_native") is True:
            inventory.add(INBOX_MARKER)
        if status.get("mm_data_native") is True:
            inventory.add(DATA_MARKER)
    if status["ofono"]:
        inventory.add("ofono.enabled")
        p.need(p.read(folder, "ofono.enabled", owner=owner, limit=2) == b"1\n", "ofono-marker")
    if "ofono_native_sha256" in status:
        p.need(status["ofono"] is True and status.get("ofono_component") == p.NATIVE_SCHEMA,
               "native-ofono-unavailable")
        p.native_ofono(folder, status["ofono_native_sha256"], owner=owner)
        inventory.update((*p.NATIVE_FILES, "ofono.native"))
        p.need(p.read(folder, "ofono.native", owner=owner, limit=2) == b"1\n"
               and stat.S_IMODE((folder / "ofono.native").lstat().st_mode) == 0o644,
               "ofono-native-marker")
    found = {str(f.relative_to(folder)) for f in folder.rglob("*")
             if not stat.S_ISDIR(f.lstat().st_mode)}
    p.need(inventory == found, "snapshot-extra")
    for name in files:
        b = p.read(folder, target(name), owner=owner)
        if schema == p.SCHEMA_V2 and name in p.ELF_V2:
            p.check_arm64(b, "wrong-userspace-elf")
        p.need(p.record(b) == manifest["files"][name]
               and stat.S_IMODE((folder / target(name)).lstat().st_mode) == p.mode(name),
               "snapshot-mismatch")
    for name in p.MEDIA:
        p.need(p.read(folder, name, owner=owner, private=True) == media[name], "snapshot-profile")
    return status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["prepare", "select", "check-module", "status",
                                             "sim2-kick", "mm-exec"])
    args = parser.parse_args()
    root = Path("/")
    if args.command == "mm-exec":
        try:
            p.need(os.geteuid() == 0 and sys.flags.isolated and sys.flags.dont_write_bytecode,
                   "wrong-root")
            mm_dispatch(root, 0).start(sys.modules[__name__], root, 0)
        except Exception as exc:
            reason = str(exc) if isinstance(exc, p.Refused) else "unavailable"
            print("a22x MM refused: " + reason, file=sys.stderr)
        raise SystemExit(73)
    if args.command == "sim2-kick":
        p.need(os.geteuid() == 0 and root.joinpath("run").is_mount()
               and os.environ.get("A22X_RUNTIME") == "/" + SELECTED, "wrong-root")
        argv = sim2_command(root, 0)
        os.execv(argv[0], argv)
        return
    kernel = os.uname()
    boot_pin, media = platform(root, 0, (kernel.release, kernel.version))
    if args.command == "check-module":
        check_module(root)
        verify_snapshot(root / SELECTED, 0, media, boot_pin=boot_pin)
        return
    if args.command == "status":
        report = verify_snapshot(root / SELECTED, 0, media, boot_pin=boot_pin)
        try:
            check_module(root)
        except (OSError, p.Refused):
            report["n084_loaded"] = False
        else:
            report["n084_loaded"] = True
        # Separate selection from what is actually running, even on failure.
        pid, state = unit_fields(DAEMON_UNIT, "MainPID", "ActiveState")
        match = False
        if pid.isdigit() and int(pid) > 0 and state == "active":
            argv = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
            match = report["entry"].encode() in argv and unit_fields(DAEMON_UNIT, "MainPID") == (pid,)
        report["daemon_path_matches"] = match
        report["daemon_state"] = state
    else:
        p.need(os.geteuid() == 0 and root.joinpath("run").is_mount(), "wrong-root")
        options = choice(root, 0)
        mm_idle(root, 0)
        if options.mm_native_sha256:
            mm_ready(root, 0, inbox=options.mm_inbox_native)
            if options.mm_inbox_native:
                store_inactive()
            native_idle(root, 0)
            mm_dispatch(root, 0).service(sys.modules[__name__], starting=False)
        if args.command == "prepare":
            has_native = native_layout(root, 0)
            p.need(has_native or options.ofono_native_sha256 is None, "native-ofono-unavailable")
            check_layout(native=has_native)
            for name in (MM, OFONO) if options.enable_ofono else (MM,):
                stock_units(root, name)
            prepare(root, 0, options, group=ensure_group)
            return
        validate_host(root)
        check_names(options)
        report = snapshot(root, 0, boot_pin, media, options, check_v2=check_v2_dependencies,
                          check_store=store_inactive)
    print(p.canonical(report).decode().strip())


if __name__ == "__main__":
    try:
        main()
    except p.Refused as exc:
        sys.exit(f"a22x runtime refused: {exc}")
    except Exception as exc:
        sys.exit("a22x runtime refused: " + type(exc).__name__)
