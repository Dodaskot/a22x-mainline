#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Build a passive .8 userspace from two pinned, extracted, public Debian packages."""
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

VERSION = deb.BUNDLE_VERSION
PIN = deb.BUNDLE_PIN
COMPONENT = deb.BUNDLE_OFONO
MANAGER = deb.BUNDLE_MM
BASE = "0.2.1+rust.7"
BASE_PIN = "cb6e5f27d4ac9e25e76b43fd1ae3869a91ec406a929173334f6b6def1dfbb358"
PYTHON = "62943d700f0a71fe98b3d5e5d439ee381b65845275e6a6bc6e1f71bc6f3089e5"
NATIVE = "eb88751478c922c9c367e3ebb06ed5ff7854e48fe1d0e21d72bc7eec9eb04eb7"
ADAPTER = "53ff43c8e0b604438eab163e36942195db8af3de15939a5154bd375efe48c658"
NOTICES = {
    "README.uk.md": "6e707262dcc08186928dae5e3422a504a6ae57f1201d2a653f3016b8c3e8564d",
    "copyright": "a8cd775c1719b6d288a6eb6e0e669dfb025c52fe02610ae7dc2384e43946dc1b",
}
# Fixed .7 package documentation. The release builder also runs on branches
# which distribute .7 as a checked archive without carrying the .6 builder.
DOCUMENTS = {
    "README": "2b71cb1efe75a12a1fe80cd8ba192531fbb4b6b9239553e118a6658d1ffd306a",
    "API.uk.md": "e6c3bcd8d7f0a41501782d85ede00356dc36e5cce1d3d617ee9e6b1d269263aa",
    "ModemAuthority1.uk.md": "47f105d78f3c91422f030a234184cbf5d6e23e5506c234075263f41e7744202c",
    "examples/mm_lines.py": "9570398866b8e885f6d790515fe01011bba212d2c136370b2d052a9ebc9ac387",
    "copyright": "0564735bccb6996fbf5d0a864e14723231c8de253370617d089673df2c7dd313",
}
DOCS = {**DOCUMENTS,
        "PROFILES.uk.md": "2ba4acb339ac4b59f48d0b4e6069b29cf8ffd432542db454c01a143321a5084a",
        "copyright": "ef1759895f88832714e82d1a436646d2bcc532649a445eb26dbcbd04dcaec685"}


def documents(folder, prefix, pins, owner):
    entries = {}
    for key, pin in pins.items():
        name = prefix / key
        raw = p.read(folder, str(name), owner=owner, limit=1 << 20)
        p.need(p.digest(raw) == pin, "unqualified-document")
        entries[name] = raw
    return entries


def independent(folder, owner):
    files = p.native_mm(folder / deb.PREFIX, MANAGER, owner=owner, inbox=True, data=True)
    p.need(p.digest(files[p.MM_BINARY]) == NATIVE, "wrong-mm-binary")
    source, pins, size = mm.source_profile(p.MM_RADIO)
    p.need(pins["a22x-modemd"] == NATIVE and size == len(files[p.MM_BINARY]) and
           p.mm_descriptor(files[p.MM_BINARY], source, pins["Cargo.lock"], version=p.MM_RADIO)
           == files[p.MM_DESCRIPTOR], "wrong-mm-provenance")
    docs = documents(folder, mm.DOC, NOTICES, owner)
    data = {deb.PREFIX / key: content for key, content in files.items()}
    layout = component_deb.layout({**data, **docs}, mm.PROGRAM, lambda n: mm.control(n, p.MM_RADIO))
    component_deb.verify(folder, *layout, owner=owner, create=False)
    return data, docs[mm.DOC / "copyright"]


def verify(tree, *, owner, create=False):
    name = deb.check(tree, PIN, "debian13", owner=owner, create=create,
                     ofono_native_sha256=COMPONENT, mm_native_sha256=MANAGER)
    documents(tree, deb.DOCS, DOCS, owner)
    return name


def stage(base, manager, tree, *, owner):
    """Reuse the checked bytes in memory, then verify every new package member."""
    deb.check(base, BASE_PIN, "debian13", owner=owner, ofono_native_sha256=COMPONENT)
    old = p.verify(base / deb.PREFIX, BASE_PIN, owner=owner)
    p.need(old.version == BASE and old.schema == p.SCHEMA_V2
           and len(old.files) == 34 and p.digest(old.files[p.DAEMON]) == PYTHON, "wrong-base")
    ofono = p.native_ofono(base / deb.PREFIX, COMPONENT, owner=owner)
    p.need(p.digest(ofono[p.NATIVE_BINARY]) == ADAPTER, "wrong-ofono-binary")
    data, notice = independent(manager, owner)
    p.need(set(mm.DATA_DEPENDS) <= set(deb.DEPENDENCIES + deb.V2_DEPENDENCIES),
           "missing-mm-dependency")
    manifest = p.canonical({**p.decode(old.manifest), "version": VERSION})
    p.need(p.digest(manifest) == PIN, "wrong-bundle-manifest")
    data.update({deb.PREFIX / key: value for key, value in
                 {**old.files, **ofono, p.MANIFEST: manifest}.items()})
    data.update(documents(base, deb.DOCS, DOCUMENTS, owner))
    data[deb.DOCS / "copyright"] += b"\n\n" + notice
    profiles = (HERE / "PROFILES.uk.md").read_bytes()
    p.need(p.digest(profiles) == DOCS["PROFILES.uk.md"], "unqualified-profile-guide")
    data[deb.DOCS / "PROFILES.uk.md"] = profiles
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
    parser.add_argument("stage", type=Path)
    args = parser.parse_args()
    try:
        sys.stdout.buffer.write(p.canonical(stage(args.base, args.manager, args.stage, owner=os.geteuid())))
    except (OSError, p.Refused) as exc:
        print("REFUSED", str(exc) if isinstance(exc, p.Refused) else "input-io", file=sys.stderr)
        raise SystemExit(1)
