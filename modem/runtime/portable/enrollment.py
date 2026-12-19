# SPDX-License-Identifier: GPL-2.0-or-later
"""Recovery library for *inactive* roots supplied by the installer.

No device discovery, partition access, live-root CLI or daemon access. Recovery
must authenticate the target, image, transport and update package first. Never
call seed_new_image during migration or reinstallation. The function only
belongs in a blank filesystem build, before it is assigned to a device.
"""
from contextlib import contextmanager, ExitStack
import ctypes
import errno
import fcntl
import os
from pathlib import Path
import stat
import tempfile

import payload as p
import runtime as rt

DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC


@contextmanager
def _directory(parent_fd, name, owner):
    child = os.open(name, DIRECTORY, dir_fd=parent_fd)
    try:
        info = os.fstat(child)
        p.metadata(info, owner, True)
        p.need(info.st_dev == os.fstat(parent_fd).st_dev, "foreign-image-mount")
        yield child
    finally:
        os.close(child)


@contextmanager
def _inactive(fd, owner):
    # Reopen "." to acquire our own flock without altering a caller-held lock.
    with _directory(fd, ".", owner) as root, ExitStack() as stack:
        path = Path("/proc/self/fd") / str(root)
        p.need(not path.samefile("/"), "live-root")
        try:
            fcntl.flock(root, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise p.Refused("image-busy") from None
        def enter(parent, name):
            return stack.enter_context(_directory(parent, name, owner))

        run = enter(root, "run")
        etc = enter(root, "etc")
        varlib = enter(enter(root, "var"), "lib")
        p.need(not os.listdir(run) and not os.path.samestat(os.fstat(etc), os.stat("/etc"))
               and not os.path.samestat(os.fstat(varlib), os.stat("/var/lib")), "live-state")
        yield path, etc, varlib


def seed_new_image(image_fd, *, owner=0):
    """Populate an installer-owned blank root image exactly once.

    An interrupted build must be discarded. Never repair a missing counter.
    No backup, prior device state or existing install is accepted here.
    """
    with _inactive(image_fd, owner) as (root, etc, varlib):
        p.need(not any(name.lower().startswith("a22x") for folder in (varlib, etc)
                       for name in os.listdir(folder)), "existing-device-state")
        if "machine-id" in os.listdir(etc):
            fd = os.open("machine-id", os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK,
                         dir_fd=etc)
            try:
                p.metadata(os.fstat(fd), owner, False)
                p.need(os.read(fd, 16) in (b"", b"uninitialized\n"), "initialized-root")
            finally:
                os.close(fd)
        # mkdir is exclusive. A later invocation cannot silently repair or
        # reset a missing counter, even if a crash interrupts this block.
        os.mkdir("a22x-modem", 0o700, dir_fd=varlib)
        os.fsync(varlib)
        with _directory(varlib, "a22x-modem", owner) as directory:
            flags = os.O_CREAT | os.O_EXCL | os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC
            fd = os.open("attempts", flags, 0o600, dir_fd=directory)
            try:
                p.need(os.write(fd, b"0") == 1, "image-short-write")
                os.fsync(fd)
                p.need(os.pread(fd, 2, 0) == b"0", "image-readback")
            finally:
                os.close(fd)
            os.fsync(directory)
        rt.check_counter(root.resolve(strict=True), owner)


def _publish_first(target, source):
    """Atomic no-replace publication on Linux, with no second link to the inode.

    The selector rejects hardlinks. A crash between link() and unlink() would
    otherwise leave a complete but permanently unreadable first preference.
    """
    try:
        rename = ctypes.CDLL(None, use_errno=True).renameat2
    except AttributeError:
        raise p.Refused("atomic-choice-unavailable") from None
    rename.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint)
    rename.restype = ctypes.c_int
    rename_noreplace = 1
    if rename(target, os.fsencode(source), target, b"runtime.json", rename_noreplace):
        error = ctypes.get_errno()
        if error == errno.EEXIST:
            raise p.Refused("stale-choice")
        raise OSError(error, os.strerror(error))


def set_next_boot(image_fd, request, *, previous_sha256, owner=0):
    """Atomically switch a verified inactive image. No package install or reset.

    request is the exact JSON to stage. previous_sha256=None expects no override.
    The return value is the new choice hash and any original bytes for rollback.
    The installer must keep its rollback copy independently, before updating.
    """
    p.need(type(request) is bytes and 0 < len(request) <= 1024, "choice-size")
    options = rt.preference(request)
    # An inactive root does not supply a running selector receipt or its
    # verified units. Only next_boot may opt in on a compatible running BOOT.
    p.need(options.ofono_native_sha256 is None, "native-ofono-needs-selector")
    p.need(options.mm_native_sha256 is None, "native-mm-needs-running-selector")
    with _inactive(image_fd, owner) as (path, etc, _):
        root = path.resolve(strict=True)
        rt.native_idle(root, owner)
        rt.check_counter(root, owner)
        rt.mm_idle(root, owner)
        for service in (rt.MM, rt.OFONO) if options.enable_ofono else (rt.MM,):
            rt.stock_files(root, service, owner=owner)
        if options.source == "package":
            rt.trusted_root(root, rt.PACKAGE, owner)
            image = p.verify(root / rt.PACKAGE, options.pin, owner=owner)
            p.need(image.schema == p.SCHEMA, "v2-needs-selector")
        if "a22x" not in os.listdir(etc):
            p.need(previous_sha256 is None, "stale-choice")
            os.mkdir("a22x", 0o755, dir_fd=etc)
            os.fsync(etc)
        with _directory(etc, "a22x", owner) as target:
            old = None
            if "runtime.json" in os.listdir(target):
                old = p.read(root, rt.PREFERENCE, owner=owner, limit=1024)
                rt.preference(old)
            p.need(previous_sha256 == (p.digest(old) if old else None), "stale-choice")
            # Stay on one filesystem. The private temporary file never becomes
            # a valid preference until its bytes have been completely synced.
            folder = Path("/proc/self/fd") / str(target)
            with tempfile.TemporaryDirectory(dir=folder) as temp:
                new = Path(temp) / "new"
                with new.open("xb") as f:
                    os.fchmod(f.fileno(), 0o600)
                    f.write(request)
                    f.flush()
                    os.fsync(f.fileno())
                if old is None:
                    _publish_first(target, new.relative_to(folder))
                else:
                    p.need(old == p.read(root, rt.PREFERENCE, owner=owner, limit=1024), "stale-choice")
                    os.replace(new, "runtime.json", dst_dir_fd=target)
            os.fsync(target)
            p.need(p.read(root, rt.PREFERENCE, owner=owner, limit=1024, private=True) == request,
                   "choice-readback")
            return p.digest(request), old
