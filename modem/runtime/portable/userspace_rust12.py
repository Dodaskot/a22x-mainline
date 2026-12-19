#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Stage passive .12 from .11 with a pinned MM component and the existing oFono owner."""
import argparse
import ast
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import debian_package as deb
import payload as p
import mm_native_deb as mm
from userspace_rust8 import documents
import userspace_rust11 as previous

VERSION = deb.BUNDLE12_VERSION
PIN, COMPONENT, MANAGER, MM_VERSION = deb.BUNDLES[VERSION]
BASE = previous.VERSION
BASE_PIN = previous.PIN
NATIVE = "5bac19db13b2bbedb03089f2eed8daccb297b043f0244cb3bd3ae6a630ce794e"
ADAPTER = previous.ADAPTER
OWNER_VERSION = previous.OWNER_VERSION
PYTHON = "ca73792460b2c53162e54f474e03b60cf665c613c69a3c54f783ed99c6b84e20"
WATCHDOG = "26851423a280d16a9e8edc5b8367ba5e8cdafed637b675e9127b3dacdbdd2b83"
DOCS = {**previous.DOCS,
        "PROFILES.uk.md": "c196a7500c666c19f7134475af25a4b49615bf10aeeb9debaa53b06753d43587"}


def profile_guide(raw):
    """Update only the profile sections in the verified .11 operator guide."""
    p.need(p.digest(raw) == previous.DOCS["PROFILES.uk.md"], "wrong-source-guide")
    text = raw.decode("utf-8").replace(BASE, VERSION).replace(deb.BUNDLE10_VERSION, BASE)
    text = text.replace("пакет .10.", "пакет .11.").replace(BASE_PIN, PIN)
    text = text.replace(previous.MANAGER, MANAGER).replace("Rust MM 0.1.5", "Rust MM 0.1.8")
    text = text.replace("| Rust 0.1.5 | Вимкнено", "| Rust 0.1.8 | Вимкнено")
    start = text.index("У версії .11 оновлено")
    end = text.index("У виробничому Rust MM", start)
    text = text[:start] + """У версії .12 оновлено Python MM, a22x-sim2-kick і Rust MM.
Для переходу з .11 і повернення використовуйте засоби перевірки пакета .12.
Встановлення пакета не оновлює селектор у BOOT. Перед вибором Rust MM
переконайтеся, що селектор підтримує 0.1.8. Селектор .11 зберігає SAFE,
але не допускає цей компонент. Версію MM 0.1.7 відкликано через помилку
DTMF при переході виклику на утримання.

Rust oFono 0.1.6 і його опис збігаються з .11. Незавершений перехід блокує
зміну власника. Квитанція про прийняття команди не підтверджує зміни
стану виклику. Для повернення до Rust MM із .11 потрібні збережений опис
MM 0.1.5 і контрольна сума маніфесту .11.

Керування режимами мережі в цьому комплекті стосується Python MM.
Вибір Rust MM не дозволяє читання або запис режимів через модем.
CurrentModes=(0, 0) означає відсутність підтверджених значень.
Ознаки mm_mode_read і mm_cs_multi в цьому пакеті заборонені.

""" + text[end:]
    guide = text.encode("utf-8")
    p.need(p.digest(guide) == DOCS["PROFILES.uk.md"], "unqualified-profile-guide")
    return guide


def verify_planner(daemon, kick):
    """Match the D18 resolver's actual modes guard to the packaged ELF, without executing either."""
    digest = p.digest(kick)
    expected = ast.parse(f"""
if modes:
    if record['sha256'] != '{digest}':
        return ()
    return command + ('--preferred-modes',)
""").body[0]
    try:
        tree = ast.parse(daemon)
    except (SyntaxError, ValueError):
        raise p.Refused("invalid-planner-resolver") from None
    resolvers = [node for node in tree.body if isinstance(node, ast.FunctionDef)
                 and node.name == "_notification_command"]
    p.need(len(resolvers) == 1, "invalid-planner-resolver")
    guards = [node for node in ast.walk(resolvers[0]) if isinstance(node, ast.If)
              and isinstance(node.test, ast.Name) and node.test.id == "modes"]
    p.need(len(guards) == 1 and ast.dump(guards[0]) == ast.dump(expected), "wrong-planner-binding")


def verify(tree, *, owner, create=False):
    name = deb.check(tree, PIN, "debian13", owner=owner, create=create,
                     ofono_native_sha256=COMPONENT, mm_native_sha256=MANAGER)
    documents(tree, deb.DOCS, DOCS, owner)
    verify_planner(p.read(tree / deb.PREFIX, p.DAEMON, owner=owner),
                   p.read(tree / deb.PREFIX, p.KICK, owner=owner))
    return name


def manager_files(folder, owner):
    """Admit only the two preverified MM files, with no executable hooks."""
    p.metadata(folder.lstat(), owner, True)
    expected = {Path(key) for key in p.MM_FILES}
    expected |= {parent for key in expected for parent in key.parents if parent != Path(".")}
    p.need({q.relative_to(folder) for q in folder.rglob("*")} == expected,
           "unexpected-manager-file")
    files = p.native_mm(folder, MANAGER, owner=owner, inbox=True, data=True)
    source, pins, size = mm.source_profile(MM_VERSION)
    binary = files[p.MM_BINARY]
    p.need(MM_VERSION == p.MM_08 and len(binary) == size
           and p.digest(binary) == pins["a22x-modemd"] == NATIVE
           and files[p.MM_DESCRIPTOR] == p.mm_descriptor(
               binary, source, pins["Cargo.lock"], version=MM_VERSION), "wrong-mm-provenance")
    return files


def stage(base, replacements, manager_dir, tree, *, owner):
    previous.verify(base, owner=owner)
    root = base / deb.PREFIX
    old = p.verify(root, BASE_PIN, owner=owner)
    p.need(old.version == BASE and old.schema == p.SCHEMA_V2
           and len(old.files) == 34 and p.digest(old.files[p.DAEMON]) == previous.PYTHON,
           "wrong-base")
    p.metadata(replacements.lstat(), owner, True)
    p.need({path.name for path in replacements.iterdir()} == {"a22x-modemd.py", "a22x-sim2-kick"},
           "wrong-replacements")
    daemon = p.read(replacements, "a22x-modemd.py", owner=owner)
    kick = p.read(replacements, "a22x-sim2-kick", owner=owner)
    p.need(p.digest(daemon) == PYTHON and p.digest(kick) == WATCHDOG, "wrong-replacement-pin")
    p.check_arm64(kick, "wrong-kick-elf")
    verify_planner(daemon, kick)
    files = {**old.files, p.DAEMON: daemon, p.KICK: kick}
    expected = {p.DAEMON} if WATCHDOG == previous.WATCHDOG else {p.DAEMON, p.KICK}
    p.need({k for k in files if files[k] != old.files[k]} == expected, "wrong-delta")
    manifest = p.canonical({**p.decode(old.manifest), "version": VERSION,
                            "files": {name: p.record(raw) for name, raw in files.items()}})
    p.need(p.digest(manifest) == PIN, "wrong-bundle-manifest")
    p.need(set(mm.DATA_DEPENDS) <= set(deb.DEPENDENCIES + deb.V2_DEPENDENCIES),
           "missing-mm-dependency")
    manager = manager_files(manager_dir, owner)
    ofono = p.native_ofono(root, COMPONENT, owner=owner)
    p.need(COMPONENT == previous.COMPONENT and p.digest(ofono[p.NATIVE_BINARY]) == ADAPTER,
           "wrong-adapter")
    docs = documents(base, deb.DOCS, previous.DOCS, owner)
    guide = deb.DOCS / "PROFILES.uk.md"
    docs[guide] = profile_guide(docs[guide])
    data = {deb.PREFIX / name: value for name, value in
            {**files, **manager, **ofono, p.MANIFEST: manifest}.items()}
    data.update(docs)
    modes = deb.data_modes(deb.BUNDLE_DOCUMENTS, native=True, schema=p.SCHEMA_V2, bundle=True)
    p.need(data.keys() == modes.keys() and len(data) == 45, "wrong-bundle-inventory")
    tree.mkdir(mode=0o755)
    tree.chmod(0o755)
    for folder in sorted({d for item in data for d in item.parents if d != Path(".")}):
        (tree / folder).mkdir(mode=0o755)
        (tree / folder).chmod(0o755)
    for item, content in data.items():
        with (tree / item).open("xb") as out:
            out.write(content)
            os.fchmod(out.fileno(), modes[item])
    name = verify(tree, owner=owner, create=True)
    p.need(name == verify(tree, owner=owner), "changed-package")
    return {"package": name, "manifest_sha256": PIN, "base_sha256": BASE_PIN,
            "ofono_native_sha256": COMPONENT, "adapter_sha256": ADAPTER,
            "mm_native_sha256": MANAGER, "mm_binary_sha256": NATIVE, "python_mm_sha256": PYTHON,
            "watchdog_sha256": WATCHDOG, "runtime_files": 34, "component_files": 4, "data_files": 45,
            "automatic_activation": False, "profile_default": "python-mm+python-ofono"}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path, help="verified .11 Debian tree with DEBIAN/control")
    parser.add_argument("replacements", type=Path, help="directory with a22x-modemd.py and a22x-sim2-kick")
    parser.add_argument("manager", type=Path, help="two-file component root containing libexec")
    parser.add_argument("stage", type=Path, help="new directory for the .12 package")
    args = parser.parse_args()
    try:
        sys.stdout.buffer.write(p.canonical(stage(args.base, args.replacements, args.manager, args.stage,
                                                owner=os.geteuid())))
    except (OSError, p.Refused) as exc:
        print("REFUSED", str(exc) if isinstance(exc, p.Refused) else "input-io", file=sys.stderr)
        raise SystemExit(1)
