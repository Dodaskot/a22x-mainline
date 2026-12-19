#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Review and commit one preference on a running, standalone Debian system.

Installer tool only. No package transactions, service operations or writes to
/run. The running selection receipt identifies the snapshot, not its health.
Keep the reviewed plan outside the target before committing it.
"""
import argparse
from contextlib import contextmanager, ExitStack
import fcntl
import os
from pathlib import Path
import secrets
import stat
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import debian_package as deb
import enrollment
import payload as p
import runtime as rt
import runtime_update as update

SCHEMA = "a22x-next-boot-v1"
NAME = "runtime.json"
MAX_PLAN = 16384
PREVIOUS_V2 = (
    "7c30301c14198ee5c29e1f704509826dd621830d4dca71811fc4076e7e2414a9",
    "98c6a95a15fe77343284f135740b8c3a3f35adcbeac340d095c07b16ec5bd177",
)
PREVIOUS_MM_V2 = (
    "837ffd46f28b695a6c4597098c0741a541ab3ebff40576963b31afcfd6ab481e",
    "5062eaf0cb6de01c6c2267b7470d99e8cc48f60d580f67153fddd526d099098b",
)
PREVIOUS_MANAGERS = (p.MM_VERSION, p.MM_AUDIO, p.MM_INBOX, p.MM_DATA, p.MM_RADIO)
# .9 to .11 share the .5 validator. The paired .11 BOOT has its own runtime.
# Admit only these exact combinations, including SAFE for a cold rollback.
USSD_PAYLOAD = "dd050f3483f2a730e94cd11b4fb8d64d399d20dce1cf77edd433464a986a798a"
USSD_SELECTORS = (
    (PREVIOUS_MM_V2[0], USSD_PAYLOAD),
    ("32e73a4edabf3f8401d0712c39882b40b01d988f48e8e6ccfea7aaaedae78c6f", USSD_PAYLOAD),
)
USSD_MANAGERS = (*PREVIOUS_MANAGERS, p.MM_USSD)


def record(raw, mode=None):
    if raw is None:
        p.need(mode is None, "missing-preference-mode")
        return {"sha256": None, "text": None, "mode": None}
    p.need(type(raw) is bytes and 0 < len(raw) <= 1024, "choice-size")
    p.need(type(mode) is int and mode in (0o600, 0o644), "bad-preference-mode")
    rt.preference(raw)
    return {"sha256": p.digest(raw), "text": raw.decode("utf-8"), "mode": mode}


def unpack(row):
    p.need(type(row) is dict and "text" in row and "mode" in row, "bad-backup")
    text = row["text"]
    p.need(text is None or type(text) is str, "bad-backup")
    raw = None if text is None else text.encode("utf-8")
    p.need(row == record(raw, row["mode"]), "bad-backup")
    return raw


@contextmanager
def locked(root, owner):
    # Reuse existing directories and dpkg locks. Never create a lock file.
    fd = os.open(root, enrollment.DIRECTORY)
    with ExitStack() as stack:
        stack.callback(os.close, fd)
        p.metadata(os.fstat(fd), owner, True)
        etc = stack.enter_context(enrollment._directory(fd, "etc", owner))
        try:
            fcntl.flock(etc, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise p.Refused("selection-busy") from None
        parent = fd
        for part in ("var", "lib", "dpkg"):
            parent = stack.enter_context(enrollment._directory(parent, part, owner))
        for name in ("lock-frontend", "lock"):
            lock = os.open(name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC,
                           dir_fd=parent)
            stack.callback(os.close, lock)
            p.metadata(os.fstat(lock), owner, False)
            try:
                fcntl.lockf(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
            except (BlockingIOError, PermissionError):
                raise p.Refused("package-manager-busy") from None
        yield etc


def current(root, etc, owner):
    p.need(os.path.samestat((root / "etc").lstat(), os.fstat(etc)), "etc-changed")
    p.metadata(os.fstat(etc), owner, True)
    if "a22x" not in os.listdir(etc):
        return record(None)
    with enrollment._directory(etc, "a22x", owner) as directory:
        if NAME not in os.listdir(directory):
            return record(None)
        before = os.stat(NAME, dir_fd=directory, follow_symlinks=False)
        p.metadata(before, owner, False)
        p.need(before.st_dev == os.fstat(directory).st_dev, "foreign-image-mount")
        if owner == 0:
            p.need(before.st_gid == 0, "preference-group")
        raw = p.read(root, rt.PREFERENCE, owner=owner, limit=1024)
        after = os.stat(NAME, dir_fd=directory, follow_symlinks=False)
        p.need(os.path.samestat(before, after) and before.st_ctime_ns == after.st_ctime_ns,
               "changed-file")
        return record(raw, stat.S_IMODE(after.st_mode))


def selector_supports(installed, current_pair, manager, manager_version):
    """Keep earlier selectors available for SAFE and only their qualified managers."""
    if installed == PREVIOUS_V2:
        return not manager
    if installed == PREVIOUS_MM_V2:
        return not manager or manager_version in PREVIOUS_MANAGERS
    if installed in USSD_SELECTORS:
        return not manager or manager_version in USSD_MANAGERS
    return installed == current_pair and (not manager or
                                          (type(manager_version) is str and manager_version in p.MM_RELEASES))


def require_v2_selector(root, owner, *, manager=False, inbox=False, manager_version=None):
    """A userspace-only update cannot upgrade the running BOOT selector."""
    rt.kick_layout(root, owner)
    installed = tuple(p.digest(p.read(root, rt.BOOT + "/libexec/" + rel, owner=owner, limit=1 << 20))
                      for rel in ("a22x-runtime.py", "payload.py"))
    current_pair = tuple(p.digest(Path(source).read_bytes()) for source in (rt.__file__, p.__file__))
    p.need(selector_supports(installed, current_pair, manager, manager_version), "v2-needs-selector")
    if manager:
        rt.mm_ready(root, owner, inbox=inbox)


def running(root, owner, boot_pin):
    rt.trusted_root(root, rt.BOOT, owner)
    boot = p.verify(root / rt.BOOT, boot_pin, owner=owner)
    if boot.schema == p.SCHEMA_V2:
        require_v2_selector(root, owner)
    fallback = rt.preference(p.read(root, rt.DEFAULT, owner=owner, limit=1024))
    p.need(fallback.source == "boot", "not-standalone-boot")
    raw = p.read(root, rt.SELECTED + "/selection.json", owner=owner, limit=2048)
    lock = p.read(root, rt.SELECTION_LOCK, owner=owner, limit=64, private=True)
    p.need(lock == p.digest(raw).encode("ascii"), "selection-receipt")
    active = p.decode(raw)
    manager = rt.mm_selection(root / rt.SELECTED, owner, active, raw)
    p.need(active.get("state") == "selected"
           and active.get("source") in ("boot", "package") and p.valid_version(active.get("version"))
           and active.get("uapi") == p.ABI and active.get("state_schema") == p.STATE
           and active.get("root") == "/" + rt.SELECTED
           and type(active.get("ofono")) is bool and p.sha(active.get("manifest_sha256")),
           "wrong-selection")
    if active["source"] == "boot":
        p.need(active["manifest_sha256"] == boot_pin and active["version"] == boot.version,
               "wrong-boot")
    result = {"receipt_sha256": p.digest(raw), **{k: active[k] for k in (
        "source", "version", "ofono", "manifest_sha256")}}
    if "userspace_schema" in active:
        manifest = p.read(root, rt.SELECTED + "/" + p.MANIFEST, owner=owner, limit=32768)
        p.need(p.digest(manifest) == active["manifest_sha256"], "snapshot-integrity")
        result["userspace_schema"] = rt.selected_schema(active, p.decode(manifest))
        manager_version = None
        if manager:
            descriptor = p.read(root / rt.SELECTED, p.MM_DESCRIPTOR, owner=owner, limit=4096)
            p.need(p.digest(descriptor) == active["mm_native_sha256"], "mm-component-digest")
            manager_version = p.decode(descriptor).get("version")
        require_v2_selector(root, owner, manager=manager, inbox=active.get("mm_inbox_native") is True,
                            manager_version=manager_version)
    if manager:
        result["mm_native_sha256"] = active["mm_native_sha256"]
        if active.get("mm_inbox_native") is True:
            result["mm_inbox_native"] = True
        if active.get("mm_data_native") is True:
            result["mm_data_native"] = True
    if "ofono_component" in active:
        p.need(active["ofono_component"] == p.NATIVE_SCHEMA and rt.native_layout(root, owner),
               "wrong-ofono-unit")
        result["ofono_component"] = p.NATIVE_SCHEMA
    if "ofono_native_sha256" in active:
        p.need("ofono_component" in result and active["ofono"], "wrong-selection")
        p.native_ofono(root / rt.SELECTED, active["ofono_native_sha256"], owner=owner)
        p.need(p.read(root, rt.SELECTED + "/ofono.native", owner=owner, limit=2) == b"1\n",
               "ofono-native-marker")
        result["ofono_native_sha256"] = active["ofono_native_sha256"]
    return result


def installed_version(root, owner, version, *, manager=False):
    # Read only the passive package's stanza. No maintainer scripts or apt calls.
    status = p.read(root, "var/lib/dpkg/status", owner=owner, limit=64 << 20)
    bundle = not manager and version in deb.BUNDLES
    if bundle:
        # A complete .8 owns both MM files itself. Decline an interrupted
        # transition, never resolve the conflict by removing another package.
        conflict = b"Package: " + p.MM_PACKAGE.encode("ascii") + b"\n"
        p.need(not any(row.startswith(conflict) for row in status.split(b"\n\n")),
               "ambiguous-mm-package")
    prefix = b"Package: " + (p.MM_PACKAGE if manager else deb.NAME).encode("ascii") + b"\n"
    rows = [row for row in status.split(b"\n\n") if row.startswith(prefix)]
    p.need(len(rows) == 1, "package-not-installed")
    def field(name):
        values = [x[len(name):] for x in rows[0].splitlines() if x.startswith(name)]
        p.need(len(values) == 1, "package-metadata")
        return values[0]
    p.need(field(b"Status: ") == b"install ok installed"
           and field(b"Architecture: ") == b"arm64", "package-not-configured")
    full = field(b"Version: ").decode("ascii")
    accepted = ((deb.version(version, "debian13"),) if bundle else
                (p.MM_RELEASES.get(version),) if manager else
                (deb.version(version, "debian13"), version + "-3~debian13"))
    p.need(full in accepted, "wrong-debian-version")
    return full


def mm_stopped(root, owner):
    p.need(root == Path("/") and owner == 0, "cannot-check-mm-retirement")
    rt.mm_dispatch(root, owner).service(rt, starting=False)
    state, pid, restarts = rt.unit_fields(rt.DAEMON_UNIT, "ActiveState", "MainPID", "NRestarts")
    p.need(state in ("inactive", "failed") and (pid, restarts) == ("0", "0"),
           "mm-still-running")


def plan(root, etc, owner, boot_pin, before_sha, after, *, version=None):
    active = running(root, owner, boot_pin)
    before = current(root, etc, owner)
    p.need(before["sha256"] == before_sha, "stale-choice")
    p.need(before != after, "already-selected")
    rt.check_counter(root, owner)
    raw = unpack(after)
    selected = rt.preference(raw if raw is not None else p.read(
        root, rt.DEFAULT, owner=owner, limit=1024))
    rt.native_idle(root, owner)
    rt.mm_idle(root, owner)
    if "mm_native_sha256" in active:
        mm_stopped(root, owner)
    for provider in (rt.MM, rt.OFONO) if selected.enable_ofono else (rt.MM,):
        rt.stock_files(root, provider, owner=owner)
    package = None
    bundle = None
    if selected.source == "package":
        rt.trusted_root(root, rt.PACKAGE, owner)
        item = p.verify(root / rt.PACKAGE, selected.pin, owner=owner)
        if item.schema == p.SCHEMA_V2:
            require_v2_selector(root, owner)
        p.need(version is None or version == item.version, "wrong-version")
        package = installed_version(root, owner, item.version)
        bundle = deb.BUNDLES.get(item.version)
        if bundle is not None:
            p.need(selected.pin == bundle.manifest and
                   selected.ofono_native_sha256 in (None, bundle.ofono) and
                   selected.mm_native_sha256 in (None, bundle.mm), "wrong-bundle-pins")
    if selected.ofono_native_sha256:
        p.need(active.get("ofono_component") == p.NATIVE_SCHEMA or
               ("mm_native_sha256" in active and rt.native_layout(root, owner)),
               "native-ofono-needs-selector")
        source = rt.PACKAGE if selected.source == "package" else rt.BOOT
        p.native_ofono(root / source, selected.ofono_native_sha256, owner=owner)
    if selected.mm_native_sha256:
        if selected.source == "package":
            source = rt.PACKAGE
        else:
            source = rt.BOOT
            item = p.verify(root / source, boot_pin, owner=owner)
        p.need(item.schema == p.SCHEMA_V2, "native-mm-unavailable")
        component = p.native_mm(root / source, selected.mm_native_sha256, owner=owner,
                                inbox=selected.mm_inbox_native, data=selected.mm_data_native)
        manager_version = p.decode(component[p.MM_DESCRIPTOR])["version"]
        require_v2_selector(root, owner, manager=True, inbox=selected.mm_inbox_native,
                            manager_version=manager_version)
        if selected.source == "package":
            if bundle is not None:
                p.need(manager_version == bundle.mm_version, "wrong-bundle-manager")
            else:
                installed_version(root, owner, manager_version, manager=True)
    return {"schema": SCHEMA, "boot_manifest_sha256": boot_pin, "running": active,
            "before": before, "after": after, "next": update.describe(raw),
            "debian_version": package}


def reviewed(raw, expected, boot_pin):
    p.need(len(raw) <= MAX_PLAN and p.digest(raw) == expected, "wrong-plan-digest")
    obj = p.decode(raw)
    p.need(obj.get("schema") == SCHEMA and obj.get("boot_manifest_sha256") == boot_pin
           and set(obj) == {"schema", "boot_manifest_sha256", "running", "before", "after",
                            "next", "debian_version"} and p.canonical(obj) == raw, "bad-plan")
    unpack(obj["before"])
    p.need(update.describe(unpack(obj["after"])) == obj["next"], "bad-plan")
    return obj


def publish(root, etc, owner, before, after):
    raw = unpack(after)
    p.need(current(root, etc, owner) == before, "stale-choice")
    if "a22x" not in os.listdir(etc):
        p.need(before == record(None) and raw is not None, "stale-choice")
        os.mkdir("a22x", 0o755, dir_fd=etc)
        os.fsync(etc)
    with enrollment._directory(etc, "a22x", owner) as directory:
        temporary = None
        try:
            if raw is not None:
                name = ".next-boot-" + secrets.token_hex(16)
                fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
                             | os.O_CLOEXEC, 0o600, dir_fd=directory)
                temporary = name
                with os.fdopen(fd, "wb") as file:
                    os.fchmod(fd, after["mode"])
                    p.need(file.write(raw) == len(raw), "short-write")
                    file.flush()
                    os.fsync(fd)
            p.need(current(root, etc, owner) == before and
                   os.path.samestat((root / "etc/a22x").lstat(), os.fstat(directory)), "stale-choice")
            if raw is None:
                os.unlink(NAME, dir_fd=directory)
            elif before["text"] is None:
                enrollment._publish_first(directory, temporary)
            else:
                os.replace(temporary, NAME, src_dir_fd=directory, dst_dir_fd=directory)
            temporary = None
            os.fsync(directory)
        finally:
            if temporary is not None:
                os.unlink(temporary, dir_fd=directory)
    p.need(current(root, etc, owner) == after, "inspect-after-commit")


def execute(root, owner, boot_pin, action, *, previous=None, request=None,
            version=None, input_bytes=None, digest=None):
    with locked(root, owner) as etc:
        if action == "inspect":
            return {"running": running(root, owner, boot_pin),
                    "pending": update.describe(unpack(current(root, etc, owner)))}
        if action in ("apply", "restore"):
            old = reviewed(input_bytes, digest, boot_pin)
            if action == "restore":
                p.need(current(root, etc, owner) == old["after"], "stale-choice")
                return plan(root, etc, owner, boot_pin, old["after"]["sha256"], old["before"])
            fresh = plan(root, etc, owner, boot_pin, old["before"]["sha256"], old["after"])
            p.need(p.canonical(fresh) == input_bytes, "plan-changed")
            rt.mm_idle(root, owner)
            publish(root, etc, owner, fresh["before"], fresh["after"])
            return {"scope": "next-boot", "pending": fresh["next"], "running": fresh["running"]}
        p.need(action in ("boot", "package") and rt.preference(request).source == action,
               "bad-source")
        if action == "package":
            p.need(p.valid_version(version), "invalid-version")
        return plan(root, etc, owner, boot_pin, previous, record(request, 0o600), version=version)


def cli():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--boot-sha256", required=True)
    cmds = parser.add_subparsers(dest="action", required=True)
    cmds.add_parser("inspect")
    for action in ("boot", "package", "restore", "apply"):
        cmd = cmds.add_parser(action)
        if action != "apply":
            cmd.add_argument("--dry-run", action="store_true", required=True)
        if action in ("restore", "apply"):
            cmd.add_argument("--plan-sha256", required=True)
        else:
            cmd.add_argument("--ofono", choices=("yes", "no"), required=True)
            cmd.add_argument("--ofono-native-sha256")
            cmd.add_argument("--mm-native-sha256")
            cmd.add_argument("--mm-inbox-native", action="store_true", default=None)
            cmd.add_argument("--mm-data-native", action="store_true", default=None)
            cmd.add_argument("--previous", required=True)
            if action == "package":
                cmd.add_argument("--version", required=True)
                cmd.add_argument("--manifest-sha256", required=True)
                cmd.add_argument("--fallback", choices=("boot", "refuse"), required=True)
    args = parser.parse_args()
    p.need(os.geteuid() == os.getegid() == 0 and os.uname().machine == "aarch64"
           and sys.flags.isolated and sys.flags.dont_write_bytecode, "standalone-debian-required")
    extra = {}
    if args.action in ("boot", "package"):
        extra = dict(previous=None if args.previous == "absent" else args.previous,
                     version=getattr(args, "version", None),
                     request=update.request(args.action, args.ofono == "yes",
                                            pin=getattr(args, "manifest_sha256", None),
                                            ofono_native_sha256=args.ofono_native_sha256,
                                            mm_native_sha256=args.mm_native_sha256,
                                            mm_inbox_native=args.mm_inbox_native,
                                            mm_data_native=args.mm_data_native,
                                            fallback=getattr(args, "fallback", None)))
    if args.action in ("restore", "apply"):
        extra = dict(digest=args.plan_sha256, input_bytes=sys.stdin.buffer.read(MAX_PLAN + 1))
    result = execute(Path("/"), 0, args.boot_sha256, args.action, **extra)
    sys.stdout.buffer.write(p.canonical(result))


if __name__ == "__main__":
    try:
        cli()
    except (p.Refused, OSError, UnicodeError) as error:
        reason = str(error) if isinstance(error, p.Refused) else "io-inspect-before-retry"
        print("REFUSED", reason, file=sys.stderr)
        raise SystemExit(1)
