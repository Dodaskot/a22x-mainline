# SPDX-License-Identifier: GPL-2.0-or-later
"""Generate the inert cohort accepted by the pair-fixture build only."""
from pathlib import Path
import sys

if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
    raise SystemExit("use python3 -IB")
sys.path.insert(0, str(Path(__file__).resolve().parent))
import parity as f
from parity import p, rt

VERSION = "0.2.1+rust.13"
PAIR = "mm_ofono_pair"
MARKERS = ("mm.native", "mm.inbox.native", "mm.data.native", "ofono.enabled", "ofono.native")


def make_provider(root, version=VERSION, *, mm="0.1.9", owner="0.1.6"):
    """Build pseudo-ELFs with only the architecture header. No payload instruction is present."""
    pin, _ = f.provider(root, version, p.SCHEMA_V2)
    adapter = p.decode((root / p.NATIVE_MANIFEST).read_bytes())
    adapter["version"] = owner
    description = p.canonical(adapter)
    f.put(root / p.NATIVE_MANIFEST, description)
    binary = f.synthetic_elf("synthetic MM fixture " + version)
    service = p.decode(p.mm_descriptor(binary, "3" * 40, "4" * 64, version=p.MM_08))
    service["version"] = mm
    manifest = p.canonical(service)
    f.put(root / p.MM_DESCRIPTOR, manifest)
    f.put(root / p.MM_BINARY, binary, 0o755)
    return pin, p.digest(manifest), p.digest(description)



def choice(source, pins, profile="pair"):
    manifest, mm, adapter = pins
    flags = dict(mode="standalone", source=source, ofono=profile in ("pair", "adapter"))
    if source == "package":
        flags.update(manifest_sha256=manifest, fallback="refuse")
    if profile != "adapter":
        flags.update(mm_native_sha256=mm, mm_data_native=True, mm_inbox_native=True)
    if profile != "manager":
        flags.update(ofono_native_sha256=adapter)
    if profile == "pair":
        flags[PAIR] = True
    return flags


def expected(source, pins, profile):
    manifest, mm, adapter = pins
    fields = rt.mm_receipt(source, VERSION, manifest, mm, inbox=True, data=True)
    if profile == "manager":
        return fields
    fields.update(ofono=True, ofono_component=p.NATIVE_SCHEMA, ofono_native_sha256=adapter)
    if profile == "adapter":
        for key in ("mm_component", "mm_native_sha256", "mm_data_native", "mm_inbox_native"):
            del fields[key]
        fields.update(entry="/" + rt.SELECTED + "/" + p.ENTRY, schema="a22x-selection-v1")
    else:
        fields[PAIR] = True
    return fields


def changed(data, **updates):
    return p.canonical({**data, **updates})


def invalid_choices(source, pins):
    request = choice(source, pins)
    for name in request:
        yield p.canonical({k: v for k, v in request.items() if k != name})
    for key in (PAIR, "ofono", "mm_data_native", "mm_inbox_native"):
        for wrong in (False, 1, None, "true", [], {}):
            yield changed(request, **{key: wrong})
    for key in ("mm_cs_multi", "mm_mode_read", "ofono_native", "ofono_component", "unknown"):
        for wrong in (True, False):
            yield changed(request, **{key: wrong})
    for name in ("mm_native_sha256", "ofono_native_sha256", "manifest_sha256"):
        for wrong in (pins[1] if name != "mm_native_sha256" else pins[2], "3" * 64, "invalid"):
            yield changed(request, **{name: wrong})
    yield changed(request, fallback="boot")
    yield changed(request, mode="automatic")
    yield changed(request, source="other")
    yield p.canonical(request).replace(b"{", b'{"mm_ofono_pair":true,', 1)
    yield p.canonical(request).replace(b"{", b'{"mm_ofono_pai\\u0072":true,', 1)


def install(root):
    f.put(root / f.MARKER, b"synthetic-selector-inbox-v2\n", 0o600)
    boot = make_provider(root / rt.BOOT)
    package = make_provider(root / rt.PACKAGE)
    assert package == boot
    return boot


def expect_refusal(command, root, boot, request):
    f.put(root / rt.PREFERENCE, request, 0o600)
    reason = f.invoke(command, "select", root, boot, success=False)
    assert not (root / rt.SELECTED).exists()
    assert not list((root / "run").glob(".a22x-stage-*"))
    return reason


def check_published(command, root, pins, source, profile):
    import stat
    selected = root / rt.SELECTED
    f.put(root / rt.PREFERENCE, p.canonical(choice(source, pins, profile)), 0o600)
    receipt = p.canonical(expected(source, pins, profile))
    assert f.invoke(command, "select", root, pins[0], success=True) == receipt
    assert (root / rt.SELECTION_LOCK).read_bytes() == p.digest(receipt).encode("ascii")
    assert (selected / "selection.json").read_bytes() == receipt
    for name in (*MARKERS, "mm.cs.multi", "mm.mode.read"):
        marker = selected / name
        enabled = (name.startswith("ofono.") and profile != "manager" or
                   name.startswith("mm.") and name in MARKERS and profile != "adapter")
        assert marker.is_file() is enabled
        if enabled:
            assert marker.read_bytes() == b"1\n" and stat.S_IMODE(marker.stat().st_mode) == 0o644
    for item in (*p.MM_FILES, *p.NATIVE_FILES):
        mandatory = profile == "pair" or (item in p.MM_FILES) == (profile == "manager")
        assert (selected / item).is_file() is mandatory
    # A preference edit cannot alter the published snapshot.
    f.put(root / rt.PREFERENCE, b"{}\n", 0o600)
    assert f.invoke(command, "verify", root, pins[0], success=True) == receipt
    return receipt



def damaged(command, root, pins, receipt):
    wrong = 0
    selected = root / rt.SELECTED
    for name in MARKERS:
        marker = selected / name
        for contents, mode in ((b"1", 0o644), (b"0\n", 0o644), (b"1\n", 0o600)):
            f.put(marker, contents, mode)
            f.invoke(command, "verify", root, pins[0], success=False)
            wrong += 1
        marker.unlink()
        f.invoke(command, "verify", root, pins[0], success=False)
        wrong += 1
        f.put(marker, b"1\n")
    for item in (*p.MM_FILES, *p.NATIVE_FILES):
        path = selected / item
        raw = path.read_bytes()
        f.put(path, raw + b"\n", p.mode(item))
        f.invoke(command, "verify", root, pins[0], success=False)
        wrong += 1
        f.put(path, raw, p.mode(item))
    for name in ("mm.cs.multi", "mm.mode.read", "mm.ofono.pair"):
        path = selected / name
        f.put(path, b"1\n")
        f.invoke(command, "verify", root, pins[0], success=False)
        wrong += 1
        path.unlink()
    # Check receipt semantics independently from the checksum comparator.
    obj = p.decode(receipt)
    for name in (PAIR, "ofono", "mm_component", "mm_inbox_native", "mm_data_native",
                 "ofono_component", "ofono_native_sha256", "mm_native_sha256"):
        raw = p.canonical({k: v for k, v in obj.items() if k != name})
        f.put(selected / "selection.json", raw)
        f.put(root / rt.SELECTION_LOCK, p.digest(raw).encode("ascii"), 0o600)
        f.invoke(command, "verify", root, pins[0], success=False)
        wrong += 1
    f.put(selected / "selection.json", receipt)
    f.put(root / rt.SELECTION_LOCK, p.digest(receipt).encode("ascii"), 0o600)
    assert f.invoke(command, "verify", root, pins[0], success=True) == receipt
    return wrong


def main():
    import argparse
    import json
    import os
    from tempfile import TemporaryDirectory
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--sysroot", type=Path)
    parser.add_argument("--shipping", action="store_true", help="expect no approved pairs")
    args = parser.parse_args()
    command = (["qemu-aarch64", "-L", str(args.sysroot)] if args.sysroot else []) + [str(args.binary)]
    os.umask(0o022)
    accepted = wrong = tampered = 0
    for source in ("boot", "package"):
        with TemporaryDirectory() as work:
            root = Path(work)
            pins = install(root)
            if args.shipping:
                expect_refusal(command, root, pins[0], p.canonical(choice(source, pins)))
                wrong += 1
                continue
            for raw in invalid_choices(source, pins):
                expect_refusal(command, root, pins[0], raw)
                wrong += 1
            f.put(root / f.MARKER, b"synthetic-selector-mm-pending\n", 0o600)
            expect_refusal(command, root, pins[0], p.canonical(choice(source, pins)))
            wrong += 1
        # A writer may have appeared after the first check. Refuse publication
        # even if both components and the staged snapshot had already passed.
        with TemporaryDirectory() as work:
            root = Path(work)
            pins = install(root)
            f.put(root / f.MARKER, b"synthetic-selector-inbox-pending-late\n", 0o600)
            reason = expect_refusal(command, root, pins[0], p.canonical(choice(source, pins)))
            assert b"mm-transition-pending" in reason
            wrong += 1
        # Keep both exact descriptors while changing just the base manifest.
        for profile in ("pair", "manager"):
            with TemporaryDirectory() as work:
                root = Path(work)
                pins = install(root)
                provider = root / (rt.PACKAGE if source == "package" else rt.BOOT)
                raw = p.decode((provider / p.MANIFEST).read_bytes())
                raw["version"] = "0.2.1+rust.12"
                encoded = p.canonical(raw)
                f.put(provider / p.MANIFEST, encoded)
                mixed = (p.digest(encoded), *pins[1:])
                reason = expect_refusal(command, root, mixed[0] if source == "boot" else pins[0],
                                        p.canonical(choice(source, mixed, profile)))
                assert b"unreviewed-native-pair" in reason
                wrong += 1
        for profile in ("pair", "manager", "adapter"):
            with TemporaryDirectory() as work:
                root = Path(work)
                pins = install(root)
                receipt = check_published(command, root, pins, source, profile)
                if profile == "pair":
                    tampered += damaged(command, root, pins, receipt)
                accepted += 1
        for change in (dict(mm="0.1.8"), dict(mm="0.1.7"), dict(owner="0.1.5"),
                       dict(version="0.2.1+rust.12")):
            with TemporaryDirectory() as work:
                root = Path(work)
                pins = install(root)
                changed_provider = root / (rt.PACKAGE if source == "package" else rt.BOOT)
                candidate = make_provider(changed_provider, **change)
                expect_refusal(command, root, candidate[0] if source == "boot" else pins[0],
                               p.canonical(choice(source, candidate)))
                wrong += 1
    assert (accepted, wrong, tampered) == ((0, 2, 0) if args.shipping else (6, 130, 70))
    print(json.dumps(dict(result="OFFLINE_PASS", synthetic=True, physical="NOT_RUN",
                          shipping=args.shipping, admitted=accepted, refused=wrong,
                          tampered=tampered, selector=p.digest(args.binary.read_bytes())), sort_keys=True))


if __name__ == "__main__":
    main()
