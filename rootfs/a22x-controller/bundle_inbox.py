"""Prepare a private userspace tar and inspection tree for a new inactive image."""
import argparse
import json
import os
from pathlib import Path
import stat
import sys
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
INBOX = HERE.parent / 'a22x-inbox'
sys.path[:0] = [str(HERE), str(INBOX)]
import bundle as base
import stage as inbox

need = base.require
need(Path(base.__file__).resolve() == HERE / 'bundle.py' and
     Path(inbox.__file__).resolve() == INBOX / 'stage.py', 'unexpected builder')
TAR = Path('a22x-userspace-inbox.tar')
TREE = Path('rootfs')
STANDARD = (set(base.paths()) | {base.VOLTE + n for n in base.IMS | {base.PROFILE}}
            | {base.HFP + 'a22x-hfp-bridge'})
EXTRA = {str(rel): pin for rel, pin in inbox.FILES.items()}
NAMES = sorted(STANDARD | set(EXTRA))
need(len(STANDARD) == 25 and len(EXTRA) == 3 and len(NAMES) == 28 and
     sum(n.endswith('.service') for n in NAMES) == 5, 'unexpected layout')
need(all(not Path(n).is_absolute() and '..' not in Path(n).parts and str(Path(n)) == n
         for n in NAMES), 'invalid member name')
FILES = [TREE / name for name in NAMES] + [TAR]
EXECUTABLE = {TREE / n for n in base.EXECUTABLE}
DIRS = sorted({parent for file in FILES for parent in file.parents},
              key=lambda path: (len(path.parts), str(path)))


def destination(path):
    out = inbox.target(path)
    repo = HERE.parent.parent
    need(not out.is_relative_to(repo) and not repo.is_relative_to(out), 'choose a separate work area')
    return out


def mode(rel):
    # The unprivileged inspection tree is private. The tar carries image modes.
    return 0o700 if rel in DIRS or rel in EXECUTABLE else 0o600


def collect(parent, ims, ims_sha256, bridge, bridge_sha256, owner_count, base_sha256=None):
    need(type(owner_count) is int and owner_count == 0, 'expected a verified empty owner inventory')
    standard = base.collect(ims, ims_sha256, bridge, bridge_sha256)
    need(set(standard) == STANDARD, 'standard file list')
    original = base.digest(base.archive(standard))
    need(base_sha256 is None or base_sha256 == original, 'standard archive mismatch')
    with tempfile.TemporaryDirectory(dir=parent) as tmp:
        overlay = inbox.install(Path(tmp) / 'collector', inactive=True, owner_count=owner_count)
        extra = {str(p): inbox.checked_file(overlay / p, pin) for p, pin in inbox.FILES.items()}
        inbox.rollback(overlay, inactive=True)
    for name in extra:
        if name.endswith('.py'):
            compile(extra[name], name, 'exec')
    return standard | extra, original


def identify(path, rel, device):
    st = path.lstat()
    regular = stat.S_ISREG(st.st_mode) and st.st_nlink == 1
    need(st.st_dev == device and st.st_uid == os.geteuid() and stat.S_IMODE(st.st_mode) == mode(rel)
         and (stat.S_ISDIR(st.st_mode) if rel in DIRS else regular), 'unexpected object')
    return st


def inspect(directory, sha256):
    out = destination(directory)
    device = out.parent.stat().st_dev
    entries = []
    for rel in DIRS:
        folder = out / rel
        entries.append((folder, identify(folder, rel, device)))
        wanted = {p.name for p in DIRS + FILES if p != Path('.') and p.parent == rel}
        need(set(os.listdir(folder)) == wanted, 'missing or unexpected path')
    payload = {}
    for rel in FILES:
        source = out / rel
        entries.append((source, identify(source, rel, device)))
        if rel != TAR:
            payload[str(rel.relative_to(TREE))] = base.read(source)
    need(all(base.digest(payload[name]) == pin for name, pin in EXTRA.items()), 'wrong collector')
    expected = base.archive(payload)
    need(base.digest(expected) == sha256, 'unexpected payload')
    fd = os.open(out / TAR, os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC | os.O_NOFOLLOW)
    with os.fdopen(fd, 'rb') as raw:
        need(os.path.samestat(entries[-1][1], os.fstat(fd))
             and raw.read(len(expected) + 1) == expected, 'archive changed')
    return entries


def remove(entries):
    # Retain anything whose identity changed after creation or verification.
    for path, st in reversed(entries):
        need(os.path.samestat(path.lstat(), st), 'entry replaced')
        if stat.S_ISDIR(st.st_mode):
            path.rmdir()
        else:
            path.unlink()


def write_one(path, rel, body, entries):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode(rel))
    with os.fdopen(fd, 'wb') as target:
        entries.append((path, os.fstat(fd)))
        need(target.write(body) == len(body), 'short write')
        target.flush()
        os.fsync(fd)


def prepare(directory, *, inactive, owner_count, ims, ims_sha256, bridge, bridge_sha256, base_sha256=None):
    need(inactive is True, 'inactive staging only')
    out = destination(directory)
    need(not os.path.lexists(out), 'destination exists')
    need(not out.is_relative_to(ims.resolve(strict=True)), 'output in reviewed IMS input')
    files, original = collect(out.parent, ims, ims_sha256, bridge, bridge_sha256,
                              owner_count, base_sha256)
    archive = base.archive(files)
    digest = base.digest(archive)
    entries = []
    try:
        for rel in DIRS:
            folder = out / rel
            folder.mkdir(mode=mode(rel))
            entries.append((folder, folder.lstat()))
        for name in NAMES:
            write_one(out / TREE / name, TREE / name, files[name], entries)
        write_one(out / TAR, TAR, archive, entries)
        inspect(out, digest)
    except BaseException:
        remove(entries)
        raise
    return dict(base_sha256=original, sha256=digest, program_files=23, service_files=5)


def rollback(directory, sha256, *, inactive):
    need(inactive is True, 'inactive staging only')
    remove(inspect(directory, sha256))


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    actions = parser.add_subparsers(dest='action', required=True)
    for action in ('prepare', 'verify', 'rollback'):
        cmd = actions.add_parser(action, allow_abbrev=False)
        cmd.add_argument('directory', type=Path)
        if action != 'verify':
            cmd.add_argument('--inactive', action='store_true', required=True)
        if action == 'prepare':
            cmd.add_argument('--owner-count', type=int, action='append', required=True)
            cmd.add_argument('--ims', type=Path, required=True)
            cmd.add_argument('--ims-sha256', required=True)
            cmd.add_argument('--bridge', type=Path, required=True)
            cmd.add_argument('--bridge-sha256', required=True)
            cmd.add_argument('--base-sha256', help='optional reviewed 25-file tar digest')
        else:
            cmd.add_argument('--sha256', required=True, help='reviewed 28-file tar digest')
    args = vars(parser.parse_args(argv))
    action = args.pop('action')
    if action == 'prepare':
        need(args['owner_count'] == [0], 'require exactly one zero owner count')
        args['owner_count'] = 0
        print(json.dumps(prepare(**args), sort_keys=True))
    else:
        (inspect if action == 'verify' else rollback)(**args)
        print(action, 'OK')


if __name__ == '__main__':
    try:
        main(sys.argv[1:])
    except (OSError, RuntimeError, ValueError, SyntaxError, tarfile.TarError) as err:
        print('Operation refused.', type(err).__name__, file=sys.stderr)
        raise SystemExit(2)
