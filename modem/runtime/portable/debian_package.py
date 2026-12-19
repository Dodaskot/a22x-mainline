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
from typing import NamedTuple

sys.path.insert(0, str(Path(__file__).resolve().parent))
import payload as p

NAME = "a22x-modem-userspace"
PREFIX = Path("usr/lib/a22x")
DOCS = Path("usr/share/doc") / NAME
DOCUMENTS = ("README", "API.uk.md")
AUTHORITY_DOCUMENTS = DOCUMENTS + ("ModemAuthority1.uk.md", "examples/mm_lines.py")
NATIVE_DOCUMENTS = AUTHORITY_DOCUMENTS + ("copyright",)
BUNDLE_DOCUMENTS = NATIVE_DOCUMENTS + ("PROFILES.uk.md",)
BUNDLE_VERSION = "0.2.1+rust.8"
BUNDLE_PIN = "c329ecbbed3d23d80c3e95eb2803b601233139436b2a339240981704873d2b6d"
BUNDLE_MM = "42a8485d9d3f41e5f32f40aafabe266c38fd77419ae08f91cb97c749ef09b6b8"
BUNDLE_OFONO = "f09d69e786128cc84f3cb953f185bbd5bb31856f392f474d1e3a2f67d209edd9"
BUNDLE9_VERSION = "0.2.1+rust.9"
BUNDLE10_VERSION = "0.2.1+rust.10"
BUNDLE11_VERSION = "0.2.1+rust.11"
BUNDLE12_VERSION = "0.2.1+rust.12"


class Bundle(NamedTuple):
    manifest: str
    ofono: str
    mm: str
    mm_version: str


# The component pins are independent of the 34-file manifest. Keep every
# qualified combination explicit, including the preceding rollback target.
BUNDLES = {
    BUNDLE_VERSION: Bundle(BUNDLE_PIN, BUNDLE_OFONO, BUNDLE_MM, p.MM_RADIO),
    BUNDLE9_VERSION: Bundle(
        "a4cbd1dd74207ee108712560bc8989bea972e74d8ed7bcbf755056d07ae075fe",
        "66207f59946123cbffd8a600ec217c9d8309663c5f25be10cea31e392c070a65",
        "f7086491399272b921eb63f68a28082bccc91613a09a122d3260290e0eda1c09",
        p.MM_USSD,
    ),
}
BUNDLES[BUNDLE10_VERSION] = BUNDLES[BUNDLE9_VERSION]._replace(
    manifest="aa54d08bc29c00191d592e4054ecfd8b6a9e40a15fd56f8da2b931542af1fd8c")
BUNDLES[BUNDLE11_VERSION] = BUNDLES[BUNDLE10_VERSION]._replace(
    manifest="04b4ea96fc71bca57c9583ccefde894b87e607745ce5e36c0f9a9e25639645e6",
    ofono="2123286d1444ef588c5c65853be801ff55ecf419335d8aa8b72f08f06dfd8e16")
BUNDLES[BUNDLE12_VERSION] = BUNDLES[BUNDLE11_VERSION]._replace(
    manifest="2c7adc7ad03109ff6bc5b01bc785cd315d0b9e85767d1686417d0a640cd39b03",
    mm="aa34a9ecf837e91299d80c670769dd960ef8c52ca3c497a7c7650e42155df360",
    mm_version=p.MM_08)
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


def data_modes(documents=DOCUMENTS, *, native=False, schema=p.SCHEMA, bundle=False):
    needs_licenses = native or schema == p.SCHEMA_V2
    if bundle:
        p.need(native and schema == p.SCHEMA_V2 and documents == BUNDLE_DOCUMENTS, "wrong-bundle-layout")
    else:
        p.need(documents == NATIVE_DOCUMENTS if needs_licenses else documents in DOCUMENT_SETS,
               "unlisted-document-set")
    entries = {PREFIX / name: p.mode(name) for name in p.inventory(schema)}
    if native:
        entries.update({PREFIX / name: p.mode(name) for name in p.NATIVE_FILES})
    if bundle:
        entries.update({PREFIX / name: p.mode(name) for name in p.MM_FILES})
    entries[PREFIX / p.MANIFEST] = 0o644
    entries.update({DOCS / name: 0o644 for name in documents})
    return entries


def inventory(root, *, built, owner, native=False, schema=p.SCHEMA, bundle=False):
    p.metadata(root.lstat(), owner, True)
    paths = {q.relative_to(root) for q in root.rglob("*")}
    # Accept either complete documentation generation. No catch-all examples
    # folder, executable docs, extra paths, or partial interface descriptions.
    sets = (NATIVE_DOCUMENTS,) if native or schema == p.SCHEMA_V2 else DOCUMENT_SETS
    for documents in ((BUNDLE_DOCUMENTS,) if bundle else sets):
        entries = data_modes(documents, native=native, schema=schema, bundle=bundle)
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


def control(ver, installed_kib, *, native=False, schema=p.SCHEMA, bundle=False):
    p.inventory(schema)
    # The independent MM package owns the same two paths. Never replace it
    # implicitly or claim to provide the distribution's ModemManager service.
    conflicts = f"Conflicts: {p.MM_PACKAGE}\n" if bundle else ""
    dependencies = DEPENDENCIES + (V2_DEPENDENCIES if schema == p.SCHEMA_V2
                                    else NATIVE_DEPENDENCIES if native else ())
    return f"""Package: {NAME}
Version: {ver}
Architecture: arm64
Maintainer: Dodaskot
Installed-Size: {installed_kib}
Depends: {', '.join(dependencies)}
{conflicts}Section: comm
Priority: optional
Description: A22x dual-SIM modem userspace for a compatible BOOT
 Stages a passive runtime candidate. Installing the package changes no
 provider, unit, D-Bus policy, runtime preference or persistent user state.
""".encode("ascii")


def check(root, pin, target, *, owner, create=False, ofono_native_sha256=None,
          mm_native_sha256=None):
    """Check all package data, the exact control file and the external manifest pin."""
    native = ofono_native_sha256 is not None
    raw = p.read(root, str(PREFIX / p.MANIFEST), owner=owner, limit=32768)
    p.need(p.digest(raw) == pin, "manifest-digest")
    manifest = p.decode(raw)
    schema = manifest.get("schema")
    p.need(p.valid_version(manifest.get("version")), "invalid-version")
    profile = BUNDLES.get(manifest["version"])
    bundle = profile is not None
    if bundle:
        p.need((pin, ofono_native_sha256, mm_native_sha256) ==
               (profile.manifest, profile.ofono, profile.mm), "wrong-bundle-pins")
    else:
        p.need(mm_native_sha256 is None, "unexpected-bundled-manager")
    size = inventory(root, built=not create, owner=owner, native=native, schema=schema, bundle=bundle)
    image = p.verify(root / PREFIX, pin, owner=owner)
    p.need(image.schema == schema, "staging-changed")
    if native or schema == p.SCHEMA_V2:
        p.need(target == "debian13", "native-debian13-required")
        p.check_arm64(image.files[p.SIM], "wrong-sim-elf")
    if native:
        p.native_ofono(root / PREFIX, ofono_native_sha256, owner=owner)
    if profile is not None:
        component = p.native_mm(root / PREFIX, profile.mm, owner=owner, inbox=True, data=True)
        p.need(p.decode(component[p.MM_DESCRIPTOR])["version"] == profile.mm_version, "wrong-bundle-manager")
    ver = version(image.version, target)
    expected = control(ver, size, native=native, schema=schema, bundle=bundle)
    if create:
        (root / "DEBIAN").mkdir(mode=0o755)
        (root / "DEBIAN").chmod(0o755)
        with (root / "DEBIAN/control").open("xb") as out:
            os.fchmod(out.fileno(), 0o644)
            out.write(expected)
        p.need(inventory(root, built=True, owner=owner, native=native, schema=schema, bundle=bundle) == size,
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
    parser.add_argument("--mm-native-sha256")
    args = parser.parse_args()
    print(check(args.root, args.manifest_sha256, args.target,
                owner=os.geteuid(), create=args.command == "control",
                ofono_native_sha256=args.ofono_native_sha256,
                mm_native_sha256=args.mm_native_sha256))


if __name__ == "__main__":
    main()
