#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Passive standalone Debian ARM64 staging for the portable Rust SIM CLI."""
import argparse
import os
from pathlib import Path
import stat
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import payload as p

NAME = "a22x-sim-native"
VERSION = "0.1.1"
RELEASE = VERSION + "-1~debian13"
SOURCE = "e704c2b8dcd3f7fdaf50ac966489b55db5c6e137"
BINARY = "a22x-sim"
ROOT = Path("usr/lib") / NAME / VERSION
DOC = Path("usr/share/doc") / NAME
MANIFEST = ROOT / "component.json"
PINS = {
    BINARY: "f42c38edad608c39d0194b9ead057320102a426dcd49629a830a3ee3ac8c6ff1",
    "Cargo.lock": "2bf7d316c4aeddfeccd543014da888e3740678dbce02f33f96bc7dea65cf5dbe",
    "LICENSE": "ef277063838b80076d1890232792757220e0d956793a8bad8841b670c67e6904",
    "libc-0.2.191.LICENSE-MIT": "123a331b5dbf04c30097fa43b8f858bc85df671fe776de498d01f3d6b7c1f69e",
}
DEPENDS = ("libc6 (>= 2.34)", "libgcc-s1 (>= 4.2)")
README = """# Неактивний компонент SIM

Цей архів містить перевірений ARM64 ELF для складання цілісного набору
a22x-modem-userspace. У ньому немає юніта, глобальної команди, параметра
вибору або даних конкретної SIM. Його встановлення і вилучення не змінюють
поточний колектор. У наборі v1 відповідний шлях становить bin/a22x-sim.
Заміна окремого файла у вибраному знімку неприпустима. Потрібно сформувати
новий маніфест цілого набору і явно вибрати його для наступного запуску.

Для перевірки завантажувача придатні --version і --help. Вони не запускають
збирання стану. Активний режим --collect призначений для сумісної служби.
""".encode()


def check_binary(raw):
    p.need(p.digest(raw) == PINS[BINARY] and len(raw) == 398152, "wrong-sim-digest")
    p.check_arm64(raw, "wrong-sim-elf")


def contents(source, owner):
    values = {}
    for name, expected in PINS.items():
        raw = p.read(source, name, owner=owner, limit=1 << 20)
        p.need(p.digest(raw) == expected, "wrong-sim-input")
        values[name] = raw
    elf = values[BINARY]
    check_binary(elf)
    manifest = p.canonical({
        "schema": "a22x-sim-component-v1", "component": NAME, "version": VERSION,
        "architecture": "arm64", "entry": BINARY, "files": {BINARY: p.record(elf)},
        "source_commit": SOURCE, "cargo_lock_sha256": PINS["Cargo.lock"],
        "payload_path": p.SIM, "automatic_activation": False,
        "physical_card_confirmation": None,
    })
    notice = (b"A22x SIM collector\n\n" + values["LICENSE"] +
              b"\n\nRust crate libc 0.2.191, MIT option\n\n" + values["libc-0.2.191.LICENSE-MIT"])
    return {ROOT / BINARY: elf, MANIFEST: manifest, DOC / "copyright": notice,
            DOC / "README.uk.md": README}


def control(size):
    return f"""Package: {NAME}
Version: {RELEASE}
Architecture: arm64
Maintainer: Dodaskot
Installed-Size: {size}
Depends: {', '.join(DEPENDS)}
Section: comm
Priority: optional
Description: Standalone A22x Rust SIM CLI component for verified payload assembly
 Stages a passive versioned ARM64 executable and manifest for a future build.
 No running service, runtime selection or persistent SIM data is changed.
""".encode("ascii")


def package(source, folder, *, owner, create=False):
    data = contents(source, owner)
    dirs = {d for name in data for d in name.parents if d != Path(".")}
    size = len(dirs) + sum((len(content)+1023)//1024 for content in data.values())
    entries = {**data, Path("DEBIAN/control"): control(size)}
    dirs.add(Path("DEBIAN"))
    modes = {name: 0o755 if name == ROOT / BINARY else 0o644 for name in entries}
    if create:
        folder.mkdir(mode=0o755)
        for directory in sorted(dirs):
            (folder / directory).mkdir(mode=0o755)
            (folder / directory).chmod(0o755)
        for name, content in entries.items():
            with (folder / name).open("xb") as file:
                file.write(content)
                os.fchmod(file.fileno(), modes[name])
    p.metadata(folder.lstat(), owner, True)
    p.need({q.relative_to(folder) for q in folder.rglob("*")} == dirs | set(entries),
           "non-passive-sim-component")
    for name in sorted(dirs | set(entries)):
        st = (folder / name).lstat()
        p.metadata(st, owner, name in dirs)
        p.need(stat.S_IMODE(st.st_mode) == modes.get(name, 0o755), "sim-component-mode")
        if name in entries:
            p.need(p.read(folder, str(name), owner=owner, limit=1 << 20) == entries[name],
                   "changed-sim-component")
    return {"package": f"{NAME}_{RELEASE}_arm64.deb", "version": RELEASE,
            "component_sha256": p.digest(data[MANIFEST]), "binary_sha256": PINS[BINARY],
            "files": len(data), "automatic_activation": False}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("stage", "verify"))
    parser.add_argument("inputs", type=Path)
    parser.add_argument("folder", type=Path)
    args = parser.parse_args()
    try:
        result = package(args.inputs, args.folder, owner=os.geteuid(),
                         create=args.command == "stage")
    except (OSError, p.Refused) as exc:
        reason = str(exc) if isinstance(exc, p.Refused) else "sim-component-io"
        print("REFUSED", reason, file=sys.stderr)
        raise SystemExit(1)
    sys.stdout.buffer.write(p.canonical(result))
