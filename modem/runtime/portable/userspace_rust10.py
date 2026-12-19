#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Stage passive Debian .10 from a verified .9 and exactly two public inputs."""
import argparse
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import debian_package as deb
import payload as p
from userspace_rust8 import documents
import userspace_rust9 as previous

VERSION = deb.BUNDLE10_VERSION
PIN, COMPONENT, MANAGER, MM_VERSION = deb.BUNDLES[VERSION]
BASE = previous.VERSION
BASE_PIN = previous.PIN
NATIVE = previous.NATIVE
ADAPTER = previous.ADAPTER
PYTHON = "b70bab717c0f7bcedb47faa71dd3449bb3a5931b80e261813f9fef4364a76677"
WATCHDOG = "c5597f8d226d758260c1982bde9a88f506256d93d71c8d56c87edcfdc9c140fb"
DOCS = {**previous.DOCS,
        "PROFILES.uk.md": "2060af65eb2896a5a81fad8cf92fb8cc32a60cb9f450f8631dd36902eb1afadb"}


def profile_guide(raw):
    """Update the shipped .9 guide, preserving the approved independent owner profiles."""
    text = raw.decode("utf-8").replace(BASE, VERSION).replace(deb.BUNDLE_VERSION, BASE)
    text = text.replace("пакет .8.", "пакет .9.").replace(BASE_PIN, PIN)
    text = text.replace("## Межі реалізації", """## Межі реалізації

У версії .10 оновлено Python MM і a22x-sim2-kick. Керування режимами
мережі в цьому комплекті стосується профілю Python MM. Для переходу
з .9 і повернення використовуйте засоби перевірки пакета .10.""")
    guide = text.encode("utf-8")
    p.need(p.digest(guide) == DOCS["PROFILES.uk.md"], "unqualified-profile-guide")
    return guide


def verify(tree, *, owner, create=False):
    name = deb.check(tree, PIN, "debian13", owner=owner, create=create,
                     ofono_native_sha256=COMPONENT, mm_native_sha256=MANAGER)
    documents(tree, deb.DOCS, DOCS, owner)
    return name


def stage(base, replacements, tree, *, owner):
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
    p.need({k for k in files if files[k] != old.files[k]} == {p.DAEMON, p.KICK}, "wrong-delta")
    manifest = p.canonical({**p.decode(old.manifest), "version": VERSION,
                            "files": {name: p.record(raw) for name, raw in files.items()}})
    p.need(p.digest(manifest) == PIN, "wrong-bundle-manifest")
    ofono = p.native_ofono(root, COMPONENT, owner=owner)
    manager = p.native_mm(root, MANAGER, owner=owner, inbox=True, data=True)
    p.need(p.digest(ofono[p.NATIVE_BINARY]) == ADAPTER and p.digest(manager[p.MM_BINARY]) == NATIVE,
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
    parser.add_argument("base", type=Path, help="verified .9 Debian tree with DEBIAN/control")
    parser.add_argument("replacements", type=Path, help="directory with a22x-modemd.py and a22x-sim2-kick")
    parser.add_argument("stage", type=Path, help="new directory for the .10 package")
    args = parser.parse_args()
    try:
        sys.stdout.buffer.write(p.canonical(stage(args.base, args.replacements, args.stage,
                                                owner=os.geteuid())))
    except (OSError, p.Refused) as exc:
        print("REFUSED", str(exc) if isinstance(exc, p.Refused) else "input-io", file=sys.stderr)
        raise SystemExit(1)
