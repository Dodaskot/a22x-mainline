"""Build or remove one clean, inactive image overlay. Never start a service."""
import argparse
import hashlib
import os
from pathlib import Path
import stat
import sys

HERE = Path(__file__).resolve().parent
LIB = Path('usr/local/lib/a22x-modem')
UNIT = Path('etc/systemd/system/a22x-sms-store.service')
FILES = {
    LIB / 'sms_store.py': '31f97caa28bd194dca43bfa2ca2e3bbf27002f6200ce2935e34692c36222803c',
    LIB / 'sms_events.py': '3fb31b141a061b673f7160d8038335631981666717708967b4ee95fa06259a9b',
    UNIT: '83dc8387d608907123bdae49f4409adb918e7318db6f8617ebdf362ecdfdaac7',
}
DIRS = sorted({d for p in FILES for d in p.parents if d != Path('.')},
              key=lambda p: (len(p.parts), str(p)))


class Refused(ValueError):
    """The supplied directory or ownership declaration is outside the staging contract."""


def need(ok, reason):
    if not ok:
        raise Refused(reason)


def target(path):
    dest = Path(path).absolute()
    need('..' not in dest.parts and dest.parent != dest, 'invalid destination')
    need(dest.parent.resolve(strict=True) == dest.parent, 'aliased destination parent')
    need(not dest.is_relative_to(HERE) and not HERE.is_relative_to(dest), 'source directory is not an output')
    return dest


def checked_file(path, digest):
    info = path.lstat()
    need(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_size <= 65536,
         'expected an unaliased small regular file')
    with path.open('rb') as f:
        need(os.path.samestat(info, os.fstat(f.fileno())), 'file changed')
        data = f.read(65537)
    need(hashlib.sha256(data).hexdigest() == digest, 'file digest mismatch')
    return data


def verify(path):
    dest = target(path)
    root = dest.lstat()
    need(stat.S_ISDIR(root.st_mode), 'expected a staging directory')
    for rel in (Path('.'), *DIRS):
        folder = dest / rel
        info = folder.lstat()
        need(stat.S_ISDIR(info.st_mode) and info.st_dev == root.st_dev, 'aliased directory')
        wanted = {p.name for p in (*DIRS, *FILES) if p.parent == rel}
        need(set(os.listdir(folder)) == wanted, 'unexpected or missing files in overlay')
    for rel, digest in FILES.items():
        checked_file(dest / rel, digest)
    return dest


def install(path, *, inactive=False, owner_count=None):
    need(inactive is True, 'an inactive staging directory is required')
    need(type(owner_count) is int and owner_count == 0,
         'all existing queue writers must be accounted for and absent')
    dest = target(path)
    payload = {p: checked_file(HERE / p.name, digest) for p, digest in FILES.items()}
    created, created_dirs = [], []
    try:
        for rel in (Path('.'), *DIRS):
            directory = dest / rel
            directory.mkdir()  # Exclusive. Never merge into an existing directory.
            created_dirs.append((directory, directory.lstat()))
        for rel, data in payload.items():
            output = dest / rel
            with output.open('xb') as f:
                created.append((output, os.fstat(f.fileno())))
                need(f.write(data) == len(data), 'short write')
        return verify(dest)
    except BaseException:
        # Only undo the files this invocation actually created. Leave foreign data alone.
        for output, info in reversed(created):
            try:
                if os.path.samestat(output.lstat(), info):
                    output.unlink()
            except OSError:
                pass
        for directory, info in reversed(created_dirs):
            try:
                if os.path.samestat(directory.lstat(), info):
                    directory.rmdir()
            except OSError:
                pass
        raise


def rollback(path, *, inactive=False):
    need(inactive is True, 'rollback requires the inactive overlay')
    dest = verify(path)
    for rel in reversed(FILES):
        (dest / rel).unlink()
    for rel in reversed(DIRS):
        (dest / rel).rmdir()
    dest.rmdir()


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('action', choices=('install', 'verify', 'rollback'))
    parser.add_argument('directory', type=Path)
    parser.add_argument('--inactive', action='store_true')
    parser.add_argument('--owner-count', type=int, action='append', metavar='N',
                        help='number of existing inbox writers across all service names and launch paths')
    args = parser.parse_args(argv)
    if args.action == 'install':
        if args.owner_count is None or len(args.owner_count) != 1:
            parser.error('install requires a single known owner count')
        install(args.directory, inactive=args.inactive, owner_count=args.owner_count[0])
    elif args.owner_count is not None:
        parser.error('owner count is only used for installation')
    elif args.action == 'verify':
        verify(args.directory)
    else:
        rollback(args.directory, inactive=args.inactive)
    print(args.action, 'OK')


if __name__ == '__main__':
    try:
        main(sys.argv[1:])
    except (OSError, Refused, RuntimeError) as error:
        print('Overlay operation refused.', type(error).__name__, file=sys.stderr)
        raise SystemExit(2)
