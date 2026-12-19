#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Stage and verify the opt-in Rust oFono package. Never install or start it."""
import argparse
import os
from pathlib import Path
import stat
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import payload as p

NAME = "a22x-ofono-native"
VERSION = "0.1.0"
RELEASE = VERSION + "-1~debian13"
REVISION = "363f2bd3c1e145afe84e6d0e9561620e7545db4a"
BINARY = "a22x-ofono-owner"
TEMPLATE = "a22x-ofono-native.service.in"
ROOT = Path("usr/lib") / NAME / VERSION
DOC = Path("usr/share/doc") / NAME
EXAMPLE = DOC / "examples" / TEMPLATE
MANIFEST = ROOT / "component.json"
# The qualified input set is independent of the Python userspace release.
# Replacing an adapter requires another explicit review of all these pins.
PINS = {
    BINARY: "ff9acf70f716cda1204d7ccd23c9450d58ee69869b9d47d95867b4d00821c023",
    TEMPLATE: "3a097584073ccfebb67717ffc1ff57776eb6750ded3858d4953a119bfcb792c3",
    "Cargo.lock": "2bf7d316c4aeddfeccd543014da888e3740678dbce02f33f96bc7dea65cf5dbe",
    "LICENSE": "ef277063838b80076d1890232792757220e0d956793a8bad8841b670c67e6904",
    "dbus-0.9.12.LICENSE-MIT": "de3911c2d98c8bd2d701ee721347053d9b55995a11f9a8c955e44d3ca1b376bf",
    "libdbus-sys-0.2.7.LICENSE-MIT": "de3911c2d98c8bd2d701ee721347053d9b55995a11f9a8c955e44d3ca1b376bf",
    "libc-0.2.191.LICENSE-MIT": "123a331b5dbf04c30097fa43b8f858bc85df671fe776de498d01f3d6b7c1f69e",
}
DEPENDS = ("libc6 (>= 2.34)", "libdbus-1-3 (>= 1.10)", "libgcc-s1 (>= 4.2)")
README = """# Неактивний компонент oFono

Цей пакет містить один адаптер Rust над наявним ModemManager. Він не встановлює
активних служб, політик шини або маркерів запуску. Приклад у examples є лише
документацією. Не копіювати його до каталогів systemd вручну.

Для запуску потрібні підтримка вибору адаптера з боку BOOT, сумісний власник
org.freedesktop.ModemManager1 з org.a22x.ModemAuthority1 версії 1, підтверджене
покоління кожної лінії та явний дозвіл на цей компонент. Чинний a22x-userspace-v1
запускає Python. Встановлення цього архіву не змінює його вибір.

У майбутньому сумісному комплекті дозволено лише одного власника org.ofono.
Необхідний попередній узгоджений перехід до Python перед видаленням активного
адаптера. Невизначений результат запиту не дозволяє його автоматичний повтор.
Вилучення неактивного пакета повертає початкову відсутність його файлів.
Попередню версію зберігати окремо разом із її перевіреним хешем.
""".encode()


def component(binary):
    return p.canonical({
        "schema": "a22x-ofono-component-v1", "component": NAME, "version": VERSION,
        "architecture": "arm64", "entry": BINARY, "files": {BINARY: p.record(binary)},
        "source_commit": REVISION, "cargo_lock_sha256": PINS["Cargo.lock"],
        "requires": {"manager": "org.freedesktop.ModemManager1",
                     "authority": "org.a22x.ModemAuthority1", "authority_version": 1,
                     "only_provider": "org.ofono", "explicit_selection": True},
        "automatic_activation": False, "selectable_by_userspace_v1": False,
    })


def inputs(folder, owner):
    values = {}
    for name, digest in PINS.items():
        raw = p.read(folder, name, owner=owner, limit=1 << 20)
        p.need(p.digest(raw) == digest, "wrong-component-input")
        values[name] = raw
    binary = values[BINARY]
    p.need(len(binary) == 856920 and binary[:6] == b"\x7fELF\x02\x01"
           and binary[16:20] == b"\x03\x00\xb7\x00", "wrong-arm64-component")
    p.need(values["dbus-0.9.12.LICENSE-MIT"] == values["libdbus-sys-0.2.7.LICENSE-MIT"],
           "different-mit-notices")
    copyright_text = (b"A22x oFono owner\n\n" + values["LICENSE"] +
                      b"\n\nRust crates dbus 0.9.12 and libdbus-sys 0.2.7, MIT option\n\n" +
                      values["dbus-0.9.12.LICENSE-MIT"] +
                      b"\n\nRust crate libc 0.2.191, MIT option\n\n" +
                      values["libc-0.2.191.LICENSE-MIT"])
    return {ROOT / BINARY: binary, MANIFEST: component(binary), EXAMPLE: values[TEMPLATE],
            DOC / "copyright": copyright_text, DOC / "README.uk.md": README}


def control(version, installed):
    return f"""Package: {NAME}
Version: {version}
Architecture: arm64
Maintainer: Dodaskot
Installed-Size: {installed}
Depends: {', '.join(DEPENDS)}
Section: comm
Priority: optional
Description: Optional A22x Rust oFono adapter for a compatible selector
 Stages one passive ARM64 component for an existing ModemManager authority.
 An explicitly compatible BOOT selector is required for activation.
 No provider, system service or runtime preference is installed or modified.
""".encode("ascii")


def layout(data, *, prerelease=False):
    p.need(set(data) == {ROOT / BINARY, MANIFEST, EXAMPLE, DOC / "copyright",
                         DOC / "README.uk.md"}, "component-inventory")
    version = RELEASE + ("~rc1" if prerelease else "")
    dirs = {d for f in data for d in f.parents if d != Path(".")}
    size = len(dirs) + sum((len(content)+1023)//1024 for content in data.values())
    entries = {**data, Path("DEBIAN/control"): control(version, size)}
    dirs.add(Path("DEBIAN"))
    modes = {f: 0o755 if f == ROOT / BINARY else 0o644 for f in entries}
    return version, entries, dirs, modes


def package(source, folder, *, owner, create=False, prerelease=False):
    data = inputs(source, owner)
    version, entries, dirs, modes = layout(data, prerelease=prerelease)
    if create:
        folder.mkdir(mode=0o755, exist_ok=False)
        for directory in sorted(dirs):
            (folder / directory).mkdir(mode=0o755)
            (folder / directory).chmod(0o755)
        for name, content in entries.items():
            with (folder / name).open("xb") as file:
                file.write(content)
                os.fchmod(file.fileno(), modes[name])
    p.metadata(folder.lstat(), owner, True)
    p.need({f.relative_to(folder) for f in folder.rglob("*")} == dirs | set(entries),
           "non-passive-component")
    for name in sorted(dirs | set(entries)):
        st = (folder / name).lstat()
        p.metadata(st, owner, name in dirs)
        p.need(stat.S_IMODE(st.st_mode) == modes.get(name, 0o755), "component-mode")
        if name in entries:
            p.need(p.read(folder, str(name), owner=owner, limit=1 << 20) == entries[name],
                   "changed-component")
    return {"package": f"{NAME}_{version}_arm64.deb", "version": version,
            "component_sha256": p.digest(data[MANIFEST]), "binary_sha256": PINS[BINARY],
            "files": len(data), "automatic_activation": False}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("stage", "verify"))
    parser.add_argument("inputs", type=Path)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--prerelease", action="store_true",
                        help="also allow an explicit 0.1.0 packaging RC for rollback tests")
    args = parser.parse_args()
    try:
        result = package(args.inputs, args.folder, owner=os.geteuid(),
                         create=args.command == "stage", prerelease=args.prerelease)
    except (OSError, p.Refused) as exc:
        print("REFUSED", str(exc) if isinstance(exc, p.Refused) else "component-io", file=sys.stderr)
        raise SystemExit(1)
    sys.stdout.buffer.write(p.canonical(result))
