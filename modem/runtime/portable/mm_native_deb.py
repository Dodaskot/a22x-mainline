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
EXTRA = {
    p.MM_AUDIO: ("f820a60b5d1028dab0772fbefe15ae70497d31ae",
                 "30ac4aae687ea69996ff0c3e43237797dc30dfa570ea7f06be4dff0486291ba4",
                 "1d21d9253b0983a5e9ec76ac4199c5cc39f31f7ec7251bc6832de1121bcd2eb1", 1119208),
    p.MM_INBOX: ("36898722d7742d4e90cddc0d25fcf69bb8ab1d86",
                 "781af502b7c0e1bb1643d528db1c88f3655c461cda219d2df044b62d14e8e9f6",
                 "21d2d8adde0a579b21735ca52fde41b0619ec0acceb9efcd7751f9cbec285a2c", 1381456),
    p.MM_DATA: ("fbdcf5511c9f92deb242696d081cc8149668240f",
                "7877e10a309f4c6fd3a5979fa299c7e6564eefa49fe587ecc3207c96621ac730",
                "b7f669cb1806747859dcc96aaa2ab6b0f38cde770bdd58d157f176194307f0e5", 1840208),
    p.MM_RADIO: ("5d991a3ef69949123add7ce7e484485dda19be80",
                 "eb88751478c922c9c367e3ebb06ed5ff7854e48fe1d0e21d72bc7eec9eb04eb7",
                 "34b5249885bc12be9c9444dfa6658a3182d72a385eea3964702c73ff4fff2a65", 1840208),
    p.MM_USSD: ("8d98f5ecdb9fc3fc99f5dce8f43f35f622583d7a",
                "ad0e1139bf95fd149e588061faf412067acf0bde4c667148454dc9cd75eaeeaa",
                "d9a067161a8ead5d72c769db870edf98f0ab9ffda542fc56160e2a35f5970537", 1840208),
    p.MM_08: ("93fa147929093b82ae80a479ab5363ef479d29a3",
              "5bac19db13b2bbedb03089f2eed8daccb297b043f0244cb3bd3ae6a630ce794e",
              "f4de9224d50e6fba7709f539066db3cf4e4cae4b413055f284175163270930f8", 2036816),
}
AUDIO_DEPENDS = ("libc6 (>= 2.39)", "libdbus-1-3 (>= 1.10)", "libgcc-s1 (>= 4.2)", "systemd")
DATA_DEPENDS = (*AUDIO_DEPENDS, "iproute2", "iptables", "mobile-broadband-provider-info")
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


def source_profile(version):
    if version == p.MM_VERSION:
        return COMMIT, PINS, 988136
    p.need(version in EXTRA, "unqualified-mm-version")
    commit, binary, lock, size = EXTRA[version]
    return commit, {**PINS, "a22x-modemd": binary, "Cargo.lock": lock}, size


def control(size, version=p.MM_VERSION):
    source_profile(version)
    dependencies = DATA_DEPENDS if version in p.MM_DATA_VERSIONS else (
        DEPENDS if version == p.MM_VERSION else AUDIO_DEPENDS)
    return f"""Package: {NAME}
Version: {p.MM_RELEASES[version]}
Architecture: arm64
Maintainer: Dodaskot
Installed-Size: {size}
Depends: {', '.join(dependencies)}
Section: comm
Priority: optional
Description: Passive A22x ModemManager component for an explicit next boot
 Stages a separately verifiable manager for a compatible userspace-v2 selection.
 Activation requires support in the boot selector and an explicit digest.
 No system unit, bus policy, maintainer script or preference is installed.
""".encode("ascii")


def stage_data(folder, owner, version=p.MM_VERSION):
    commit, pins, size = source_profile(version)
    data = {}
    for key, pin in pins.items():
        raw = p.read(folder, key, owner=owner, limit=p.MAX_FILE if key == "a22x-modemd" else 1 << 20)
        p.need(p.digest(raw) == pin, "unqualified-mm-input")
        data[key] = raw
    binary = data["a22x-modemd"]
    p.need(len(binary) == size, "wrong-mm-elf")
    descriptor = p.mm_descriptor(binary, commit, pins["Cargo.lock"], version=version)
    p.need(data["dbus-0.9.12.LICENSE-MIT"] == data["libdbus-sys-0.2.7.LICENSE-MIT"],
           "different-mit-notices")
    notice = (b"A22x ModemManager native\nLicense: GPL-2.0-or-later\n\n" +
              data["GPL-2.0-or-later.txt"] + b"\n\nAdditional source notices\n" +
              data["LICENSE"] + b"\n\nRust crates dbus 0.9.12 and libdbus-sys 0.2.7, MIT option\n\n" +
              data["dbus-0.9.12.LICENSE-MIT"] + b"\n\nRust crate libc 0.2.191, MIT option\n\n" +
              data["libc-0.2.191.LICENSE-MIT"])
    extra = b""
    if version != p.MM_VERSION:
        extra = ("\nДля цієї версії потрібні glibc 2.39, systemd-inhibit і перевірені "
                 "ELF голосу, вибору джерела HFP та моста HFP.\n").encode()
    if version == p.MM_INBOX:
        extra += ("\nВерсія 0.1.2 потребує окремого профілю служб і явного "
                  "mm_inbox_native=true. До відкату підтвердьте відсутність незавершених "
                  "записів обох власників. Не видаляйте журнали і файл блокування.\n").encode()
    if version in p.MM_DATA_VERSIONS:
        extra += (f"\nВерсія {version} потребує профілю mm-inbox-v2, двох явних полів "
                  "mm_inbox_native=true і mm_data_native=true та окремого SHA-256 компонента. "
                  "Для пакета дозволено лише fallback=refuse. Для відкату перевірте "
                  "завершення операцій та відсутність невизначених результатів. "
                  "Журнали зберігаються. Пакет не створює профілів і не запускає з’єднань.\n").encode()
    if version == p.MM_USSD:
        extra += ("\nВиробничий MM 0.1.5 працює без oFono. Для USSD він підтримує один "
                  "діалог CS. Наявність залежностей IMS у складі не вмикає USSI чи VoLTE. "
                  "Невизначений результат не дає дозволу повторювати дію.\n").encode()
    if version == p.MM_08:
        extra += ("\nДля Rust MM 0.1.8 потрібен селектор із підтримкою цієї версії. "
                  "Обов’язкове ofono=false. Не задавайте mm_cs_multi і mm_mode_read. "
                  "Без цих опцій керування парою викликів і читання режиму радіо "
                  "залишаються вимкненими. Запис режиму цим профілем не підтримується.\n").encode()
    return {PROGRAM: binary, MANIFEST: descriptor, DOC / "copyright": notice,
            DOC / "README.uk.md": README + extra}


def package(source, folder, *, owner, create=False, version=p.MM_VERSION):
    values = stage_data(source, owner, version)
    p.need(set(values) == FILES, "unexpected-mm-inventory")
    passive.verify(folder, *passive.layout(values, PROGRAM, lambda size: control(size, version)),
                   owner=owner, create=create)
    pin = p.digest(values[MANIFEST])
    p.native_mm(folder / ROOT, pin, owner=owner, inbox=version in p.MM_INBOX_VERSIONS,
                data=version in p.MM_DATA_VERSIONS)
    release = p.MM_RELEASES[version]
    return {"package": f"{NAME}_{release}_arm64.deb", "version": release, "component_sha256": pin,
            "binary_sha256": p.digest(values[PROGRAM]), "files": len(values),
            "source_commit": source_profile(version)[0], "automatic_activation": False}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("stage", "verify"))
    parser.add_argument("inputs", type=Path)
    parser.add_argument("tree", type=Path)
    parser.add_argument("--component-version", choices=(p.MM_VERSION, *EXTRA), default=p.MM_VERSION)
    args = parser.parse_args()
    try:
        result = package(args.inputs, args.tree, owner=os.geteuid(), create=args.command == "stage",
                         version=args.component_version)
    except (OSError, p.Refused) as exc:
        print("REFUSED", str(exc) if isinstance(exc, p.Refused) else "component-io", file=sys.stderr)
        raise SystemExit(1)
    sys.stdout.buffer.write(p.canonical(result))
