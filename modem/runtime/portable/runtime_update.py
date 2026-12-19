#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Installer interface for the next start of a verified, inactive image.

The installer supplies a trusted directory descriptor, authenticated release
metadata, an independent backup and exclusive access to package management.
This tool has no root discovery, package install, service or reset operation.
"""
import argparse
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import enrollment
import payload as p
import runtime as rt


def describe(raw):
    if raw is None:
        return {"source": "default", "preference_sha256": None}
    option = rt.preference(raw)
    result = {"source": option.source, "ofono": option.enable_ofono,
              "preference_sha256": p.digest(raw)}
    if option.source == "package":
        result.update(manifest_sha256=option.pin, fallback="boot" if option.fallback else "refuse")
    if option.ofono_native_sha256:
        result["ofono_native_sha256"] = option.ofono_native_sha256
    if option.mm_native_sha256:
        result["mm_native_sha256"] = option.mm_native_sha256
    if option.mm_inbox_native:
        result["mm_inbox_native"] = True
    if option.mm_data_native:
        result["mm_data_native"] = True
    return result


def inspect(image_fd, *, owner=0):
    """Report only the pending preference. Do not infer the running provider."""
    with enrollment._inactive(image_fd, owner) as (image, etc, _):
        root = image.resolve(strict=True)
        rt.check_counter(root, owner)
        raw = None
        if "a22x" in os.listdir(etc):
            with enrollment._directory(etc, "a22x", owner) as folder:
                if "runtime.json" in os.listdir(folder):
                    raw = p.read(root, rt.PREFERENCE, owner=owner, limit=1024)
        return describe(raw)


def request(source, ofono, *, pin=None, fallback=None, ofono_native_sha256=None,
            mm_native_sha256=None, mm_inbox_native=None, mm_data_native=None):
    data = {"source": source, "ofono": ofono, "mode": "standalone"}
    if source == "package":
        data.update(manifest_sha256=pin, fallback=fallback)
    else:
        p.need(pin is None and fallback is None, "unexpected-package-fields")
    if ofono_native_sha256 is not None:
        data["ofono_native_sha256"] = ofono_native_sha256
    if mm_native_sha256 is not None:
        data["mm_native_sha256"] = mm_native_sha256
    if mm_inbox_native is not None:
        data["mm_inbox_native"] = mm_inbox_native
    if mm_data_native is not None:
        data["mm_data_native"] = mm_data_native
    raw = p.canonical(data)
    rt.preference(raw)
    return raw


def select(image_fd, raw, previous_sha256, *, version=None, owner=0):
    """Commit through the existing fd128e7 helper. Never infer a new pin."""
    option = rt.preference(raw)
    p.need(option.mm_native_sha256 is None, "native-mm-needs-running-selector")
    p.need(previous_sha256 is None or p.sha(previous_sha256), "invalid-previous-digest")
    if option.source == "package":
        p.need(p.valid_version(version), "invalid-version")
        with enrollment._inactive(image_fd, owner) as (image, _, _):
            root = image.resolve(strict=True)
            rt.trusted_root(root, rt.PACKAGE, owner)
            package = p.verify(root / rt.PACKAGE, option.pin, owner=owner)
            p.need(package.version == version, "wrong-version")
    else:
        p.need(version is None, "unexpected-version")
    digest, old = enrollment.set_next_boot(image_fd, raw, previous_sha256=previous_sha256, owner=owner)
    p.need(digest == p.digest(raw), "preference-readback")
    return {"previous": describe(old), "next": describe(raw), "scope": "next-boot"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image-fd", type=int, required=True)
    choice = parser.add_subparsers(dest="source", required=True)
    choice.add_parser("inspect")
    for item in ("boot", "package"):
        command = choice.add_parser(item)
        command.add_argument("--previous", required=True, help="an exact SHA-256 or absent")
        command.add_argument("--ofono", choices=("yes", "no"), required=True)
        if item == "package":
            command.add_argument("--manifest-sha256", required=True)
            command.add_argument("--version", required=True)
            command.add_argument("--fallback", choices=("boot", "refuse"), required=True)
    args = parser.parse_args()
    p.need(args.image_fd > 2, "invalid-inactive-root")
    if args.source == "inspect":
        result = inspect(args.image_fd)
    else:
        previous = None if args.previous == "absent" else args.previous
        raw = request(args.source, args.ofono == "yes", pin=getattr(args, "manifest_sha256", None),
                      fallback=getattr(args, "fallback", None))
        result = select(args.image_fd, raw, previous, version=getattr(args, "version", None))
    sys.stdout.buffer.write(p.canonical(result))


if __name__ == "__main__":
    try:
        main()
    except (p.Refused, OSError) as exc:
        # After any interruption or error inspect the pending choice again.
        # An I/O error may have occurred after the atomic rename.
        category = str(exc) if isinstance(exc, p.Refused) else "image-io"
        print(f"REFUSED {category}", file=sys.stderr)
        raise SystemExit(1)
