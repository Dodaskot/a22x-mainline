#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Build controls and verify an unpacked passive A22x Debian package offline.

The same checks run before dpkg-deb --build and after --raw-extract into a
new, empty directory. No dpkg database, system service or active root access.
"""
import argparse
import os
from pathlib import Path
import stat
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import payload as p

NAME = "a22x-modem-userspace"
PREFIX = Path("usr/lib/a22x")
DOCS = Path("usr/share/doc") / NAME
DOCUMENTS = ("README", "API.uk.md")
AUTHORITY_DOCUMENTS = DOCUMENTS + ("ModemAuthority1.uk.md", "examples/mm_lines.py")
NATIVE_DOCUMENTS = AUTHORITY_DOCUMENTS + ("copyright",)
DOCUMENT_SETS = (DOCUMENTS, AUTHORITY_DOCUMENTS)
TARGETS = ("debian13", "mobian13", "ubuntu26.04")
REVISION = 4
NATIVE_DEPENDENCIES = ("libc6 (>= 2.34)", "libdbus-1-3 (>= 1.10)", "libgcc-s1 (>= 4.2)")
V2_DEPENDENCIES = ("libc6 (>= 2.39)", *NATIVE_DEPENDENCIES[1:])
DEPENDENCIES = (
    "python3-phonenumbers | libebook-contacts-1.2-4t64",
    "python3 (>= 3.12)", "python3-gi", "gir1.2-glib-2.0", "dbus", "network-manager",
    "mobile-broadband-provider-info", "systemd", "dash", "coreutils", "iproute2", "iptables", "procps", "kmod",
    "alsa-utils", "bluez", "pipewire", "pipewire-bin", "wireplumber",
    "libasound2t64 | libasound2", "libsbc1", "libsamplerate0",
    "libpipewire-0.3-0t64 | libpipewire-0.3-0",
)


def version(runtime_version, target):
    p.need(p.valid_version(runtime_version) and runtime_version[0].isdigit(), "debian-version")
    p.need(target in TARGETS, "unsupported-debian-target")
    return f"{runtime_version}-{REVISION}~{target}"


def data_modes(documents=DOCUMENTS, *, native=False, schema=p.SCHEMA):
    needs_licenses = native or schema == p.SCHEMA_V2
    p.need(documents == NATIVE_DOCUMENTS if needs_licenses else documents in DOCUMENT_SETS,
           "unlisted-document-set")
    entries = {PREFIX / name: p.mode(name) for name in p.inventory(schema)}
    if native:
        entries.update({PREFIX / name: p.mode(name) for name in p.NATIVE_FILES})
    entries[PREFIX / p.MANIFEST] = 0o644
    entries.update({DOCS / name: 0o644 for name in documents})
    return entries


def inventory(root, *, built, owner, native=False, schema=p.SCHEMA):
    p.metadata(root.lstat(), owner, True)
    paths = {q.relative_to(root) for q in root.rglob("*")}
    # Accept either complete documentation generation. No catch-all examples
    # folder, executable docs, extra paths, or partial interface descriptions.
    for documents in ((NATIVE_DOCUMENTS,) if native or schema == p.SCHEMA_V2 else DOCUMENT_SETS):
        entries = data_modes(documents, native=native, schema=schema)
        if built:
            entries[Path("DEBIAN/control")] = 0o644
        folders = {d for name in entries for d in name.parents if d != Path(".")}
        if paths == set(entries) | folders:
            break
    else:
        raise p.Refused("non-passive-debian-package")
    installed_kib = 0
    for name in paths:
        details = (root / name).lstat()
        p.metadata(details, owner, name in folders)
        p.need(stat.S_IMODE(details.st_mode) == entries.get(name, 0o755), "debian-member-mode")
        if name.parts[0] == "usr":
            installed_kib += 1 if name in folders else (details.st_size + 1023) // 1024
    for doc in documents:
        p.read(root, str(DOCS / doc), owner=owner, limit=1 << 20)
    return installed_kib


def control(ver, installed_kib, *, native=False, schema=p.SCHEMA):
    p.inventory(schema)
    dependencies = DEPENDENCIES + (V2_DEPENDENCIES if schema == p.SCHEMA_V2
                                    else NATIVE_DEPENDENCIES if native else ())
    return f"""Package: {NAME}
Version: {ver}
Architecture: arm64
Maintainer: Dodaskot
Installed-Size: {installed_kib}
Depends: {', '.join(dependencies)}
Section: comm
Priority: optional
Description: A22x dual-SIM modem userspace for a compatible BOOT
 Stages a passive runtime candidate. Installing the package changes no
 provider, unit, D-Bus policy, runtime preference or persistent user state.
""".encode("ascii")


def check(root, pin, target, *, owner, create=False, ofono_native_sha256=None):
    """Check all package data, the exact control file and the external manifest pin."""
    native = ofono_native_sha256 is not None
    raw = p.read(root, str(PREFIX / p.MANIFEST), owner=owner, limit=32768)
    p.need(p.digest(raw) == pin, "manifest-digest")
    schema = p.decode(raw).get("schema")
    size = inventory(root, built=not create, owner=owner, native=native, schema=schema)
    image = p.verify(root / PREFIX, pin, owner=owner)
    p.need(image.schema == schema, "staging-changed")
    if native or schema == p.SCHEMA_V2:
        p.need(target == "debian13", "native-debian13-required")
        p.check_arm64(image.files[p.SIM], "wrong-sim-elf")
    if native:
        p.native_ofono(root / PREFIX, ofono_native_sha256, owner=owner)
    ver = version(image.version, target)
    expected = control(ver, size, native=native, schema=schema)
    if create:
        (root / "DEBIAN").mkdir(mode=0o755)
        (root / "DEBIAN").chmod(0o755)
        with (root / "DEBIAN/control").open("xb") as out:
            os.fchmod(out.fileno(), 0o644)
            out.write(expected)
        p.need(inventory(root, built=True, owner=owner, native=native, schema=schema) == size,
               "staging-changed")
    actual = p.read(root, "DEBIAN/control", owner=owner, limit=4096)
    p.need(actual == expected, "wrong-debian-control")
    return f"{NAME}_{ver}_arm64.deb"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("control", "verify"))
    parser.add_argument("root", type=Path)
    parser.add_argument("manifest_sha256")
    parser.add_argument("target", choices=TARGETS)
    parser.add_argument("--ofono-native-sha256")
    args = parser.parse_args()
    print(check(args.root, args.manifest_sha256, args.target,
                owner=os.geteuid(), create=args.command == "control",
                ofono_native_sha256=args.ofono_native_sha256))


if __name__ == "__main__":
    main()
