#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Build and read one bounded, versioned A22x userspace payload.

Only the build host generates manifests. At boot, the selected digest comes
from the BOOT contract or an explicit local choice, never from the payload.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import struct
import sys
from dataclasses import dataclass

ABI = "a22x-16609-n084-inbox2-v1"
SCHEMA = "a22x-userspace-v1"
SCHEMA_V2 = "a22x-userspace-v2"
STATE = "a22x-state-v1"
BOARD = "samsung,a22x"
MANIFEST = "runtime.json"
DAEMON = "lib/a22x-d17-auto-v1/a22x-modemd.py"
ENTRY = "lib/a22x-modem/a22x-modemd.py"
BRIDGE = "libexec/a22x-hfp/a22x-hfp-bridge"
SIM = "bin/a22x-sim"
NATIVE_SCHEMA = "a22x-ofono-component-v1"
NATIVE_BINARY = "libexec/a22x-ofono/a22x-ofono-owner"
NATIVE_MANIFEST = "libexec/a22x-ofono/component.json"
NATIVE_FILES = (NATIVE_BINARY, NATIVE_MANIFEST)
MM_SCHEMA = "a22x-mm-component-v1"
MM_RECEIPT = "a22x-selection-v2"
MM_BINARY = "libexec/a22x-mm/a22x-modemd"
MM_DESCRIPTOR = "libexec/a22x-mm/component.json"
MM_FILES = (MM_BINARY, MM_DESCRIPTOR)
MM_PACKAGE = "a22x-modemd-native"
MM_VERSION = "0.1.0"
MM_RELEASE = MM_VERSION + "-2~debian13"
MM_AUDIO = "0.1.1"
MM_INBOX = "0.1.2"
MM_DATA = "0.1.3"
MM_RADIO = "0.1.4"
MM_USSD = "0.1.5"
# .8 uses the same explicit inbox/data selection as .5. Neither the interim
# .6, the withdrawn .7 nor their optional features are admitted by this profile.
MM_08 = "0.1.8"
MM_DATA_VERSIONS = (MM_DATA, MM_RADIO, MM_USSD, MM_08)
MM_INBOX_VERSIONS = (MM_INBOX, *MM_DATA_VERSIONS)
MM_RELEASES = {MM_VERSION: MM_RELEASE, MM_AUDIO: MM_AUDIO + "-1~debian13",
               **{v: v + "-1~debian13" for v in MM_INBOX_VERSIONS}}
# An earlier build rejected the two mandatory independent profile records.
# A fresh digest for its descriptor must not revive the same failed executable.
MM_REVOKED = "7241556856cfbcd0fd58fa265a318c9e53022a84c67ce6344d290acf0c175cd5"
# A withdrawn pre-release of the data owner must not be re-admitted by
# updating only its outer descriptor, source field or version number.
REVOKED_DATA_SOURCE = "adf1e96a36cbd00e5ca31d8ed5cb1a139ef7ecec"
REVOKED_DATA_BINARIES = {
    "945704f017a609c278e63e6eaf1deeecac8a92ee32a830dd66f64520e6fb53f3",
    "8180d2827f9d57b49e976a7ccb2b54957a616cd809129be34e9ac18197d38272",
    "4cfccebc61c99cf74a15357204241b480e0871bd6bfa2516b4214970349778b5",
}
# The withdrawn .7 service could send another DTMF digit after a call was
# placed on hold. Reject the old ELF and its source under any descriptor.
REVOKED_DTMF_SOURCE = "5971aa1a74b166c0f7caa3ee2eef68db988d91d7"
REVOKED_DTMF_SERVICE = "66065a9592e8a503ee577dc8012c6896af46c3a4a99fe9bfca62d704003b802f"
LANES = ("lib/a22x-volte", "lib/a22x-volte2")
MEDIA = tuple(f"{lane}/media-stock.json" for lane in LANES)
# Only runtime code is selected. Never recursively copy a checkout, package,
# device captures, test commands, bytecode, .ko files or a former release.
FILES = (
    SIM, BRIDGE, "libexec/a22x-hfp/d16_select.py",
    DAEMON, "lib/a22x-d17-auto-v1/lib/sim2_profile.py",
    *(f"lib/a22x-modem/{n}" for n in (
        "a22x-callaudio", "a22x-notify.py", "a22x-ofono.py",
        "a22x-sim2-kick.py", "a22x-voice", "a22x_mms.py", "a22x_sms.py",
        "d16_route.py", "firewall.sh", "sms_store.sh")),
    *(f"{lane}/{n}" for lane in LANES for n in (
        "a22x-ims-net.sh", "a22x_ims.py", "call_out.py", "dialplan.py", "ims-up.sh",
        "ims.py", "reg_event.py", "reginfo.py", "volte_call.py", "volte_in.py")),
)
VOICE = "lib/a22x-modem/a22x-voice"
CALLAUDIO = "lib/a22x-modem/a22x-callaudio"
NOTIFY = "lib/a22x-modem/a22x-notify"
KICK = "lib/a22x-modem/a22x-sim2-kick"
HFP_SELECT = "libexec/a22x-hfp/hfp-select"
V2_REPLACEMENTS = {
    "libexec/a22x-hfp/d16_select.py": HFP_SELECT,
    NOTIFY + ".py": NOTIFY,
    KICK + ".py": KICK,
}
# The retired route helper had exactly one consumer, the v1 Python voice process.
FILES_V2 = tuple(V2_REPLACEMENTS.get(name, name) for name in FILES
                 if name != "lib/a22x-modem/d16_route.py")
ELF_V2 = (SIM, BRIDGE, CALLAUDIO, VOICE, NOTIFY, KICK, HFP_SELECT)
V2_COMMANDS = ("aplay", "arecord", "sha256sum")
V2_LIBRARIES = ("libdbus-1.so.3", "libgcc_s.so.1", "libc.so.6", "libm.so.6")
REQUIRES = {
    "arch": "aarch64", "board": BOARD, "uapi": ABI, "state": STATE,
    "python_min": "3.12", "dbus": "Gio-2.0",
    "commands": ["nmcli", "ip", "sysctl", "iptables", "ip6tables", "amixer",
                 "systemctl", "journalctl", "pw-dump", "pw-record", "insmod", "rmmod"],
    "libraries": ["libasound.so.2", "libpipewire-0.3.so.0",
                  "libsamplerate.so.0", "libsbc.so.1"],
    "services": ["dbus.service", "NetworkManager.service", "bluetooth.service"],
    "user_services": ["pipewire.service", "wireplumber.service"],
}
REQUIRES_V2 = {**REQUIRES, "glibc_min": "2.39",
               "commands": [*REQUIRES["commands"], *V2_COMMANDS],
               "libraries": [*REQUIRES["libraries"], *V2_LIBRARIES]}
MAX_FILE = 4 << 20
MAX_SET = 16 << 20


class Refused(Exception):
    """Fixed diagnostic only. Do not copy raw input or subscriber data to logs."""


def need(ok, category):
    if not ok:
        raise Refused(category)


def inventory(schema):
    need(schema in (SCHEMA, SCHEMA_V2), "wrong-schema")
    return FILES_V2 if schema == SCHEMA_V2 else FILES


def requirements(schema):
    need(schema in (SCHEMA, SCHEMA_V2), "wrong-schema")
    return REQUIRES_V2 if schema == SCHEMA_V2 else REQUIRES


def validate_libc(value):
    match = re.fullmatch(r"glibc ([0-9]{1,3})[.]([0-9]{1,3})", value) if type(value) is str else None
    need(match and tuple(map(int, match.groups())) >= tuple(map(int, REQUIRES_V2["glibc_min"].split("."))),
         "wrong-glibc")


def digest(blob):
    return hashlib.sha256(blob).hexdigest()


def sha(value):
    return type(value) is str and re.fullmatch("[0-9a-f]{64}", value) is not None


def canonical(obj):
    return (json.dumps(obj, sort_keys=True, separators=(",", ":"), allow_nan=False)
            + "\n").encode("ascii")


def decode(raw):
    def pairs(items):
        d = dict(items)
        need(len(d) == len(items), "duplicate-key")
        return d

    def invalid(_):
        raise Refused("bad-number")

    try:
        value = json.loads(raw.decode("utf-8"), object_pairs_hook=pairs, parse_constant=invalid)
    except (ValueError, RecursionError):
        raise Refused("invalid-json") from None
    need(type(value) is dict, "invalid-object")
    return value


def metadata(st, owner, directory):
    kind = stat.S_ISDIR if directory else stat.S_ISREG
    need(kind(st.st_mode) and st.st_uid == owner and not st.st_mode & 0o6022,
         "untrusted-directory" if directory else "untrusted-file")
    if not directory:
        need(st.st_nlink == 1, "aliased-file")


def read(root, rel, *, owner=0, limit=MAX_FILE, private=False):
    """Read from a trusted root using relative handles, including under apt upgrades."""
    parts = rel.split("/")
    need(all(p not in ("", ".", "..") for p in parts), "invalid-path")
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        fd = os.open(root, flags | os.O_DIRECTORY)
        try:
            for i, part in enumerate(parts):
                metadata(os.fstat(fd), owner, True)
                child = os.open(part, flags | (os.O_DIRECTORY if i < len(parts)-1 else 0), dir_fd=fd)
                os.close(fd)
                fd = child
            start = os.fstat(fd)
            metadata(start, owner, False)
            need(0 < start.st_size <= limit, "bad-size")
            if private:
                need(stat.S_IMODE(start.st_mode) == 0o600, "private-mode")
            with os.fdopen(fd, "rb", closefd=False) as f:
                data = f.read(start.st_size + 1)
            end = os.fstat(fd)
            need(len(data) == start.st_size == end.st_size
                 and start.st_ctime_ns == end.st_ctime_ns, "changed-file")
            return data
        finally:
            os.close(fd)
    except FileNotFoundError:
        raise Refused("missing-file") from None
    except OSError:
        raise Refused("unreadable-file") from None


def check_arm64(b, category):
    # The shipped PIE is a little-endian 64-bit AArch64 ET_DYN executable.
    need(len(b) >= 64 and b[:7] == b"\x7fELF\x02\x01\x01"
         and struct.unpack_from("<HHI", b, 16) == (3, 183, 1)
         and struct.unpack_from("<Q", b, 24)[0] > 0, category)


def check_bridge(b):
    check_arm64(b, "wrong-bridge-elf")


def valid_version(v):
    return type(v) is str and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9.+~-]{0,62}", v)


def record(b):
    return {"size": len(b), "sha256": digest(b)}


@dataclass(frozen=True)
class Payload:
    version: str
    manifest: bytes
    files: dict[str, bytes]
    schema: str = SCHEMA


def assemble(root, version, *, owner, lint=False, schema=SCHEMA):
    need(valid_version(version), "invalid-version")
    files = {}
    total = 0
    for name in inventory(schema):
        b = read(root, name, owner=owner, limit=min(MAX_FILE, MAX_SET-total))
        total += len(b)
        if name == BRIDGE:
            check_bridge(b)
        elif schema == SCHEMA_V2 and name in ELF_V2:
            check_arm64(b, "wrong-userspace-elf")
        elif lint and (name.endswith(".py") or b.startswith(b"#!/usr/bin/env python3")):
            try:
                compile(b, name, "exec", dont_inherit=True)
            except (SyntaxError, ValueError, RecursionError):
                raise Refused("invalid-python") from None
        files[name] = b
    manifest = canonical({
        "schema": schema, "version": version, "requires": requirements(schema),
        "files": {p: record(b) for p, b in files.items()},
    })
    return Payload(version, manifest, files, schema)


def verify(root, expected, *, owner=0):
    need(sha(expected), "unqualified-digest")
    raw = read(root, MANIFEST, owner=owner, limit=32768)
    need(digest(raw) == expected, "manifest-digest")
    manifest = decode(raw)
    schema = manifest.get("schema")
    need(manifest.get("requires") == requirements(schema), "incompatible-runtime")
    image = assemble(root, manifest.get("version"), owner=owner, schema=schema)
    need(image.manifest == raw, "payload-mismatch")
    return image


def native_ofono(root, expected, *, owner=0):
    """Two opt-in files with their own pin. Neither is in the v1 manifest."""
    need(sha(expected), "unqualified-ofono-digest")
    raw = read(root, NATIVE_MANIFEST, owner=owner, limit=4096)
    need(digest(raw) == expected, "ofono-component-digest")
    obj = decode(raw)
    version = obj.get("version")
    source = obj.get("source_commit")
    lock = obj.get("cargo_lock_sha256")
    need(valid_version(version) and type(source) is str and
         re.fullmatch(r"[a-f0-9]{40}", source) and sha(lock), "ofono-component-provenance")
    binary = read(root, NATIVE_BINARY, owner=owner)
    check_arm64(binary, "wrong-ofono-elf")
    entry = Path(NATIVE_BINARY).name
    expected_manifest = {
        "schema": NATIVE_SCHEMA, "component": "a22x-ofono-native", "version": version,
        "architecture": "arm64", "entry": entry, "files": {entry: record(binary)},
        "source_commit": source, "cargo_lock_sha256": lock,
        "requires": {"manager": "org.freedesktop.ModemManager1",
                     "authority": "org.a22x.ModemAuthority1", "authority_version": 1,
                     "only_provider": "org.ofono", "explicit_selection": True},
        "automatic_activation": False, "selectable_by_userspace_v1": False,
    }
    need(raw == canonical(expected_manifest), "ofono-component-mismatch")
    files = {NATIVE_MANIFEST: raw, NATIVE_BINARY: binary}
    for path in files:
        need(stat.S_IMODE((root / path).lstat().st_mode) == mode(path), "ofono-component-mode")
    return files


def mm_descriptor(binary, source, lock, *, version=MM_VERSION):
    """Canonical independent component. The Rust MM does not replace the base manifest."""
    need(type(source) is str and re.fullmatch(r"[a-f0-9]{40}", source)
         and sha(lock), "mm-component-provenance")
    need(type(version) is str and version in MM_RELEASES, "mm-component-version")
    check_arm64(binary, "wrong-mm-elf")
    file_record = record(binary)
    need(file_record["sha256"] not in (MM_REVOKED, REVOKED_DTMF_SERVICE)
         and file_record["sha256"] not in REVOKED_DATA_BINARIES
         and source not in (REVOKED_DATA_SOURCE, REVOKED_DTMF_SOURCE), "revoked-mm-binary")
    entry = Path(MM_BINARY).name
    return canonical({
        "schema": MM_SCHEMA, "component": MM_PACKAGE, "version": version,
        "architecture": "arm64", "entry": entry, "files": {entry: file_record},
        "source_commit": source, "cargo_lock_sha256": lock,
        "requires": {"explicit_selection": True, "only_provider": "org.freedesktop.ModemManager1",
                     "run_ns": "u64-decimal", "selection": MM_RECEIPT, "userspace": SCHEMA_V2},
        "automatic_activation": False,
    })


def native_mm(root, expected, *, owner=0, inbox=False, data=False):
    """Verify both files against one independently accepted component digest."""
    need(sha(expected), "unqualified-mm-digest")
    raw = read(root, MM_DESCRIPTOR, owner=owner, limit=4096)
    need(digest(raw) == expected, "mm-component-digest")
    obj = decode(raw)
    version = obj.get("version")
    need(type(inbox) is bool and inbox == (version in MM_INBOX_VERSIONS), "mm-inbox-version")
    need(type(data) is bool and data == (version in MM_DATA_VERSIONS), "mm-data-version")
    binary = read(root, MM_BINARY, owner=owner)
    need(raw == mm_descriptor(binary, obj.get("source_commit"), obj.get("cargo_lock_sha256"),
                              version=version),
         "mm-component-mismatch")
    directory = root / Path(MM_DESCRIPTOR).parent
    need(set(os.listdir(directory)) == {Path(name).name for name in MM_FILES},
         "mm-component-inventory")
    for path in MM_FILES:
        need(stat.S_IMODE((root / path).lstat().st_mode) == mode(path), "mm-component-mode")
    return {MM_BINARY: binary, MM_DESCRIPTOR: raw}


def stage_package(src, dest, version, bridge, *, schema=SCHEMA):
    """Build only. The package source need not contain the compiled bridge."""
    dest.mkdir(parents=True, exist_ok=False)
    for name in inventory(schema):
        source = bridge if name == BRIDGE else src / name
        need(source.is_file() and not source.is_symlink(), "incomplete-staging")
        dst = dest / name
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes(source.read_bytes())
        dst.chmod(mode(name))
    image = assemble(dest, version, owner=os.geteuid(), lint=True, schema=schema)
    (dest / MANIFEST).write_bytes(image.manifest)
    return digest(image.manifest)


def mode(name):
    return 0o644 if name.endswith(".py") or name in (NATIVE_MANIFEST, MM_DESCRIPTOR) else 0o755


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    pack = sub.add_parser("package")
    pack.add_argument("src", type=Path)
    pack.add_argument("dest", type=Path)
    pack.add_argument("version")
    pack.add_argument("bridge", type=Path)
    pack.add_argument("--schema", choices=(SCHEMA, SCHEMA_V2), default=SCHEMA)
    check = sub.add_parser("verify")
    check.add_argument("root", type=Path)
    check.add_argument("digest")
    args = parser.parse_args()
    if args.command == "package":
        print(stage_package(args.src, args.dest, args.version, args.bridge, schema=args.schema))
    else:
        p = verify(args.root, args.digest, owner=os.geteuid())
        print(f"verified {p.version} ({len(p.files)} files, {ABI})")


if __name__ == "__main__":
    try:
        main()
    except Refused as e:
        sys.exit(f"payload refused: {e}")
