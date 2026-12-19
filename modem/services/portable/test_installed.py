#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""CI-only. Test the staged package on an empty tree, without a radio or bus."""
import argparse
import os
from pathlib import Path
import runpy
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import payload as p
import runtime as rt


def install_image(root, image):
    root.mkdir(parents=True, exist_ok=False)
    for name, blob in image.files.items():
        dest = root / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(blob)
        dest.chmod(p.mode(name))
    (root / p.MANIFEST).write_bytes(image.manifest)


def imports(selected):
    os.environ["A22X_RUNTIME"] = str(selected)
    sys.path.insert(0, str(selected / "lib/a22x-d17-auto-v1/lib"))
    from sim2_profile import AutomaticProfile
    p.need(AutomaticProfile and hasattr(os, "unshare"), "missing-sim-or-ims-runtime")
    daemon = runpy.run_path(str(selected / p.ENTRY))
    for k in ("VOICE", "IMS_SERVICE", "VOLTE_CALL", "VOLTE_UP", "FIREWALL", "DATA_PROFILE_FILE"):
        f = Path(daemon[k])
        p.need(f.is_file() and f.is_relative_to(selected), "bad-relocated-" + k)
    runpy.run_path(str(selected / "lib/a22x-modem/a22x-ofono.py"))
    for lane in p.LANES:
        for name in ("ims", "dialplan", "call_out", "volte_in", "reg_event", "reginfo"):
            sys.modules.pop(name, None)
        worker = runpy.run_path(str(selected / lane / "a22x_ims.py"))
        for key in ("co", "I_", "vi"):
            p.need(Path(worker[key].__file__).parent == selected / lane, "mixed-lanes")
        p.need(worker["co"].M.get("fixture") == lane, "wrong-local-profile")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    parser.add_argument("pin")
    parser.add_argument("--ofono-native-sha256")
    args = parser.parse_args()
    owner = os.geteuid()
    package, pin = args.package, args.pin
    image = p.verify(package, pin, owner=owner)
    expected = {*p.inventory(image.schema), p.MANIFEST}
    if args.ofono_native_sha256 is not None:
        p.check_arm64(image.files[p.SIM], "wrong-sim-elf")
        expected.update(p.native_ofono(package, args.ofono_native_sha256, owner=owner))
    paths = {str(f.relative_to(package)) for f in package.rglob("*")
             if f.is_file() or f.is_symlink()}
    p.need(paths == expected, "unexpected-package-file")
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        install_image(root / rt.BOOT, image)
        install_image(root / rt.PACKAGE, image)
        if image.schema == p.SCHEMA_V2:
            unit = root / rt.KICK_UNIT
            unit.parent.mkdir(parents=True, exist_ok=True)
            unit.write_bytes((Path(__file__).resolve().parent / "units" / unit.name).read_bytes())
        media = {name: p.canonical({
            "fixture": lane, "mno_by_plmn": {}, "media_reset": "00"*45 + "<mno>",
            "media_end": "00"*45 + "<mno>", "media_tail": "00<mno>",
        }) for lane, name in zip(p.LANES, p.MEDIA)}
        report = rt.snapshot(root, owner, pin, media, rt.Choice("package", False, pin))
        p.need(report["source"] == "package", "wrong-choice")
        imports(root / rt.SELECTED)
        print(f"OFFLINE_PASS {report['version']} {len(image.files)} files, MM, oFono, both IMS imports")


if __name__ == "__main__":
    main()
