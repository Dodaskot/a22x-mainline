#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Stage a passive .11 bundle from .10 and an independent opt-in oFono owner."""
import argparse
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import debian_package as deb
import payload as p
from userspace_rust8 import documents
import userspace_rust10 as previous

VERSION = deb.BUNDLE11_VERSION
PIN, COMPONENT, MANAGER, MM_VERSION = deb.BUNDLES[VERSION]
BASE = previous.VERSION
BASE_PIN = previous.PIN
NATIVE = previous.NATIVE
ADAPTER = "b95f639dde7d0e847d9199d9e3cb99806ca15b7d1872048265a67dfa7fb22975"
OWNER_VERSION = "0.1.6"
OWNER_SOURCE = "cc4426ba5d01fbc5634e779c1f4b8611dd20a1d9"
OWNER_LOCK = "2bf7d316c4aeddfeccd543014da888e3740678dbce02f33f96bc7dea65cf5dbe"
PYTHON = "c3a3785c1fb5e1e279d8e5f2d3c05b3e64886cc7d9e4a9d2df72c6e2df9c036e"
WATCHDOG = "2bda30665628706d109c9378f9d633d71ba623b213a026cd8e66a694e8261bb9"
DOCS = {**previous.DOCS,
        "PROFILES.uk.md": "a13b26cc8421614928714abfa2b3f6f0eab4f819bbccde7e132208731ecdaa68"}


def profile_guide(raw):
    """Update profile-specific fields only in the independently verified .10 guide."""
    text = raw.decode("utf-8").replace(BASE, VERSION).replace(deb.BUNDLE9_VERSION, BASE)
    text = text.replace("пакет .9.", "пакет .10.").replace(BASE_PIN, PIN)
    text = text.replace(previous.COMPONENT, COMPONENT)
    text = text.replace("Rust oFono 0.1.5", "Rust oFono 0.1.6")
    text = text.replace("Python | Rust 0.1.5", "Python | Rust 0.1.6")
    text = text.replace("У версії .10 оновлено Python MM і a22x-sim2-kick.",
                        "У версії .11 оновлено Python MM, a22x-sim2-kick і адаптер Rust oFono.")
    text = text.replace("з .9 і повернення використовуйте засоби перевірки пакета .10.",
                        "з .10 і повернення використовуйте засоби перевірки пакета .11.")
    text = text.replace("У виробничому Rust MM", """Профіль адаптера Rust завантажується після явного вибору нового
опису компонента. Повернення до .10 вимагає попереднього опису
версії 0.1.5. Незавершений перехід блокує зміну власника. Квитанція
про прийняття команди не є підтвердженням зміни стану викликів.

У виробничому Rust MM""")
    guide = text.encode("utf-8")
    p.need(p.digest(guide) == DOCS["PROFILES.uk.md"], "unqualified-profile-guide")
    return guide


def verify(tree, *, owner, create=False):
    name = deb.check(tree, PIN, "debian13", owner=owner, create=create,
                     ofono_native_sha256=COMPONENT, mm_native_sha256=MANAGER)
    documents(tree, deb.DOCS, DOCS, owner)
    return name


def adapter_files(folder, owner):
    p.metadata(folder.lstat(), owner, True)
    expected = {Path(key) for key in p.NATIVE_FILES}
    expected |= {parent for key in expected for parent in key.parents if parent != Path(".")}
    p.need({q.relative_to(folder) for q in folder.rglob("*")} == expected,
           "unexpected-adapter-file")
    files = p.native_ofono(folder, COMPONENT, owner=owner)
    info = p.decode(files[p.NATIVE_MANIFEST])
    p.need(info["version"] == OWNER_VERSION and info["source_commit"] == OWNER_SOURCE
           and info["cargo_lock_sha256"] == OWNER_LOCK
           and p.digest(files[p.NATIVE_BINARY]) == ADAPTER, "wrong-adapter-provenance")
    return files


def stage(base, replacements, adapter, tree, *, owner):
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
    files = {**old.files, p.DAEMON: daemon, p.KICK: kick}
    expected = {p.DAEMON} if WATCHDOG == previous.WATCHDOG else {p.DAEMON, p.KICK}
    p.need({k for k in files if files[k] != old.files[k]} == expected, "wrong-delta")
    manifest = p.canonical({**p.decode(old.manifest), "version": VERSION,
                            "files": {name: p.record(raw) for name, raw in files.items()}})
    p.need(p.digest(manifest) == PIN, "wrong-bundle-manifest")
    ofono = adapter_files(adapter, owner)
    manager = p.native_mm(root, MANAGER, owner=owner, inbox=True, data=True)
    p.need(MANAGER == previous.MANAGER and p.digest(manager[p.MM_BINARY]) == NATIVE,
           "wrong-owner")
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
    parser.add_argument("base", type=Path, help="verified .10 Debian tree with DEBIAN/control")
    parser.add_argument("replacements", type=Path, help="directory with a22x-modemd.py and a22x-sim2-kick")
    parser.add_argument("adapter", type=Path, help="two-file component root containing libexec")
    parser.add_argument("stage", type=Path, help="new directory for the .11 package")
    args = parser.parse_args()
    try:
        sys.stdout.buffer.write(p.canonical(stage(args.base, args.replacements, args.adapter, args.stage,
                                                owner=os.geteuid())))
    except (OSError, p.Refused) as exc:
        print("REFUSED", str(exc) if isinstance(exc, p.Refused) else "input-io", file=sys.stderr)
        raise SystemExit(1)
