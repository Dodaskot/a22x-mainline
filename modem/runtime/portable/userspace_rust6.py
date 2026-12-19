#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Reproduce the passive .6 package from the exact unpacked .5 and the reviewed B release."""
import argparse
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import debian_package as deb
import ofono_native_deb as previous
import payload as p

BASE = "0.2.1+rust.5"
BASE_PIN = "6cc7333dc7ac41376621e467b47ade9d941286dcbf85017fdeac90f927a2788f"
BASE_COMPONENT = "7b62193ecb847bbc8c1ee5eede40205c1362e4ba91341dfe3a861145b6df5d20"
VERSION = "0.2.1+rust.6"
PIN = "4b09dc5ed76b0314b863d9e2b493c25de9678f8902249a30facf1b0f29c7bfc0"
COMPONENT = "f09d69e786128cc84f3cb953f185bbd5bb31856f392f474d1e3a2f67d209edd9"
BINARY = "53ff43c8e0b604438eab163e36942195db8af3de15939a5154bd375efe48c658"
SOURCE = "f36834c6b7c819e904fdd1bd2ef58f3f3668b228"
TEMPLATE = "a7e3f9d1ed89380321acb77e8384a6acbf090a567cd88f0fa39db82633bb5641"
DOCUMENTS = {
    "README": "2b71cb1efe75a12a1fe80cd8ba192531fbb4b6b9239553e118a6658d1ffd306a",
    "API.uk.md": "e6c3bcd8d7f0a41501782d85ede00356dc36e5cce1d3d617ee9e6b1d269263aa",
    "ModemAuthority1.uk.md": "47f105d78f3c91422f030a234184cbf5d6e23e5506c234075263f41e7744202c",
    "examples/mm_lines.py": "9570398866b8e885f6d790515fe01011bba212d2c136370b2d052a9ebc9ac387",
    "copyright": "0564735bccb6996fbf5d0a864e14723231c8de253370617d089673df2c7dd313",
}


def adapter(folder, owner):
    pins = {**previous.PINS, previous.BINARY: BINARY, previous.TEMPLATE: TEMPLATE}
    p.need(set(os.listdir(folder)) == pins.keys(), "wrong-release-inputs")
    values = {}
    for name, pin in pins.items():
        raw = p.read(folder, name, owner=owner, limit=1 << 20)
        p.need(p.digest(raw) == pin, "unqualified-adapter-source")
        values[name] = raw
    elf = values[previous.BINARY]
    p.check_arm64(elf, "wrong-adapter-elf")
    p.need(len(elf) == 857032 and not any(tag in elf for tag in
           (b"/home/", b"/root/", b"/tmp/", b"/.cargo/")), "private-adapter-path")
    data = p.decode(previous.component(elf))
    data.update(version="0.1.3", source_commit=SOURCE)
    record = p.canonical(data)
    p.need(p.digest(record) == COMPONENT, "unqualified-adapter")
    return {p.NATIVE_BINARY: elf, p.NATIVE_MANIFEST: record}


def verify(tree, *, owner, create=False):
    name = deb.check(tree, PIN, "debian13", owner=owner, create=create,
                     ofono_native_sha256=COMPONENT)
    for key, pin in DOCUMENTS.items():
        path = "usr/share/doc/" + deb.NAME + "/" + key
        p.need(p.digest(p.read(tree, path, owner=owner)) == pin, "wrong-document")
    return name


def stage(base, inputs, tree, *, owner):
    """Keep all 34 public .5 files and the existing legal notices byte-identical."""
    deb.check(base, BASE_PIN, "debian13", owner=owner, ofono_native_sha256=BASE_COMPONENT)
    old = p.verify(base / deb.PREFIX, BASE_PIN, owner=owner)
    p.need(old.version == BASE and old.schema == p.SCHEMA_V2, "wrong-base")
    metadata = p.canonical({**p.decode(old.manifest), "version": VERSION})
    p.need(p.digest(metadata) == PIN, "wrong-sixth-manifest")
    contents = {deb.PREFIX / key: data for key, data in
                {**old.files, p.MANIFEST: metadata, **adapter(inputs, owner)}.items()}
    for key, pin in DOCUMENTS.items():
        path = Path("usr/share/doc") / deb.NAME / key
        data = p.read(base, str(path), owner=owner)
        p.need(p.digest(data) == pin, "wrong-document")
        contents[path] = data
    modes = deb.data_modes(deb.NATIVE_DOCUMENTS, native=True, schema=p.SCHEMA_V2)
    p.need(contents.keys() == modes.keys() and len(old.files) == 34, "wrong-sixth-inventory")
    tree.mkdir(mode=0o755)
    for folder in sorted({d for item in contents for d in item.parents if d != Path(".")}):
        (tree / folder).mkdir(mode=0o755)
        (tree / folder).chmod(0o755)
    for item, data in contents.items():
        with (tree / item).open("xb") as out:
            out.write(data)
            os.fchmod(out.fileno(), modes[item])
    name = verify(tree, owner=owner, create=True)
    p.need(name == verify(tree, owner=owner), "changed-package")
    return {"package": name, "manifest_sha256": PIN, "ofono_native_sha256": COMPONENT,
            "adapter_sha256": BINARY, "adapter_source": SOURCE,
            "manager_sha256": p.digest(old.files[p.DAEMON]), "base_sha256": BASE_PIN,
            "runtime_files": len(old.files), "data_files": len(contents), "automatic_activation": False}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("inputs", type=Path)
    parser.add_argument("stage", type=Path)
    args = parser.parse_args()
    try:
        sys.stdout.buffer.write(p.canonical(stage(args.base, args.inputs, args.stage, owner=os.geteuid())))
    except (OSError, p.Refused) as exc:
        print("REFUSED", str(exc) if isinstance(exc, p.Refused) else "input-io", file=sys.stderr)
        raise SystemExit(1)
