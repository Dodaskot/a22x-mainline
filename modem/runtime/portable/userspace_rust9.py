#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Stage passive Debian .9 from approved .8, MM .5 and the separate oFono .5 tree."""
import argparse
import os
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import component_deb
import debian_package as deb
import mm_native_deb as mm
import payload as p
import userspace_rust8 as previous

VERSION = deb.BUNDLE9_VERSION
PIN, COMPONENT, MANAGER, MM_VERSION = deb.BUNDLES[VERSION]
BASE = previous.VERSION
BASE_PIN = previous.PIN
PYTHON = previous.PYTHON
NATIVE = "ad0e1139bf95fd149e588061faf412067acf0bde4c667148454dc9cd75eaeeaa"
ADAPTER = "9d644d4885d971a3d15b76c5977276d02a64454fc484569e9a0f76c77f020e11"
OWNER_SOURCE = "0670003ca2f212a65843e5c57dc38f77e925be7d"
OWNER_LOCK = "2bf7d316c4aeddfeccd543014da888e3740678dbce02f33f96bc7dea65cf5dbe"
NOTICES = {**previous.NOTICES,
           "README.uk.md": "c135dc6732054f9d8550daf3c7fb9528c4740f12b10691c4dfe2137177b8ebda"}
DOCS = {**previous.DOCS,
        "PROFILES.uk.md": "12a353a9d08017e0eea7cc0df64f1380129507e8a0a75f83e71674e64619641c"}


def manager_files(folder, owner, copyright_text):
    files = p.native_mm(folder / deb.PREFIX, MANAGER, owner=owner, inbox=True, data=True)
    source, pins, size = mm.source_profile(MM_VERSION)
    binary = files[p.MM_BINARY]
    p.need(MM_VERSION == p.MM_USSD and len(binary) == size and
           p.digest(binary) == pins["a22x-modemd"] == NATIVE and
           p.mm_descriptor(binary, source, pins["Cargo.lock"], version=MM_VERSION)
           == files[p.MM_DESCRIPTOR], "wrong-mm-provenance")
    docs = previous.documents(folder, mm.DOC, NOTICES, owner)
    p.need(docs[mm.DOC / "copyright"] in copyright_text, "missing-manager-license")
    data = {deb.PREFIX / key: content for key, content in files.items()}
    plan = component_deb.layout({**data, **docs}, mm.PROGRAM, lambda n: mm.control(n, MM_VERSION))
    component_deb.verify(folder, *plan, owner=owner, create=False)
    return files


def adapter_files(folder, owner):
    # This input is an isolated two-file component, never the deployed system.
    expected = {Path(key) for key in p.NATIVE_FILES}
    expected |= {parent for key in expected for parent in key.parents if parent != Path(".")}
    p.need({q.relative_to(folder) for q in folder.rglob("*")} == expected,
           "unexpected-adapter-file")
    files = p.native_ofono(folder, COMPONENT, owner=owner)
    info = p.decode(files[p.NATIVE_MANIFEST])
    p.need(info["version"] == "0.1.5" and info["source_commit"] == OWNER_SOURCE
           and info["cargo_lock_sha256"] == OWNER_LOCK
           and p.digest(files[p.NATIVE_BINARY]) == ADAPTER, "wrong-adapter-provenance")
    return files


def verify(tree, *, owner, create=False):
    name = deb.check(tree, PIN, "debian13", owner=owner, create=create,
                     ofono_native_sha256=COMPONENT, mm_native_sha256=MANAGER)
    previous.documents(tree, deb.DOCS, DOCS, owner)
    return name


def stage(base, manager, adapter, tree, *, owner):
    previous.verify(base, owner=owner)
    old = p.verify(base / deb.PREFIX, BASE_PIN, owner=owner)
    p.need(old.version == BASE and old.schema == p.SCHEMA_V2
           and len(old.files) == 34 and p.digest(old.files[p.DAEMON]) == PYTHON, "wrong-base")
    p.need(set(mm.DATA_DEPENDS) <= set(deb.DEPENDENCIES + deb.V2_DEPENDENCIES),
           "missing-mm-dependency")
    docs = previous.documents(base, deb.DOCS, previous.DOCS, owner)
    # Both component releases use the same notices already present in .8.
    mm_files = manager_files(manager, owner, docs[deb.DOCS / "copyright"])
    ofono_files = adapter_files(adapter, owner)
    manifest = p.canonical({**p.decode(old.manifest), "version": VERSION})
    p.need(p.digest(manifest) == PIN, "wrong-bundle-manifest")
    guide = (HERE / "PROFILES9.uk.md").read_bytes()
    p.need(p.digest(guide) == DOCS["PROFILES.uk.md"], "unqualified-profile-guide")
    docs[deb.DOCS / "PROFILES.uk.md"] = guide
    data = {deb.PREFIX / name: value for name, value in
            {**old.files, **mm_files, **ofono_files, p.MANIFEST: manifest}.items()}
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
            "runtime_files": 34, "component_files": 4, "data_files": len(data),
            "automatic_activation": False, "profile_default": "python-mm+python-ofono"}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("manager", type=Path)
    parser.add_argument("adapter", type=Path)
    parser.add_argument("stage", type=Path)
    args = parser.parse_args()
    try:
        sys.stdout.buffer.write(p.canonical(stage(args.base, args.manager, args.adapter,
                                                args.stage, owner=os.geteuid())))
    except (OSError, p.Refused) as exc:
        print("REFUSED", str(exc) if isinstance(exc, p.Refused) else "input-io", file=sys.stderr)
        raise SystemExit(1)
