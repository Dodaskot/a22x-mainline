#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Build a LOCAL, CID-bound BOOT candidate. Never flash or release it.

The pinned input is private. By default even the output image stays in memory.
No device, remote service, archive extraction or kernel build is performed.
"""
import argparse
import ast
import gzip
import json
import lzma
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import payload as p
import runtime as rt
import common_boot as common
from bootformat import Boot, Entry, LIMIT, pack_newc, unpack_newc

BASE = "3f080087180479e0ac07c3b12d1a830fe2c69b9eb5dade5864684d73d75b6132"
RUN = "run/a22x/"
UNIT = "run/systemd/system/"
ARCHIVE = "a22x-runtime.cpio.xz"
LAUNCHER = RUN + "lib/a22x-modem/a22x-modem"
TRIAL = RUN + rt.GROUP + "/" + rt.COMPATIBLE + "/a22x-modem"
CONN = RUN + "conn/a22x-conn-select.py"
START = RUN + "conn/conn-start.sh"
USB = RUN + "conn/a22x-usbnet.sh"
SRAM = RUN + "conn/a22x-sram"
BUSYBOX = RUN + "conn/busybox"
BUSYBOX_PIN = "7d93682be37cf6ed46699f6fff546b80bf133cf8ec342c2d04bc23387f78bc34"
SCRIPT_PINS = {
    SRAM: "1f3c888e0687579245c2d3924aa2214ce19f118cc890b09228e22c3972926781",
    USB: "9d2594d1f0b69cb3a515c38d9266c5d8194f938ae871f4a326aeba3573506c0e",
}
BRIDGE_PIN = "ddf9f3e4f692ada2616157c7929f1bb1e12e53892c29560b4fcab6f30f869a1e"
DEFAULT_SRC = HERE.parent / "modem-userspace/root-usr/lib/a22x"
VERSION = (HERE.parent / "modem-userspace/VERSION").read_text().strip()
OFONO_011 = "7b62193ecb847bbc8c1ee5eede40205c1362e4ba91341dfe3a861145b6df5d20"
OFONO_ELF_011 = "3263e1a1ca31b3296daabf517c66947a689fb83c5c89d28ff28fec0d2d24cf0d"
OFONO_013 = "f09d69e786128cc84f3cb953f185bbd5bb31856f392f474d1e3a2f67d209edd9"
OFONO_ELF_013 = "53ff43c8e0b604438eab163e36942195db8af3de15939a5154bd375efe48c658"
PAIRS = {"0.2.1+rust.5": (OFONO_011, OFONO_ELF_011),
         "0.2.1+rust.6": (OFONO_013, OFONO_ELF_013),
         "0.2.1+rust.7": (OFONO_013, OFONO_ELF_013)}


def add(tree, name, data, mode=0o644):
    tree[name] = Entry(stat.S_IFREG | mode, data)


def replace_once(data, old, new):
    p.need(data.count(old) == 1, "unexpected-source")
    return data.replace(old, new)


def parse_proto(raw):
    p.need(p.digest(raw) == BASE, "wrong-proto5")
    boot = Boot.parse(raw)
    rd = unpack_newc(gzip.decompress(boot.ramdisk))
    tree = unpack_newc(lzma.decompress(rd[ARCHIVE].data, format=lzma.FORMAT_XZ))
    manifest = p.decode(tree[RUN + "MANIFEST.json"].data)
    p.need({name: p.digest(entry.data) for name, entry in tree.items() if
            stat.S_ISREG(entry.mode) and name != RUN+"MANIFEST.json"} == manifest,
           "proto5-inventory")
    for path, digest in ((rt.GUARD, rt.CHECK), (rt.GROUP + "/runtime.ko", rt.PRIMARY),
                         (rt.GROUP + "/runtime-good.ko", rt.RESERVE), (p.BRIDGE, BRIDGE_PIN)):
        p.need(p.digest(tree[RUN + path].data) == digest, "base-integrity")
    return boot, rd, tree


def pin_companions(tree, old):
    """Update exactly the changed selector pin. All module checks stay in place."""
    data = tree[LAUNCHER].data
    p.need(tree[TRIAL].data == data, "launcher-alias")
    marker = b"COMPANIONS = "
    line, = [line for line in data.splitlines() if line.startswith(marker)]
    table = ast.literal_eval(line[len(marker):].decode("ascii"))
    for name, expected in table.items():
        entry = tree[name.removeprefix("/")]
        original = old if name == "/" + CONN else entry.data
        p.need((len(original), p.digest(original)) == expected and entry.mode == 0o100644,
               "unqualified-companion")
    changed = tree[CONN].data
    p.need("/" + CONN in table, "missing-conn-pin")
    table["/" + CONN] = (len(changed), p.digest(changed))
    new = replace_once(data, line, marker + repr(table).encode("ascii"))
    new = replace_once(new, b", /opt/a22x-conn -> $A22X_RUNTIME/conn.",
                       b", with connectivity at $A22X_RUNTIME/conn.")
    compile(new, "a22x-modem", "exec")
    for name in (LAUNCHER, TRIAL):
        add(tree, name, new, 0o600)


def relocate_script(name, raw):
    p.need(p.digest(raw) == SCRIPT_PINS[name], "unqualified-conn-script")
    old, new = b"/opt/a22x-conn/busybox", b"/" + BUSYBOX.encode()
    updated = replace_once(raw, b"#!" + old + b" sh\n", b"#!" + new + b" sh\n")
    updated = replace_once(updated, b"\nB=" + old + b"\n", b"\nB=" + new + b"\n")
    p.need(old not in updated and updated.replace(new, old) == raw, "conn-path")
    return updated


def audit_scripts(tree):
    """Unpacked programs must not require the development root's /opt tree."""
    applet = tree[BUSYBOX]
    p.need(applet.mode == 0o100755 and p.digest(applet.data) == BUSYBOX_PIN,
           "busybox-integrity")
    interpreter = b"#!/" + BUSYBOX.encode() + b" sh"
    allowed = {b"#!/bin/sh", b"#!/usr/bin/env python3", b"#!/usr/bin/python3 -I"}
    for name in SCRIPT_PINS:
        p.need(tree[name].mode == 0o100755 and tree[name].data.startswith(interpreter + b"\n"),
               "conn-shebang")
    counts = {}
    for name, entry in tree.items():
        if not stat.S_ISREG(entry.mode) or not entry.data.startswith(b"#!"):
            continue
        line = entry.data.partition(b"\n")[0]
        p.need((line in allowed or (line == interpreter and name in SCRIPT_PINS)) and
               b"/opt/a22x-conn" not in entry.data, "unqualified-script")
        key = line.decode("ascii")
        counts[key] = counts.get(key, 0) + 1
    return counts


def relocate_connectivity(tree):
    old = tree[CONN].data
    p.need(p.digest(old) == "0c5ff5eb4447acdeb7d0b651762a0e1016c5504f832f4664077a53a2e5c6ddaf",
           "unexpected-conn-base")
    # Keep the existing per-module and loaded build-ID checks. Match the private
    # /run tree instead of consulting /opt on the development rootfs.
    script = tree[START].data
    script = replace_once(script, b'D=${A22X_RUNTIME:+$A22X_RUNTIME/conn}; D=${D:-/opt/a22x-conn}',
                          b'D=/run/a22x/conn')
    add(tree, START, script, 0o755)
    data = old.replace(b"/opt/a22x-conn", b"/run/a22x/conn")
    data = replace_once(data, b"    trusted_directory(io, '/opt', 0o755)",
                        b"    trusted_directory(io, '/run', 0o755)\n    trusted_directory(io, '/run/a22x', 0o755)")
    old_pin = b"(981, '6bcaa396e571be7e93ad9f96e321d2772a7fed1c95458dce947ba58337fd91f5')"
    new = replace_once(data, old_pin, repr((len(script), p.digest(script))).encode("ascii"))
    compile(new, "a22x-conn-select.py", "exec")
    add(tree, CONN, new)
    for folder in ("conn", "conn/kernels", "conn/kernels/" + rt.COMPATIBLE):
        tree[RUN+folder] = Entry(stat.S_IFDIR | 0o700)
    # This file is private even if CONSYS uses a different adapter on this boot.
    add(tree, RUN+"conn/bt_addr", tree[RUN+"conn/bt_addr"].data, 0o600)
    for name in SCRIPT_PINS:
        add(tree, name, relocate_script(name, tree[name].data), 0o755)
    pin_companions(tree, old)
    name = UNIT + "a22x-conn.service"
    add(tree, name, replace_once(tree[name].data, b"[Unit]\n",
        b"[Unit]\nRequires=a22x-binding.service\nAfter=a22x-binding.service\n"))


def install_conditions(tree):
    # A full unit under /etc wins over a fragment under /run. Systemd still
    # reads /run drop-ins for that unit; refuse the shadow before ExecStart.
    # Keep this precondition independent of Python and the system bus: SRAM
    # recovery runs before sysinit.target and must not wait for radio policy.
    cases = []
    for name in rt.CONDITIONAL:
        p.need(UNIT + name in tree, "missing-companion-unit")
        folder = UNIT + name + ".d"
        tree[folder] = Entry(stat.S_IFDIR | 0o755)
        add(tree, folder + "/" + rt.CONDITION, b"[Service]\n"
            b"ExecCondition=/bin/sh /run/a22x/libexec/a22x-layout %n\n")
        cases.append("  " + name + ") drops='" + rt.expected_dropins(name) + "' ;;")
    script = """#!/bin/sh
set -efu
test "$#" = 1 || exit 1
case "$1" in
@CASES@
  *) exit 1 ;;
esac
result=$(/usr/bin/systemctl show --no-pager -pLoadState -pFragmentPath -pDropInPaths "$1") || exit 1
load=0 fragment=0 paths=0
while IFS= read -r row; do
    case "$row" in
        LoadState=loaded) load=$((load+1)) ;;
        "FragmentPath=/run/systemd/system/$1") fragment=$((fragment+1)) ;;
        "DropInPaths=$drops") paths=$((paths+1)) ;;
        *) echo "A22x refused unit layout for $1" >&2; exit 1 ;;
    esac
done <<END
$result
END
test "$load:$fragment:$paths" = 1:1:1
""".replace("@CASES@", "\n".join(cases)).encode("ascii")
    subprocess.run(["/bin/sh", "-n"], input=script, check=True)
    add(tree, RUN + "libexec/a22x-layout", script)


def install_units(tree):
    for path in list(tree):
        if path.startswith(UNIT+"a22x-modemd.service.d") or path == UNIT+"ModemManager.service":
            del tree[path]
    for name in rt.UNITS:
        add(tree, UNIT+name, (HERE/"units"/name).read_bytes())
    install_conditions(tree)
    # Keep the phone's SRAM recovery path independent of radio qualification.
    for target, name in (("multi-user", "a22x-ofono.service"), ("sysinit", "a22x-sram.service")):
        tree[UNIT+target+".target.wants/"+name] = Entry(stat.S_IFLNK | 0o777, ("../"+name).encode())
    # Avoid creating groups on a foreign device or on a competing rootfs.
    # a22x-provision explicitly runs sysusers after the device/counter checks.
    tree[RUN+"share/sysusers.d"] = Entry(stat.S_IFDIR | 0o755)
    add(tree, rt.SYSUSERS, (HERE/"policy/a22x-modem.conf").read_bytes())
    for name in ("a22x-modemd.conf", "a22x-ofono.conf"):
        add(tree, RUN+"share/dbus-1/system.d/"+name, (HERE/"policy"/name).read_bytes())
    for src, name in (("payload.py", "payload.py"), ("runtime.py", "a22x-runtime.py")):
        add(tree, RUN+"libexec/"+name, (HERE/src).read_bytes())
    p.need(all(not name.startswith(UNIT+"ModemManager.") for name in tree), "stock-mask")
    for name in (UNIT+"a22x-modem.service", UNIT+"a22x-conn.service"):
        lines = tree[name].data.decode().splitlines()
        for key in ("Requires=", "After="):
            p.need(any(line.startswith(key) and "a22x-binding.service" in line[len(key):].split()
                       for line in lines), "missing-binding-dependency")


def boot_payload(src, bridge):
    # Only ordinary public source and the pinned HFP ELF enter this disposable
    # staging directory. No local profiles, firmware, .ko files or NV are copied.
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        helper = root / "bridge"
        helper.write_bytes(bridge)
        pin = p.stage_package(src, root/"payload", VERSION, helper)
        return p.verify(root/"payload", pin, owner=os.geteuid())


def paired_payload(root, manifest, component):
    """Source both layers from the same package root. Pin bytes at build time."""
    owner = os.geteuid()
    image = p.verify(root, manifest, owner=owner)
    common.validate_runtime(image, manifest, common.SIM_011, DEFAULT_SRC)
    native = p.native_ofono(root, component, owner=owner)
    p.need(PAIRS.get(image.version) == (component, p.digest(native[p.NATIVE_BINARY])),
           "unknown-runtime-pair")
    return image, native


def install_pair(tree, component):
    """Add the two pinned files and an inactive service. Never issue a start."""
    p.need(set(component) == set(p.NATIVE_FILES), "incomplete-component")
    folder = RUN + str(Path(p.NATIVE_BINARY).parent)
    p.need(folder not in tree and UNIT + rt.NATIVE_UNIT not in tree
           and rt.NATIVE_READY not in tree, "duplicate-component")
    tree[folder] = Entry(stat.S_IFDIR | 0o755)
    for path in p.NATIVE_FILES:
        add(tree, RUN + path, component[path], p.mode(path))
    template = p.read(HERE / "units", rt.NATIVE_UNIT + ".in", owner=os.geteuid(), limit=4096)
    add(tree, UNIT + rt.NATIVE_UNIT, template)
    for name, pin in rt.NATIVE_UNITS.items():
        p.need(p.digest(tree[UNIT + name].data) == pin, "unqualified-owner-unit")
    # PID 1 reserves BusName at load, even if a ConditionPathExists prevents
    # execution. Only the original unit may reserve it. The optional service
    # has to prove that its actual MainPID acquired the name.
    p.need(b"Type=exec" in template.splitlines()
           and not any(line.strip().startswith(b"BusName=") for line in template.splitlines())
           and b"ExecStartPost=/usr/bin/python3 -IB /" + rt.NATIVE_READY.encode() + b" ${MAINPID}"
           in template.splitlines(), "duplicate-bus-owner")
    ready = p.read(HERE, "ofono_ready.py", owner=os.geteuid(), limit=8192)
    p.need(p.digest(ready) == rt.NATIVE_READY_SHA256, "wrong-ofono-ready")
    add(tree, rt.NATIVE_READY, ready)
    p.need([k for k in tree if rt.NATIVE_UNIT in k] == [UNIT + rt.NATIVE_UNIT]
           and not any(stat.S_ISLNK(v.mode) and rt.NATIVE_UNIT.encode() in v.data
                       for v in tree.values()), "autostart-component")


def compose(tree, src, ofono, *, pair=None, native_default=False):
    p.need(not native_default or (ofono and pair is not None), "invalid-native-default")
    if pair is None:
        userspace = boot_payload(src, tree[RUN+p.BRIDGE].data)
    else:
        p.need(src == DEFAULT_SRC, "mixed-sources")
        userspace, component = paired_payload(*pair)
        p.need(tree[RUN+p.BRIDGE].data == userspace.files[p.BRIDGE], "changed-hfp")
    sole_boot = {"bin/t2-powerd", "lib/a22x-modem/a22x-modem", "lib/a22x-modem/a22x-deep-sleep",
                 "lib/a22x-modem/charger-mode.sh", "lib/a22x-modem/runtime.params",
                 "lib/a22x-modem/c19_pair.so", rt.BINDING, rt.GUARD, *p.MEDIA}
    for path, item in list(tree.items()):
        if not path.startswith(RUN) or stat.S_ISDIR(item.mode):
            continue
        name = path.removeprefix(RUN)
        if name in sole_boot or name.startswith((rt.GROUP+"/", "modules/")):
            continue
        if name.startswith("conn/") and name not in ("conn/a22x-firstboot.sh", "conn/kernel-release",
                                                       "conn/wifi/wpa_supplicant"):
            continue
        del tree[path]
    for name, data in userspace.files.items():
        add(tree, RUN+name, data, p.mode(name))
    add(tree, RUN+p.MANIFEST, userspace.manifest)
    for name in p.MEDIA:
        add(tree, RUN+name, tree[RUN+name].data, 0o600)
    relocate_connectivity(tree)
    install_units(tree)
    # The standalone default is an explicit build choice in a private BOOT.
    # An installed package never changes it. The optional target preference
    # must independently pin a package manifest.
    choice = {"mode": "standalone", "source": "boot", "ofono": ofono}
    if pair is not None:
        install_pair(tree, component)
        if native_default:
            choice["ofono_native_sha256"] = p.digest(component[p.NATIVE_MANIFEST])
    encoded = p.canonical(choice)
    rt.preference(encoded)
    add(tree, rt.DEFAULT, encoded)
    local = {name: p.digest(tree[RUN+name].data)
             for name in (rt.GUARD, rt.BINDING, rt.KERNEL_SET, *p.MEDIA)}
    platform = {"schema": "a22x-bound-platform-v1", "release": rt.COMPATIBLE, "build": rt.BUILD,
                "uapi": p.ABI, "manifest_sha256": p.digest(userspace.manifest), "local": local}
    add(tree, rt.PLATFORM, p.canonical(platform), 0o600)
    p.need(not any(name.endswith((".hex", "private.inc", "sim2-kick.sh")) for name in tree),
           "unexpected-private-diagnostic")
    # This manifest only exists inside the private BOOT; it includes local pins.
    inventory = {name: p.digest(entry.data) for name, entry in tree.items() if stat.S_ISREG(entry.mode)}
    add(tree, RUN+"MANIFEST.json", p.canonical(inventory), 0o600)
    return userspace


def update_init(data, pin):
    start = data.index(b"\t\t\t# V4 single-BOOT:")
    end = data.index(b"\t\t\tfor m in dev proc sys;", start)
    # PID 1 starts only after the staging tree is complete. Publish units last.
    hook = """\t\t\t# Private BOOT runtime. Never start a partially extracted stack.
\t\t\tif [ -d /newroot/run ] && [ ! -L /newroot/run ] &&
\t\t\t   echo "@PIN@  /a22x-runtime.cpio.xz" | sha256sum -c - >/dev/null &&
\t\t\t   mount -t tmpfs -o mode=0755,nosuid,nodev tmpfs /newroot/run; then
\t\t\t\t( set -o pipefail
\t\t\t\t  cd /newroot/run && mkdir -m 0700 .a22x-stage &&
\t\t\t\t  cd .a22x-stage && { xzcat /a22x-runtime.cpio.xz | cpio -idmu; } &&
\t\t\t\t  test -s run/a22x/platform.json &&
\t\t\t\t  mv run/a22x ../a22x &&
\t\t\t\t  mv run/systemd ../systemd
\t\t\t\t) || msg "A22x runtime unpack failed, units unavailable"
\t\t\telse
\t\t\t\tmsg "A22x runtime integrity or tmpfs failure"
\t\t\tfi
""".replace("@PIN@", pin).encode("ascii")
    result = data[:start] + hook + data[end:]
    subprocess.run(["/bin/sh", "-n"], input=result, check=True)
    return result


def rollback_inputs(tree):
    """Keep local digests in memory. Never publish per-device hashes."""
    required = {RUN + name for name in (
        rt.GUARD, rt.BINDING, rt.KERNEL_SET, *p.MEDIA, "conn/bt_addr",
        "lib/a22x-modem/runtime.params", "lib/a22x-modem/c19_pair.so",
        rt.GROUP + "/runtime.ko", rt.GROUP + "/runtime-good.ko")}
    items = {name: p.digest(entry.data) for name, entry in tree.items()
             if stat.S_ISREG(entry.mode) and (name in required or name.endswith(".ko")
             or name.startswith(RUN + rt.GROUP + "/") and name != TRIAL)}
    p.need(required.issubset(items), "missing-rollback-input")
    return items


def verify_rollback_abi(base, candidate, inputs, tree):
    # Only the length of the new ramdisk and the Android v2 boot ID may change.
    def fixed(header):
        return header[:16] + header[20:576] + header[608:]

    p.need(fixed(base.header) == fixed(candidate.header)
           and base.kernel == candidate.kernel and base.dtb == candidate.dtb, "changed-platform")
    p.need(rollback_inputs(tree) == inputs, "changed-rollback-input")
    contract = p.decode(tree[rt.PLATFORM].data)
    p.need((contract["release"], contract["build"], contract["uapi"]) ==
           (rt.COMPATIBLE, rt.BUILD, p.ABI), "changed-rollback-abi")
    return {"scope": "kernel-dtb-modules-bound-inputs", "state_migration": "NOT_RUN",
            "physical": "NOT_RUN", "status": "OFFLINE_PASS",
            "identical_modules": sum(name.endswith(".ko") for name in inputs)}


def build(raw, src, limit, ofono=False, *, pair=None, native_default=False, nr_module=None):
    boot, rd, tree = parse_proto(raw)
    inputs = rollback_inputs(tree)
    if nr_module is not None:
        import nr_module as nr
        p.need(pair is not None, "nr-requires-paired-userspace")
        options = dict(run=RUN, launcher=LAUNCHER, trial=TRIAL, replace=replace_once, add=add)
        inputs = nr.stage(tree, nr_module, inputs, **options)
    userspace = compose(tree, src, ofono, pair=pair, native_default=native_default)
    if nr_module is not None:
        p.need(userspace.version == nr.COMPATIBLE_VERSION, "nr-incompatible-pair")
        nr.pin_runtime(tree, **options)
    interpreters = audit_scripts(tree)
    archive = pack_newc(tree)
    p.need(unpack_newc(archive) == tree, "archive-integrity")
    packed = lzma.compress(archive, format=lzma.FORMAT_XZ, check=lzma.CHECK_CRC32, preset=9)
    p.need(lzma.decompress(packed) == archive, "xz-integrity")
    add(rd, ARCHIVE, packed, 0o600)
    add(rd, "init", update_init(rd["init"].data, p.digest(packed)), 0o755)
    out = boot.replace_ramdisk(rd, limit)
    result = Boot.parse(out)
    verified = unpack_newc(gzip.decompress(result.ramdisk))
    p.need(verified == rd and unpack_newc(lzma.decompress(verified[ARCHIVE].data)) == tree,
           "image-roundtrip")
    rollback = verify_rollback_abi(boot, result, inputs, tree)
    if nr_module is not None:
        rollback.update(scope="kernel-dtb-reserve-bound-inputs", primary=nr.PRIMARY,
                        primary_build_id=nr.BUILD_ID, prior_primary=rt.PRIMARY,
                        identical_modules=rollback["identical_modules"] - 1)
    info = {"schema": "a22x-private-build-v1", "evidence": "OFFLINE_PASS", "physical": "NOT_RUN",
            "device_bound": True, "public_release": False, "baseline": BASE, "sha256": p.digest(out),
            "partition_bytes": limit, "image_bytes": len(out), "remaining_bytes": limit - len(out),
            "header_page": len(result.header), "kernel": len(result.kernel), "dtb": len(result.dtb),
            "ramdisk_gzip": len(result.ramdisk), "runtime_cpio": len(archive), "runtime_xz": len(packed),
            "runtime_entries": len(tree), "userspace_files": len(userspace.files),
            "userspace_bytes": sum(map(len, userspace.files.values())),
            "userspace_manifest": p.digest(userspace.manifest),
            "modemd": p.digest(userspace.files[p.DAEMON]),
            "sim2": p.digest(userspace.files["lib/a22x-d17-auto-v1/lib/sim2_profile.py"]),
            "ofono": p.digest(userspace.files["lib/a22x-modem/a22x-ofono.py"]),
            "ofono_enabled": ofono, "uapi": p.ABI, "interpreters": interpreters,
            "rollback_abi": rollback}
    if pair is not None:
        info.update(version=userspace.version, sim=p.record(userspace.files[common.SIM]),
                    ofono_component=p.digest(tree[RUN+p.NATIVE_MANIFEST].data),
                    ofono_owner=p.record(tree[RUN+p.NATIVE_BINARY].data),
                    ofono_native_default=native_default, ofono_native_autostart=False)
    return out, info


def write_private(path, raw):
    # Require a fresh private destination outside the worktree.
    parent = path.parent.resolve(strict=True)
    st = parent.lstat()
    p.need(not parent.is_relative_to(HERE.parents[2]) and parent.name == "private"
           and st.st_uid == os.geteuid() and stat.S_IMODE(st.st_mode) == 0o700,
           "private-directory-required")
    p.need(path.name.endswith(".img"), "image-path")
    fd = os.open(parent/path.name, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "wb") as f:
        f.write(raw)
        f.flush()
        os.fsync(f.fileno())
    p.need((parent/path.name).read_bytes() == raw, "image-readback")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("proto5", type=Path)
    parser.add_argument("--userspace-root", type=Path, default=DEFAULT_SRC)
    parser.add_argument("--partition-bytes", type=int, required=True)
    parser.add_argument("--standalone", action="store_true", required=True)
    parser.add_argument("--ofono", action="store_true")
    parser.add_argument("--paired-root", type=Path)
    parser.add_argument("--manifest-sha256")
    parser.add_argument("--ofono-native-sha256")
    parser.add_argument("--ofono-native-default", action="store_true",
                        help="select the component in the BOOT default, no automatic start")
    parser.add_argument("--private-output", type=Path)
    parser.add_argument("--sim2-nr-module", type=Path,
                        help="include the pinned n085 module for the .7 private pair")
    args = parser.parse_args()
    st = args.proto5.lstat()
    p.need(stat.S_ISREG(st.st_mode) and st.st_size == 31178752 and st.st_nlink == 1
           and not st.st_mode & 0o077 and st.st_uid == os.geteuid(), "wrong-base-file")
    pair = (args.paired_root, args.manifest_sha256, args.ofono_native_sha256)
    p.need(all(pair) or all(x is None for x in pair), "incomplete-pair")
    out, info = build(args.proto5.read_bytes(), args.userspace_root, args.partition_bytes, args.ofono,
                      pair=pair if all(pair) else None, native_default=args.ofono_native_default,
                      nr_module=args.sim2_nr_module)
    if args.private_output:
        write_private(args.private_output, out)
    print(json.dumps(info, sort_keys=True, indent=2))


if __name__ == "__main__":
    try:
        main()
    except p.Refused as error:
        sys.exit(f"BOOT refused: {error}")
