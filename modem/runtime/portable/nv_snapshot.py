# SPDX-License-Identifier: GPL-2.0-or-later
"""Private A22x volume provisioning for a separate, verified file worker.

Recovery supplies approved mount identities, a current-boot observation and
read-only directory descriptors. The API neither discovers partitions nor
mounts them. The caller must retain exclusive control over the mount namespace.
No receipt or input here grants permission to use a radio or load a module.
"""
from contextlib import contextmanager, ExitStack
from dataclasses import dataclass
import ctypes
import fcntl
import hashlib
import os
from pathlib import Path
import re
import stat
import struct

import payload as p
import runtime as rt

# n084 uses X/Y/Z for device-owned data. In particular S: in this build's
# vf_path() denotes the vendor log tree. The generic worker maps S: to nvcfg.
# Never expose nvcfg, logs or an unverified OTA path through that mismatch.
DRIVES = {
    "Z": ("nvdata", "md"),
    "X": ("protect_f", "md"), "Y": ("protect_s", "md"),
}
NOTES = "fc3804fded75b1d222dda089f25ba147af5256358ac489e9c276764ca0c7731d"
REQUIRED = frozenset("XYZ")
MAX_BYTES = 512 << 20
MAX_NODES = 65536
READ = os.O_CLOEXEC | os.O_NONBLOCK | os.O_RDONLY | os.O_NOFOLLOW
DIRECTORY = READ | os.O_DIRECTORY
CREATE = os.O_CLOEXEC | os.O_EXCL | os.O_CREAT | os.O_WRONLY | os.O_NOFOLLOW


@dataclass(frozen=True, repr=False)
class Target:
    """Private observed facts; compare with independent approval every time."""
    compatible: tuple[str, str]
    boot_mode: int
    boot_id: str
    kernel: tuple[str, str]
    notes_sha256: str
    cid_sha256: str
    firmware_sha256: str
    firmware_bytes: int


@dataclass(frozen=True, repr=False)
class Mount:
    device: int
    inode: int
    mount_id: int


@dataclass(frozen=True, repr=False)
class Authority:
    target: Target
    drives: frozenset[str]
    # Immutable mapping from approved partition roles to kernel mount identities.
    volumes: tuple[tuple[str, Mount], ...]
    worker_sha256: str


@dataclass(frozen=True, repr=False)
class Generation:
    authority: Authority
    snapshot_sha256: str
    epoch: str
    block_size: int
    block_count: int
    drive_mask: int
    files: int
    size: int


def identify(fd):
    """Use a descriptor held by the local mount owner, never a pathname."""
    p.need(type(fd) is int and fd >= 0, "source-descriptor")
    info = os.fstat(fd)
    row = Path("/proc/self/fdinfo", str(fd)).read_text(encoding="ascii")
    ids = re.findall(r"^mnt_id:\s*([0-9]+)$", row, re.MULTILINE)
    p.need(len(ids) == 1 and int(ids[0]) > 0 and stat.S_ISDIR(info.st_mode), "mount-id")
    return Mount(info.st_dev, info.st_ino, int(ids[0]))


def _validate(approval, observed, sources):
    p.need(type(approval) is Authority and type(observed) is Target
           and type(approval.target) is Target and observed == approval.target, "target-mismatch")
    p.need(observed.compatible == ("samsung,a22x", "mediatek,mt6833")
           and type(observed.boot_mode) is int and observed.boot_mode == 0
           and observed.kernel == (rt.COMPATIBLE, rt.BUILD)
           and observed.notes_sha256 == NOTES and type(observed.boot_id) is str
           and re.fullmatch(r"[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}", observed.boot_id),
           "target-platform")
    p.need(p.sha(observed.cid_sha256) and p.sha(observed.firmware_sha256)
           and type(observed.firmware_bytes) is int and 0 < observed.firmware_bytes < 1 << 32
           and p.sha(approval.worker_sha256), "target-identity")
    p.need(type(approval.drives) is frozenset and REQUIRED == approval.drives,
           "drive-coverage")
    roles = {DRIVES[d][0] for d in approval.drives}
    p.need(type(approval.volumes) is tuple and len(roles) == len(approval.volumes)
           and type(sources) is dict and roles == sources.keys(), "volume-coverage")
    claims = dict(approval.volumes)
    p.need(claims.keys() == roles and all(type(m) is Mount for m in claims.values())
           and len({m.mount_id for m in claims.values()}) == len(roles), "volume-binding")
    for role, fd in sources.items():
        p.need(identify(fd) == claims[role] and os.fstatvfs(fd).f_flag & os.ST_RDONLY
               and fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_PATH, "unqualified-origin")
    v = os.fstatvfs(sources["nvdata"])
    p.need(0 < v.f_bsize == v.f_frsize < 1 << 32 and v.f_bsize % 512 == 0
           and 0 < v.f_blocks < 1 << 32, "volume-geometry")
    return v.f_bsize, v.f_blocks


@contextmanager
def _open(parent, name, flags=DIRECTORY):
    fd = os.open(name, flags, 0o600 if flags & os.O_CREAT else 0, dir_fd=parent)
    try:
        yield fd
    finally:
        os.close(fd)


def _stable(fd):
    st = os.fstat(fd)
    return (st.st_dev, st.st_ino, st.st_mode, st.st_size, st.st_mtime_ns, st.st_ctime_ns, st.st_nlink)


def _private(fd):
    info = os.fstat(fd)
    p.need(stat.S_ISDIR(info.st_mode) and info.st_uid == os.geteuid()
           and stat.S_IMODE(info.st_mode) == 0o700, "private-directory")


@contextmanager
def _child(destination, name):
    if destination is None:
        yield None
        return
    os.mkdir(name, 0o700, dir_fd=destination)
    with _open(destination, name) as folder:
        _private(folder)
        yield folder
        os.fsync(folder)


class _Tree:
    """One bounded traversal and digest compatible with provider._inventory."""
    def __init__(self):
        self.hash = hashlib.sha256(b"A22XFS-tree-v1\0")
        self.nodes = 0
        self.files = 0
        self.size = 0

    def _begin(self, name, directory):
        self.nodes += 1
        p.need(self.nodes <= MAX_NODES and 0 < len(name) <= 255 and name not in (b".", b"..")
               and b"/" not in name and b"\0" not in name, "node-limit")
        self.hash.update((b"D" if directory else b"F") + struct.pack("<H", len(name)) + name)

    def _file(self, source, destination, name):
        start = _stable(source)
        st = os.fstat(source)
        p.need(stat.S_ISREG(st.st_mode) and st.st_nlink == 1, "source-kind")
        p.need(0 <= st.st_size <= MAX_BYTES - self.size, "size-limit")
        with ExitStack() as stack:
            out = None
            if destination is not None:
                out = stack.enter_context(_open(destination, name, CREATE))
            offset = 0
            h = hashlib.sha256()
            while offset < st.st_size:
                block = os.pread(source, min(131072, st.st_size-offset), offset)
                p.need(block, "source-short-read")
                h.update(block)
                offset += len(block)
                if out is not None:
                    p.need(os.write(out, block) == len(block), "snapshot-short-write")
            if out is not None:
                os.fsync(out)
            p.need(_stable(source) == start and not os.pread(source, 1, offset), "source-changed")
        self.hash.update(struct.pack("<Q", st.st_size) + h.digest())
        self.size += st.st_size
        self.files += 1

    def scan(self, source, destination, mount_id, depth):
        p.need(depth <= 32 and identify(source).mount_id == mount_id, "mount-or-depth")
        start = _stable(source)
        names = []
        with os.scandir(source) as rows:
            for entry in rows:
                p.need(len(names) < MAX_NODES - self.nodes, "node-limit")
                names.append(os.fsencode(entry.name))
        for name in sorted(names):
            meta = os.stat(name, dir_fd=source, follow_symlinks=False)
            directory = stat.S_ISDIR(meta.st_mode)
            p.need(directory or stat.S_ISREG(meta.st_mode), "invalid-source-node")
            self._begin(name, directory)
            with _open(source, name, DIRECTORY if directory else READ) as item:
                p.need(os.path.samestat(meta, os.fstat(item)), "source-changed")
                row = Path("/proc/self/fdinfo", str(item)).read_text(encoding="ascii")
                p.need(re.findall(r"^mnt_id:\s*([0-9]+)$", row, re.MULTILINE)
                       == [str(mount_id)], "nested-mount")
                if directory:
                    with _child(destination, name) as child:
                        self.scan(item, child, mount_id, depth+1)
                    self.hash.update(b"E")
                else:
                    self._file(item, destination, name)
        p.need(start == _stable(source), "source-changed")

    def populate(self, approved, origins, destination):
        for role, sub in sorted(DRIVES[letter] for letter in approved.drives):
            self._begin(role.encode("ascii"), True)
            source = origins[role]
            mount_id = identify(source).mount_id
            with _child(destination, role) as outer:
                previous = self.size
                self._begin(sub.encode("ascii"), True)
                with _open(source, sub) as volume, _child(outer, sub) as dst:
                    self.scan(volume, dst, mount_id, 2)
                self.hash.update(b"E")
                p.need(self.size > previous, "missing-required-files")
            self.hash.update(b"E")
        return self.hash.hexdigest()


def _generation(authority, observed, sources, destination=None):
    geometry = _validate(authority, observed, sources)
    mask = sum(1 << (ord(letter) - ord("A")) for letter in authority.drives)
    tree = _Tree()
    digest = tree.populate(authority, sources, destination)
    p.need(_validate(authority, observed, sources) == geometry, "changed-origin")
    # Keep overlay identity stable across reboots. Boot and kernel qualification
    # are checked separately, including on each start of the actual worker.
    blob = (b"A22XFS-device-generation-v1\0" + bytes.fromhex(observed.cid_sha256)
            + bytes.fromhex(observed.firmware_sha256) + bytes.fromhex(digest)
            + struct.pack("<IIII", observed.firmware_bytes, mask, *geometry))
    return Generation(authority, digest, p.digest(blob), *geometry, mask, tree.files, tree.size)


def inspect(authority, observed, sources):
    """Measure approved read-only roots. Approval of this result is external."""
    try:
        return _generation(authority, observed, sources)
    except OSError:
        raise p.Refused("inspection-failed") from None


def _verify(generation, ro):
    _private(ro)
    inventory = _Tree()
    inventory.scan(ro, None, identify(ro).mount_id, 0)
    p.need(inventory.hash.hexdigest() == generation.snapshot_sha256
           and inventory.size == generation.size and inventory.files == generation.files,
           "snapshot-integrity")


def _new_destination(folder, sources):
    _private(folder)
    destination = identify(folder)
    p.need(not os.fstatvfs(folder).f_flag & os.ST_RDONLY and
           all(destination.device != identify(origin).device for origin in sources.values()),
           "source-as-destination")
    p.need(not os.listdir(folder), "nonempty-generation")


def _publish(parent):
    # renameat2 never replaces an earlier generation or a pre-existing overlay.
    rename = ctypes.CDLL(None, use_errno=True).renameat2
    rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    rename.restype = ctypes.c_int
    p.need(rename(parent, b".assembling", parent, b"profile", 1) == 0, "generation-exists")
    os.fsync(parent)


def provision(generation, observed, sources, output_fd, *, recheck=None):
    """Build profile/ro plus a separate *empty* profile/rw on a private volume.

    output_fd must be an installer-owned fresh directory on another device.
    On an error only the unpublished .assembling directory may exist. Its
    contents are private. The caller must quarantine any incomplete generation.
    No in-place update or deletion of a previous overlay is performed.
    """
    p.need(type(generation) is Generation, "missing-approval")
    try:
        with _open(output_fd, ".") as parent:
            fcntl.flock(parent, fcntl.LOCK_EX | fcntl.LOCK_NB)
            _new_destination(parent, sources)
            p.need(inspect(generation.authority, observed, sources) == generation,
                   "changed-generation")
            with _child(parent, ".assembling") as stage:
                with _child(stage, "ro") as ro:
                    copied = _generation(generation.authority, observed, sources, ro)
                    p.need(copied == generation, "copy-changed")
                    _verify(generation, ro)
                with _child(stage, "rw"):
                    pass
            p.need(inspect(generation.authority, observed, sources) == generation,
                   "changed-generation")
            if recheck is not None:
                p.need(recheck() == generation.authority, "target-changed")
            _publish(parent)
    except OSError:
        raise p.Refused("provision-failed") from None


def worker_profile(provider, generation, observed, sources, profile_fd):
    """Bind the verified result to the a22x-fsd launcher's current-boot ABI.

    The caller must first bind-mount profile/ro read-only. provider.initialize()
    is a separate one-time action for an approved new overlay. provider.serve()
    rechecks the real running kernel, device, snapshot and worker. Neither
    function is started here. No hardware path is implemented by this module.
    """
    p.need(type(generation) is Generation, "missing-approval")
    try:
        p.need(inspect(generation.authority, observed, sources) == generation,
               "changed-generation")
        _private(profile_fd)
        with _open(profile_fd, "ro") as ro, _open(profile_fd, "rw") as rw:
            _private(rw)
            p.need(os.fstatvfs(ro).f_flag & os.ST_RDONLY
                   and not os.fstatvfs(rw).f_flag & os.ST_RDONLY
                   and identify(ro).mount_id != identify(rw).mount_id, "overlay-mount")
            p.need(all(identify(fd).device != identify(src).device for fd in (ro, rw)
                       for src in sources.values()), "source-as-destination")
            _verify(generation, ro)

            def mounted(fd):
                m = identify(fd)
                return provider.Mount(m.device, m.inode, m.mount_id)

            current = provider.Runtime(observed.boot_id, observed.kernel, observed.notes_sha256)
            return provider.Profile(current, generation.epoch, generation.snapshot_sha256,
                                    generation.authority.worker_sha256, mounted(sources["nvdata"]),
                                    mounted(ro), mounted(rw), generation.drive_mask,
                                    generation.block_size, generation.block_count)
    except OSError:
        raise p.Refused("worker-profile") from None
