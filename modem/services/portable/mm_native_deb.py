#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Build a passive ARM64 manager component for explicit future selection only."""
import argparse
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import component_deb as passive
import payload as p

NAME = p.MM_PACKAGE
VERSION = p.MM_RELEASE
ROOT = Path("usr/lib/a22x")
PROGRAM = ROOT / p.MM_BINARY
MANIFEST = ROOT / p.MM_DESCRIPTOR
DOC = Path("usr/share/doc") / NAME
FILES = {PROGRAM, MANIFEST, DOC / "copyright", DOC / "README.uk.md"}
COMMIT = "75b5297eb7c1292786ba2fad80253894124a25c5"
PINS = {
    "a22x-modemd": "0c55a7c24e9ff9b25b50dd82f2df01b85bdd0c1d0bc1c338a6b4bd773f3a2678",
    "Cargo.lock": "ac4202cc291c335618cb058ada981b990503229eb7b74e2187c42ece45a83a1e",
    "GPL-2.0-or-later.txt": "aaf135472f81c5b4a0dca9367e5bb5e9750032b5bebe5442b36e4c0a47430df3",
    "LICENSE": "ef277063838b80076d1890232792757220e0d956793a8bad8841b670c67e6904",
    "dbus-0.9.12.LICENSE-MIT": "de3911c2d98c8bd2d701ee721347053d9b55995a11f9a8c955e44d3ca1b376bf",
    "libdbus-sys-0.2.7.LICENSE-MIT": "de3911c2d98c8bd2d701ee721347053d9b55995a11f9a8c955e44d3ca1b376bf",
    "libc-0.2.191.LICENSE-MIT": "123a331b5dbf04c30097fa43b8f858bc85df671fe776de498d01f3d6b7c1f69e",
}
DEPENDS = ("libc6 (>= 2.34)", "libdbus-1-3 (>= 1.10)", "libgcc-s1 (>= 4.2)")
README = """# Експериментальний Rust ModemManager

Встановлення додає тільки пасивний компонент. Системна служба, політика,
вибір постачальника та робочий стан залишаються без змін.

Потрібні сумісні BOOT та a22x-modem-userspace з маніфестом a22x-userspace-v2.
Випущений селектор 0.2.1+rust.5 не підтримує новий вибір. До переходу збережіть
перевірену копію старого вибору і відповідні пакети. Спочатку випробуйте новий
BOOT з попереднім Python. Новий профіль вимагає вимкненого oFono, точних
SHA-256 обох маніфестів та явного підтвердження зміни наступного запуску.
Звірте звіт next_boot.py --dry-run, стан служб та відсутність незавершених дій.
Роботу реального обладнання не підтверджено. Не використовуйте цей випуск для
повсякденного зв'язку.

Єдина служба a22x-modemd.service запускає лише перевірений знімок після
перезапуску системи. Не запускайте ELF з каталогу пакета. Після помилки
автоматичний повтор заборонений. Для повернення спершу зупиніть прийняття
нових дій та підтвердьте завершення попередніх. За наявності будь-якого
pending.* відкат блокується. Не вилучайте записи журналу. Після перевіреного
завершення служби відновіть попередній вибір наступного запуску через
перевірений план. Вилучати компонент можна лише після підтвердження окремого
запуску з Python і відсутності очікуваного вибору Rust.
""".encode()


def control(size):
    return f"""Package: {NAME}
Version: {VERSION}
Architecture: arm64
Maintainer: Dodaskot
Installed-Size: {size}
Depends: {', '.join(DEPENDS)}
Section: comm
Priority: optional
Description: Passive A22x ModemManager component for an explicit next boot
 Stages a separately verifiable manager for a compatible userspace-v2 selection.
 Activation requires support in the boot selector and an explicit digest.
 No system unit, bus policy, maintainer script or preference is installed.
""".encode("ascii")


def stage_data(folder, owner):
    data = {}
    for key, pin in PINS.items():
        raw = p.read(folder, key, owner=owner, limit=1 << 20)
        p.need(p.digest(raw) == pin, "unqualified-mm-input")
        data[key] = raw
    binary = data["a22x-modemd"]
    p.need(len(binary) == 988136, "wrong-mm-elf")
    descriptor = p.mm_descriptor(binary, COMMIT, PINS["Cargo.lock"])
    p.need(data["dbus-0.9.12.LICENSE-MIT"] == data["libdbus-sys-0.2.7.LICENSE-MIT"],
           "different-mit-notices")
    notice = (b"A22x ModemManager native\nLicense: GPL-2.0-or-later\n\n" +
              data["GPL-2.0-or-later.txt"] + b"\n\nAdditional source notices\n" +
              data["LICENSE"] + b"\n\nRust crates dbus 0.9.12 and libdbus-sys 0.2.7, MIT option\n\n" +
              data["dbus-0.9.12.LICENSE-MIT"] + b"\n\nRust crate libc 0.2.191, MIT option\n\n" +
              data["libc-0.2.191.LICENSE-MIT"])
    return {PROGRAM: binary, MANIFEST: descriptor, DOC / "copyright": notice,
            DOC / "README.uk.md": README}


def package(source, folder, *, owner, create=False):
    values = stage_data(source, owner)
    p.need(set(values) == FILES, "unexpected-mm-inventory")
    passive.verify(folder, *passive.layout(values, PROGRAM, control), owner=owner, create=create)
    pin = p.digest(values[MANIFEST])
    p.native_mm(folder / ROOT, pin, owner=owner)
    return {"package": f"{NAME}_{VERSION}_arm64.deb", "version": VERSION, "component_sha256": pin,
            "binary_sha256": p.digest(values[PROGRAM]), "files": len(values),
            "source_commit": COMMIT, "automatic_activation": False}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("stage", "verify"))
    parser.add_argument("inputs", type=Path)
    parser.add_argument("tree", type=Path)
    args = parser.parse_args()
    try:
        result = package(args.inputs, args.tree, owner=os.geteuid(), create=args.command == "stage")
    except (OSError, p.Refused) as exc:
        print("REFUSED", str(exc) if isinstance(exc, p.Refused) else "component-io", file=sys.stderr)
        raise SystemExit(1)
    sys.stdout.buffer.write(p.canonical(result))
