# SPDX-License-Identifier: GPL-2.0-or-later
"""Disposable ARM64 Debian test only. Run the SIM help path, never a collector."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
LAB = Path("/lab")
if (not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode
        or HERE != LAB / "portable/tests" or os.uname().machine != "aarch64"
        or Path("/proc/device-tree/model").read_bytes() != b"linux,dummy-virt\0"
        or Path("/proc/1/comm").read_text().strip() != "systemd"
        or (LAB / "integrated-only").read_text() != "Disposable dual-source component test\n"
        or {x.name for x in Path("/sys/class/net").iterdir()} != {"lo"}):
    raise SystemExit("isolated stock ARM64 Debian test guest required")

sys.path[:0] = [str(HERE), str(HERE.parent)]
import apt_plan
import debian_vm as vm
import next_boot as nb
import payload as p
import runtime as rt
import runtime_update as update

ROOT = Path("/")
META = vm.metadata()
BASE = META["base"]["manifest"]
PIN = META["update"]["manifest"]
VERSION = META["update"]["version"]
PRIOR = "8ebeef9fb6e11f775b7bd403c2ea68257d776a03bd3e9347a5b198fd5fff9db1"
PRIOR_DEB = "2a905b9bb60db4baa0c4ed6827f70d47e79685c4b36727f1e9b1e817a56401b3"
OLD_VERSION = "0.2.1+rust.1"
RELEASE = p.decode((LAB / "integrated.json").read_bytes())
NATIVE = RELEASE["ofono_native_sha256"]
PREF = ROOT / rt.PREFERENCE
assert BASE == "e548e7e0e251d84cad515b03dd2706f5e9d2784886d6002bb7e1c14900d7337a"
assert PIN == RELEASE["manifest_sha256"] and p.sha(NATIVE)
assert VERSION == "0.2.1+rust.2" and RELEASE["sim_version"] == "0.1.1"
assert PIN == "dabf4ce86853c87858b31a3360b9018b4804da9324ca4e7f1175ab24d232e9b6"
assert RELEASE["package_sha256"] == "5130ae4bcbb866bacef9926d2aa1a2fa34f6900823920efe4ed7bdd1e58d62bc"
assert p.digest((LAB / "prior.deb").read_bytes()) == PRIOR_DEB
assert p.digest((LAB / "update.deb").read_bytes()) == RELEASE["package_sha256"]


def command(*args, expected=0, data=None):
    result = subprocess.run(args, input=data, capture_output=True, timeout=360)
    if result.returncode != expected:
        print("GUEST_FAILURE", args[:3], result.returncode, result.stdout[-700:],
              result.stderr[-700:], flush=True)
        raise SystemExit(1)
    return result.stdout


def systemctl(*args):
    return command("systemctl", *args).strip()


def apt(name, file):
    flags = ["--no-install-recommends"]
    action = ["purge", "a22x-modem-userspace"]
    if file:
        flags.append("--no-remove")
        action = ["install", str(LAB / file)]
    plan = command("apt-get", "--simulate", "--no-download", *flags, *action).decode()
    if file:
        version = {"update.deb": VERSION, "prior.deb": OLD_VERSION,
                   "base.deb": META["base"]["version"]}[file]
        apt_plan.review(plan, version, candidate_only=True)
    else:
        actions = [s for s in plan.splitlines() if s.startswith(("Inst ", "Conf ", "Purg ", "Remv "))]
        assert len(actions) == 1 and actions[0].startswith("Purg a22x-modem-userspace ")
    command("apt-get", "-y", *flags, *action)
    if file:
        installed = command("dpkg-query", "-W", "-f=${Version}", "a22x-modem-userspace")
        assert installed.decode() == apt_plan.deb.version(version, "debian13")
    else:
        assert not vm.SOURCE.exists()
    assert not (ROOT / "usr/lib/systemd/system/a22x-ofono-native.service").exists()
    assert not (ROOT / "usr/lib/systemd/system/a22x-modemd.service").exists()
    assert not (ROOT / "run/a22x-ofono-native").exists()
    assert not (ROOT / "var/lib/a22x-ofono-native").exists()
    assert_state()
    print("INTEGRATED_APT_OK", name, flush=True)


def assert_state():
    assert vm.snapshot_state() == p.decode((LAB / "state.json").read_bytes())
    assert vm.snapshot_state(active=True) == p.decode((LAB / "active-state.json").read_bytes())


def plan(*, native):
    previous = p.digest(PREF.read_bytes()) if PREF.exists() else None
    fields = dict(pin=PIN, fallback="refuse", ofono_native_sha256=NATIVE if native else None)
    raw = update.request("package", True, **fields)
    return p.canonical(nb.execute(ROOT, 0, BASE, "package", previous=previous, version=VERSION,
                                  request=raw))


def commit(raw, *, undo=False):
    if undo:
        raw = p.canonical(nb.execute(ROOT, 0, BASE, "restore",
                                     digest=p.digest(raw), input_bytes=raw))
    result = nb.execute(ROOT, 0, BASE, "apply", digest=p.digest(raw), input_bytes=raw)
    assert result["scope"] == "next-boot"
    assert_state()
    return result


def inactive_native_units():
    for unit in rt.NATIVE_UNITS:
        assert rt.unit_fields(unit, "MainPID", "ActiveState", "FragmentPath", "DropInPaths") == (
            "0", "inactive", "/run/systemd/system/" + unit, "")


def conditions(*, native):
    inactive_native_units()
    for unit in rt.NATIVE_UNITS:
        content = (ROOT / "run/systemd/system" / unit).read_text()
        tests = [s for s in content.splitlines() if s.startswith("ConditionPathExists=")]
        assert len(tests) == 4
        # Native needs an explicit future preparation even with the native marker.
        eligible = not native and unit == "a22x-ofono.service"
        command("systemd-analyze", "condition", *tests, expected=0 if eligible else 1)
    print("INTEGRATED_CONDITIONS", "both-blocked" if native else "python-only", flush=True)


def smoke(selected, *, native):
    sim = selected / p.SIM
    assert p.digest(sim.read_bytes()) == RELEASE["sim_sha256"]
    version = command(str(sim), "--version")
    assert version == b"a22x-sim 0.1.1\n"
    assert b"--collect" in command(str(sim), "--help")
    assert (selected / "ofono.native").exists() == native
    if native:
        owner = selected / p.NATIVE_BINARY
        assert p.digest(owner.read_bytes()) == RELEASE["ofono_binary_sha256"]
        result = subprocess.run([owner], capture_output=True, timeout=20)
        assert result.returncode == 1 and not result.stdout and result.stderr == b"Error: Usage\n"
    print("INTEGRATED_LOADER_OK", native, flush=True)


def verify_prior():
    """Keep the original v1 package as data only. Never invoke its failed SIM CLI."""
    active = p.decode(vm.RECEIPT.read_bytes())
    target = active["status"]
    assert target["source"] == "package" and target["version"] == OLD_VERSION
    assert target["manifest_sha256"] == PRIOR and "ofono_native_sha256" not in target
    assert rt.verify_snapshot(vm.ACTUAL, 0, vm.DATA, boot_pin=BASE) == target
    assert rt.unit_fields(vm.HOLDER, "ActiveState", "MainPID", "NRestarts") == (
        "active", str(active["pid"]), "0")
    handle = Path("/proc") / str(active["pid"]) / "fd" / str(active["fd"])
    path = vm.ACTUAL / p.ENTRY
    assert handle.samefile(path) and path.stat().st_ino == active["inode"]
    assert active["entry"] == str(path) and p.digest(path.read_bytes()) == active["sha256"]
    print("INTEGRATED_PRIOR_HELD", active["pid"], active["inode"], flush=True)


def choose(name, *, native=False, legacy=False):
    """Model fresh /run only after explicitly stopping the isolated test holder."""
    assert not vm.RECEIPT.exists()
    if vm.ACTUAL.exists():
        archive = Path("/run") / ("prior-" + str(time.monotonic_ns()))
        archive.mkdir(mode=0o700)
        vm.ACTUAL.rename(archive / "selected")
        (ROOT / rt.SELECTION_LOCK).rename(archive / "receipt")
    option = rt.choice(ROOT, 0)
    rt.check_names(option)
    if legacy:
        assert name in ("update", "prior") and not native
        script = """from pathlib import Path
import json, sys
sys.path.insert(0, '/lab/v1')
import runtime as rt
root = Path('/')
media = {k:v.encode('utf8') for k,v in json.loads(sys.stdin.buffer.read()).items()}
result = rt.snapshot(root, 0, sys.argv[1], media, rt.choice(root, 0))
assert result == rt.verify_snapshot(root / rt.SELECTED, 0, media, boot_pin=sys.argv[1])
"""
        command(sys.executable, "-IB", "-c", script, BASE,
                data=p.canonical({k: v.decode("utf8") for k, v in vm.DATA.items()}))
    else:
        rt.snapshot(ROOT, 0, BASE, vm.DATA, option)
    status = rt.verify_snapshot(vm.ACTUAL, 0, vm.DATA, boot_pin=BASE)
    assert status.get("ofono_native_sha256") == (NATIVE if native else None)
    assert status["manifest_sha256"] == {"boot": BASE, "base": BASE, "prior": PRIOR,
                                         "update": PIN}[name]
    if legacy:
        assert "ofono_component" not in status
    if name == "update":
        smoke(vm.ACTUAL, native=native)
    if "ofono_component" in status:
        conditions(native=native)
    systemctl("start", vm.HOLDER)
    if name == "prior":
        verify_prior()
    else:
        vm.verify(name)
    assert_state()
    print("INTEGRATED_SELECTION", name, "legacy" if legacy else "current", native, flush=True)


def clean_boot():
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        target = root / rt.BOOT
        shutil.copytree(vm.SOURCE, target)
        shutil.copytree(ROOT / "run/systemd/system", root / "run/systemd/system",
                        ignore=lambda src, files: set(files) - set(rt.NATIVE_UNITS))
        (root / rt.NATIVE_READY).parent.mkdir(exist_ok=True)
        shutil.copyfile(HERE.parent / "ofono_ready.py", root / rt.NATIVE_READY)
        (root / rt.DEFAULT).write_bytes(update.request("boot", True, ofono_native_sha256=NATIVE))
        assert not (root / rt.PACKAGE).exists() and not (root / rt.PREFERENCE).exists()
        result = rt.snapshot(root, 0, PIN, vm.DATA, rt.choice(root, 0))
        assert result == rt.verify_snapshot(root / rt.SELECTED, 0, vm.DATA, boot_pin=PIN)
        assert result["source"] == "boot" and result["ofono_native_sha256"] == NATIVE
        assert (root / rt.SELECTED / "ofono.native").read_bytes() == b"1\n"
        print("INTEGRATED_BOOT_ONLY_OK", flush=True)


def main():
    vm.setup()
    units = ROOT / "run/systemd/system"
    units.mkdir(exist_ok=True)
    shutil.copyfile(LAB / "holder.service", units / vm.HOLDER)
    systemctl("daemon-reload")
    choose("boot")
    old = update.request("package", True, pin=BASE, fallback="refuse")
    initial = p.canonical(nb.execute(ROOT, 0, BASE, "package", request=old, version="0.2.1"))
    commit(initial)
    systemctl("stop", vm.HOLDER)
    choose("base")
    approved_boot = update.request("boot", True)
    safe = p.canonical(nb.execute(ROOT, 0, BASE, "boot", previous=p.digest(old),
                                  request=approved_boot))
    commit(safe)
    vm.verify("base")
    apt("historical-state", "prior.deb")
    prior = update.request("package", True, pin=PRIOR, fallback="refuse")
    old_plan = p.canonical(nb.execute(ROOT, 0, BASE, "package", previous=p.digest(approved_boot),
                                      request=prior, version=OLD_VERSION))
    commit(old_plan)
    systemctl("stop", vm.HOLDER)
    choose("prior", legacy=True)
    # Check that a new safe choice cannot silently restore the failed release.
    safe_from_prior = p.canonical(nb.execute(ROOT, 0, BASE, "boot", previous=p.digest(prior),
                                             request=approved_boot))
    commit(safe_from_prior)
    assert PREF.read_bytes() == approved_boot
    verify_prior()
    apt("update", "update.deb")
    assert PREF.read_bytes() == approved_boot
    verify_prior()
    report = command(sys.executable, "-IB", HERE / "debian_requirements.py", vm.SOURCE, PIN)
    assert json.loads(report)["result"] == "OFFLINE_PASS"
    print("INTEGRATED_REQUIREMENTS", report.decode().strip(), flush=True)
    standard = plan(native=False)
    commit(standard)
    verify_prior()
    systemctl("stop", vm.HOLDER)
    choose("update", legacy=True)
    # Units and readiness alone cannot upgrade the previous selector.
    (ROOT / rt.NATIVE_READY).parent.mkdir(exist_ok=True)
    shutil.copyfile(HERE.parent / "ofono_ready.py", ROOT / rt.NATIVE_READY)
    for name in rt.NATIVE_UNITS:
        assert not (units / name).exists()
        template = name + ".in" if name == rt.NATIVE_UNIT else name
        shutil.copyfile(HERE.parent / "units" / template, units / name)
        (units / name).chmod(0o644)
    systemctl("daemon-reload")
    inactive_native_units()
    try:
        plan(native=True)
    except p.Refused as exc:
        assert str(exc) == "native-ofono-needs-selector"
        print("INTEGRATED_V1_REFUSED_NATIVE", flush=True)
    else:
        raise AssertionError("legacy selector cannot opt in")
    systemctl("stop", vm.HOLDER)
    choose("update")
    explicit = plan(native=True)
    commit(explicit)
    vm.verify("update")
    assert not (vm.ACTUAL / "ofono.native").exists()
    systemctl("stop", vm.HOLDER)
    choose("update", native=True)
    clean_boot()
    commit(explicit, undo=True)
    vm.verify("update")
    assert (vm.ACTUAL / "ofono.native").read_bytes() == b"1\n"
    systemctl("stop", vm.HOLDER)
    choose("update")
    commit(standard, undo=True)
    assert PREF.read_bytes() == approved_boot
    vm.verify("update")
    systemctl("stop", vm.HOLDER)
    choose("boot")
    apt("remove", None)
    vm.verify("boot")
    apt("restore", "base.deb")
    vm.verify("boot")
    assert p.verify(vm.SOURCE, BASE).version == "0.2.1"
    for item in p.NATIVE_FILES:
        assert not (vm.SOURCE / item).exists()
    commit(safe, undo=True)
    assert PREF.read_bytes() == old
    vm.verify("boot")
    systemctl("stop", vm.HOLDER)
    choose("base")
    systemctl("stop", vm.HOLDER)
    assert_state()
    inactive_native_units()
    print("INTEGRATED_ROLLBACK_OK", flush=True)


if __name__ == "__main__":
    main()
