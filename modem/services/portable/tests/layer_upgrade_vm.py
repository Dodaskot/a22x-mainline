# SPDX-License-Identifier: GPL-2.0-or-later
"""Debian ARM64 disposable RAM guest. Synthetic, read-only oFono handover."""
from pathlib import Path
import json
import os
import shutil
import subprocess
import sys
import time

LAB = Path("/lab")
HERE = Path(__file__).resolve().parent
if (not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode
        or HERE != LAB / "portable/tests" or os.uname().machine != "aarch64"
        or Path("/proc/device-tree/model").read_bytes() != b"linux,dummy-virt\0"
        or Path("/proc/1/comm").read_text().strip() != "systemd"
        or Path("/etc/hostname").read_text().strip() != "a22x-debian-lab"
        or (LAB / "native-test-only").read_bytes() != b"Synthetic Authority1 guest\n"
        or (LAB / "layers-only").read_bytes() != b"Disposable package lifecycle\n"
        or os.path.lexists("/run/a22x") or os.path.lexists("/run/a22x-selected")
        or os.path.lexists("/etc/a22x/runtime.json")
        or {x.name for x in Path("/sys/class/net").iterdir()} != {"lo"}):
    raise SystemExit("isolated stock ARM64 Debian test guest required")

sys.path[:0] = [str(HERE), str(HERE.parent)]
import apt_plan
import debian_vm as vm
import next_boot as nb
import payload as p
import runtime as rt
import runtime_update as update
from gi.repository import Gio, GLib

ROOT = LAB / "selector-fixture"
UNITS = Path("/run/systemd/system")
FIXTURE = LAB / "native/vm_owner.py"
COUNTER = Path("/run/lab-authority1")
ID = 23456
PYTHON = "a22x-ofono.service"
MS = "a22x-modemd.service"
OS = "a22x-ofono-native.service"
SOC = "/run/dbus/system_bus_socket"
LOCK = Path("/") / rt.SELECTION_LOCK
PREF = ROOT / rt.PREFERENCE
PREPARED, ACTIVE = (Path("/") / f for f in rt.NATIVE_LOCKS)
ADAPTER = vm.ACTUAL / p.NATIVE_BINARY
RUNTIME = {
    2: "dabf4ce86853c87858b31a3360b9018b4804da9324ca4e7f1175ab24d232e9b6",
    3: "908d436bbbfa365e593daee7b7904cdbc52577777e3f6c6c2c879f928ac56284",
    4: "7b438e48c7d84b6949ccb8b7a0bf26f21a6423a9b50dfdbb76f2f20f1be2da1b",
    5: "6cc7333dc7ac41376621e467b47ade9d941286dcbf85017fdeac90f927a2788f",
}
ARCHIVE = {
    2: "5130ae4bcbb866bacef9926d2aa1a2fa34f6900823920efe4ed7bdd1e58d62bc",
    3: "49a0f249a8896619285b6e53d6be44b0364253d0998feb7daacf2bd2258f7d0d",
    4: "9f559267ca2f0a668ee4e1116d4a81269acf9b77aa988d5a9e6dc36b80ec62c3",
    5: "8ad956023d29d0ca52c50d04ff50d89f807f7a4769a88dbe61b1ac9fccf4edbf",
}
OLD_NATIVE = "0d6aa7f47f51050026cb916578818b253099c1afac76c0bcd35a0256e5f2019f"
OLD_ELF = "a745daa3d322149602fe816b00dacbd408f0fbc21fa727e15eeb709026c895dc"
NATIVE = "7b62193ecb847bbc8c1ee5eede40205c1362e4ba91341dfe3a861145b6df5d20"
ELF = "3263e1a1ca31b3296daabf517c66947a689fb83c5c89d28ff28fec0d2d24cf0d"
HELPER = "a551544efd4ed227d0a3ad9cfb2a38c5faeb9bc603fb01ccbe5983a568b5bcbd"
READY = Path("/") / rt.NATIVE_READY
SAFE = update.request("boot", True)
BUS = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)


def command(*args, expected=0, **kwargs):
    result = subprocess.run(args, capture_output=True, timeout=360, **kwargs)
    if result.returncode != expected:
        print("LAYER_FAILURE", args[:2], result.returncode, result.stdout[-450:],
              result.stderr[-450:], flush=True)
        raise SystemExit(1)
    return result.stdout


def control(action, unit=None):
    assert (unit in {MS, OS, vm.HOLDER} and action in {"start", "stop"}) or (
        unit is None and action == "daemon-reload")
    command("/usr/bin/systemctl", "--system", "--no-ask-password", action, *([unit] if unit else []))


def bus(method, name):
    return BUS.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                         method, GLib.Variant("(s)", (name,)), None,
                         Gio.DBusCallFlags.NO_AUTO_START, 10000, None).unpack()[0]


def version(revision):
    return "0.2.1+rust." + str(revision)


def state():
    assert not os.path.lexists("/etc/a22x/runtime.json")
    assert p.digest(READY.read_bytes()) == rt.NATIVE_READY_SHA256
    assert set(READY.parents[1].rglob("*")) == {READY.parent, READY}
    assert vm.snapshot_state(active=True) == p.decode((LAB / "state.json").read_bytes())
    assert p.digest(FIXTURE.read_bytes()) == HELPER


def idle():
    rt.native_idle(Path("/"), 0)
    assert not bus("NameHasOwner", rt.MM) and not bus("NameHasOwner", rt.OFONO)
    for unit in (PYTHON, OS):
        assert rt.unit_fields(unit, "LoadState", "MainPID", "ActiveState", "FragmentPath", "DropInPaths") == (
            "loaded", "0", "inactive", str(UNITS / unit), "")
    state()


def assert_installed(rev):
    assert command("dpkg-query", "-W", "-f=${Version}", apt_plan.deb.NAME).decode() == (
        apt_plan.deb.version(version(rev), "debian13"))
    image = p.verify(vm.SOURCE, RUNTIME[rev])
    assert image.version == version(rev)
    if rev >= 3:
        native = p.native_ofono(vm.SOURCE, NATIVE if rev == 5 else OLD_NATIVE)
        assert p.digest(native[p.NATIVE_BINARY]) == (ELF if rev == 5 else OLD_ELF)
    assert image.schema == (p.SCHEMA_V2 if rev == 5 else p.SCHEMA)
    assert command(vm.SOURCE / p.SIM, "--version") == b"a22x-sim 0.1.1\n"
    report = command(sys.executable, "-IB", HERE / "debian_requirements.py", vm.SOURCE, RUNTIME[rev])
    assert json.loads(report)["result"] == "OFFLINE_PASS"
    print("LAYER_DEPENDENCIES", rev, report.decode().strip(), flush=True)
    for name in (MS, OS, PYTHON):
        assert all(not os.path.lexists(Path(base) / name) for base in
                   ("/etc/systemd/system", "/usr/lib/systemd/system"))
    # Copy only the authenticated public userspace into a separate fixture.
    target = ROOT / rt.PACKAGE
    if target.exists():
        target.rename(target.parent / ("last-" + str(time.monotonic_ns())))
    shutil.copytree(vm.SOURCE, target)
    assert (ROOT / "var/lib/dpkg/status").write_bytes(
        Path("/var/lib/dpkg/status").read_bytes()) > 0
    assert nb.installed_version(ROOT, 0, version(rev)) == apt_plan.deb.version(version(rev), "debian13")
    state()


def apt(rev):
    idle()
    assert PREF.read_bytes() == SAFE
    flags = ["--no-install-recommends"]
    args = ["purge", apt_plan.deb.NAME]
    if rev:
        local = LAB / f"r{rev}.deb"
        assert p.digest(local.read_bytes()) == ARCHIVE[rev]
        flags.append("--no-remove")
        args = ["install", str(local)]
    plan = command("apt-get", "--simulate", "--no-download", *flags, *args).decode()
    if rev:
        apt_plan.review(plan, version(rev), candidate_only=True)
    else:
        actions = [s for s in plan.splitlines() if s.startswith(("Inst ", "Conf ", "Purg ", "Remv "))]
        assert len(actions) == 1 and actions[0].startswith("Purg a22x-modem-userspace ")
    command("apt-get", "-y", *flags, *args)
    assert PREF.read_bytes() == SAFE
    if rev:
        assert_installed(rev)
    else:
        assert not vm.SOURCE.exists()
        (ROOT / rt.PACKAGE).rename(ROOT / "retired")
    idle()
    print("LAYER_APT", rev, flush=True)


def failed_upgrade():
    """Reject a non-package before changing a confirmed, selected v1 install."""
    idle()
    assert PREF.read_bytes() == preference(4, "python")
    before = (PREF.read_bytes(), vm.RECEIPT.read_bytes(), (ROOT / rt.SELECTION_LOCK).read_bytes())
    bad = LAB / "incomplete.deb"
    with bad.open("xb") as file:
        file.write(b"incomplete synthetic archive\n")
    command("apt-get", "--no-download", "--no-install-recommends", "--no-remove", "-y",
            "install", str(bad), expected=100)
    assert before == (PREF.read_bytes(), vm.RECEIPT.read_bytes(), (ROOT / rt.SELECTION_LOCK).read_bytes())
    assert_installed(4)
    vm.verify("update")
    idle()
    print("LAYER_FAILED_UPGRADE_PRESERVED", flush=True)


def preference(rev, mode):
    if mode == "boot":
        return SAFE
    return update.request("package", mode != "off", pin=RUNTIME[rev], fallback="refuse",
                          ofono_native_sha256=NATIVE if mode == "native" else None)


def pending(rev, mode):
    idle()
    old = p.digest(PREF.read_bytes()) if PREF.exists() else None
    raw = preference(rev, mode)
    source = rt.preference(raw).source
    before = p.digest((vm.ACTUAL / "selection.json").read_bytes())
    plan = p.canonical(nb.execute(ROOT, 0, RUNTIME[2], source, previous=old, request=raw,
                                  version=version(rev) if source == "package" else None))
    result = nb.execute(ROOT, 0, RUNTIME[2], "apply", input_bytes=plan, digest=p.digest(plan))
    assert result["scope"] == "next-boot"
    assert PREF.read_bytes() == raw
    assert before == p.digest((vm.ACTUAL / "selection.json").read_bytes())
    state()


def conditions(python, native):
    for unit, eligible in ((PYTHON, python), (OS, native)):
        tests = [s for s in (UNITS / unit).read_text().splitlines() if s.startswith("ConditionPathExists=")]
        assert len(tests) == 4
        command("systemd-analyze", "condition", *tests, expected=0 if eligible else 1)


def choose(rev, mode):
    idle()
    assert not vm.RECEIPT.exists()
    for base in (ROOT, Path("/")):
        selected = base / rt.SELECTED
        if selected.exists():
            archived = selected.parent / ("lab-retired-" + str(time.monotonic_ns()))
            archived.mkdir(mode=0o700)
            selected.rename(archived / "selected")
            (base / rt.SELECTION_LOCK).rename(archived / "receipt")
    options = rt.choice(ROOT, 0)
    assert options == rt.preference(preference(rev, mode))
    rt.check_names(options)
    status = rt.snapshot(ROOT, 0, RUNTIME[2], vm.DATA, options,
                         check_v2=lambda _: rt.check_v2_dependencies(Path("/")))
    kick = "/" + rt.SELECTED + "/" + p.KICK
    assert rt.sim2_command(ROOT, 0) == ([kick] if rev == 5 else ["/usr/bin/python3", "-IB", kick + ".py"])
    assert status["manifest_sha256"] == RUNTIME[rev]
    assert status["source"] == options.source
    assert status.get("ofono_native_sha256") == (NATIVE if mode == "native" else None)
    # The synthetic provider accepts only the readiness script in /run/a22x.
    # Hand off the sealed selection and verify its entire copy before any service.
    shutil.copytree(ROOT / rt.SELECTED, vm.ACTUAL)
    shutil.copy2(ROOT / rt.SELECTION_LOCK, LOCK)
    assert rt.verify_snapshot(vm.ACTUAL, 0, vm.DATA, boot_pin=RUNTIME[2]) == status
    (LAB / "versions.json").write_bytes(p.canonical({
        name: {"version": version(no), "manifest": RUNTIME[no]} for name, no in
        (("base", 2), ("update", rev))}))
    assert (vm.ACTUAL / "ofono.native").exists() == (mode == "native")
    assert (vm.ACTUAL / "ofono.enabled").exists() == (mode != "off")
    conditions(mode in {"boot", "python"}, False)
    control("start", vm.HOLDER)
    vm.verify("boot" if mode == "boot" else "update")
    print("LAYER_SELECTED", rev, mode, flush=True)


def transition(phase, prepared, active):
    assert PREPARED.exists() == prepared and ACTIVE.exists() == active
    try:
        rt.native_idle(Path("/"), 0)
    except p.Refused as exc:
        assert str(exc) == "ofono-transition-pending"
    else:
        raise AssertionError("an unsettled transition was accepted")
    conditions(False, prepared and not active)
    vm.verify("update")
    print("LAYER_TRANSITION", phase, flush=True)


def native_service():
    state()
    assert p.digest(ADAPTER.read_bytes()) == ELF
    assert command(ADAPTER, "--version") == b"a22x-ofono-owner 0.1.1\n"
    COUNTER.mkdir(mode=0o700)
    control("start", MS)
    peer = bus("GetNameOwner", rt.MM)
    pid = bus("GetConnectionUnixProcessID", peer)
    assert bus("GetConnectionUnixUser", peer) == 0
    assert rt.unit_fields(MS, "MainPID", "ActiveState") == (str(pid), "active")
    try:
        rt.check_names(rt.Choice("boot", True))
    except p.Refused as exc:
        assert str(exc) == "occupied-" + rt.MM
    else:
        raise AssertionError("a simultaneous competing manager was admitted")
    assert bus("GetNameOwner", rt.MM) == peer
    print("LAYER_SYNTHETIC_MM", flush=True)
    assert command(ADAPTER, "--prepare", "--bus-socket", SOC, "--mm-owner", peer,
                   "--mm-pid", str(pid), "--client-uid", str(ID)) == b"PREPARED\n"
    transition("prepared", True, False)
    control("start", OS)
    owner = bus("GetNameOwner", rt.OFONO)
    owner_pid = bus("GetConnectionUnixProcessID", owner)
    assert rt.unit_fields(OS, "MainPID", "ActiveState", "NRestarts") == (str(owner_pid), "active", "0")
    assert rt.unit_fields(PYTHON, "MainPID", "ActiveState") == ("0", "inactive")
    assert (Path("/proc") / str(owner_pid) / "exe").samefile(ADAPTER)
    transition("active", False, True)
    assert command(sys.executable, "-IB", FIXTURE, "--client", user=ID, group=ID, extra_groups=[],
                   env={"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C"}) == b"SLOTS=2\n"
    assert bus("GetNameOwner", rt.OFONO) == owner
    control("stop", OS)
    assert not bus("NameHasOwner", rt.OFONO)
    transition("stopped", False, True)
    assert command(ADAPTER, "--retire", "--bus-socket", SOC,
                   "--acknowledge-quiescent") == b"RETIRED\n"
    assert bus("GetNameOwner", rt.MM) == peer and bus("GetConnectionUnixProcessID", peer) == pid
    control("stop", MS)
    counts = {item.name: item.stat().st_size for item in COUNTER.iterdir()}
    print("LAYER_AUTHORITY_COUNTERS", json.dumps(counts, sort_keys=True), flush=True)
    # A stock NetworkManager may try its own passive GetManagedObjects on MM.
    # The synthetic peer refuses that request and counts the bus owner separately.
    assert set(counts) <= {"reads", "refused_nm_inventory"}
    reads = counts["reads"]
    assert reads >= 20
    idle()
    conditions(False, False)
    print("LAYER_RETIRED", json.dumps(dict(program=ELF, pinned_reads=reads, invoke=0,
          slots=2, transport="none", selected_uid=ID, physical="NOT_RUN")), flush=True)


def setup():
    assert p.digest(FIXTURE.read_bytes()) == HELPER
    assert p.digest((LAB / "r2.deb").read_bytes()) == ARCHIVE[2]
    assert not any(os.path.lexists(x) for x in (PREPARED, ACTIVE, LOCK, COUNTER, ROOT))
    (LAB / "state.json").write_bytes(p.canonical(vm.snapshot_state(active=True)))
    for directory in ("etc", "run/systemd/system", "usr/lib", "var/lib/dpkg"):
        (ROOT / directory).mkdir(parents=True)
    shutil.copytree("/var/lib/a22x-modem", ROOT / "var/lib/a22x-modem")
    for name in ("lock-frontend", "lock"):
        (ROOT / "var/lib/dpkg" / name).touch(mode=0o640)
    READY.parent.mkdir(parents=True)
    shutil.copyfile(HERE.parent / "ofono_ready.py", READY)
    READY.chmod(0o644)
    assert_installed(2)
    shutil.copytree(vm.SOURCE, ROOT / rt.BOOT)
    for name, file in (("a22x-runtime.py", "runtime.py"), ("payload.py", "payload.py"),
                       (READY.name, "ofono_ready.py")):
        shutil.copyfile(HERE.parent / file, ROOT / rt.BOOT / "libexec" / name)
    shutil.copyfile(HERE.parent / "units" / Path(rt.KICK_UNIT).name, ROOT / rt.KICK_UNIT)
    (ROOT / rt.DEFAULT).write_bytes(SAFE)
    UNITS.mkdir(exist_ok=True)
    for name, expected in rt.NATIVE_UNITS.items():
        template = HERE.parent / "units" / (name + ".in" if name == OS else name)
        assert p.digest(template.read_bytes()) == expected and not os.path.lexists(UNITS / name)
        shutil.copyfile(template, UNITS / name)
        shutil.copyfile(template, ROOT / "run/systemd/system" / name)
    assert not os.path.lexists(UNITS / MS) and not os.path.lexists(UNITS / vm.HOLDER)
    shutil.copyfile(HERE / "a22x-lab-holder.service", UNITS / vm.HOLDER)
    (UNITS / MS).write_text("""[Unit]
Description=Read-only synthetic two-line authority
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
    control("daemon-reload")
    assert rt.native_layout(ROOT, 0) and rt.native_layout(Path("/"), 0)
    assert rt.unit_fields(PYTHON, "LoadState", "Type", "BusName") == ("loaded", "dbus", rt.OFONO)
    assert rt.unit_fields(OS, "LoadState", "Type", "BusName") == ("loaded", "exec", "")


def main():
    setup()
    choose(2, "boot")
    pending(2, "python")
    initial = PREF.read_bytes()
    control("stop", vm.HOLDER)
    choose(2, "python")
    pending(2, "boot")
    apt(3)
    vm.verify("update")
    pending(3, "python")
    control("stop", vm.HOLDER)
    choose(3, "python")
    pending(3, "boot")
    apt(4)
    vm.verify("update")
    pending(4, "python")
    control("stop", vm.HOLDER)
    choose(4, "python")
    failed_upgrade()
    pending(4, "boot")
    apt(5)
    vm.verify("update")
    pending(5, "python")
    control("stop", vm.HOLDER)
    choose(5, "python")
    pending(5, "native")
    vm.verify("update")
    control("stop", vm.HOLDER)
    choose(5, "native")
    native_service()
    pending(5, "off")
    control("stop", vm.HOLDER)
    choose(5, "off")
    pending(5, "python")
    control("stop", vm.HOLDER)
    choose(5, "python")
    pending(5, "boot")
    control("stop", vm.HOLDER)
    choose(2, "boot")
    apt(0)
    vm.verify("boot")
    apt(2)
    vm.verify("boot")
    pending(2, "python")
    assert PREF.read_bytes() == initial
    control("stop", vm.HOLDER)
    choose(2, "python")
    control("stop", vm.HOLDER)
    idle()
    print("LAYER_ROLLBACK_OK", flush=True)


if __name__ == "__main__":
    main()
