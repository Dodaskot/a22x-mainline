"""Read-only input, source and ELF checks for the A22x Debian D13 Phosh variant."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import stat

HERE = Path(__file__).resolve().parent
WORKER = 'fcfb8d2b1f13c72b0560ec9b99e29cb1c6e2c9042748f7d09a32a4961f678492'
PATCH = 'f40aeb53933bf1b939d90cb6afada5876999e234f81ca5479744178dc3422fe0'
INPUTS = {
    'phosh_0.46.0-3+deb13u1.dsc': '1d1971f154e129f3ff49ee9b7ad400b94cf167ab5cd7e1e79985c3387f53a183',
    'phosh_0.46.0.orig.tar.xz': '2a58cdece2fa3737d551dd976a450505f97de2371e6c2ab17be1c9bc7481d09c',
    'phosh_0.46.0.orig.tar.xz.asc': '0792a044d01a35df742422d5761744fd157991f51c73c8f72ebe1241a942bd89',
    'phosh_0.46.0-3+deb13u1.debian.tar.xz': 'dae93d8ca461f5f1b7620e3a8431510e5018f32e9e5116588baec268988f67a1',
}
TREES = {
    'original': '2ddfb3193ec38455e0ab6a0f23f855006d15c09944ee6ddc4d6d93de8b2abdc4',
    'rev4': 'a5ad30b9a0130ee13f6212d2a787c15f599a288eae4aa1ec885a30bbd624ce7e',
}
FILES = {
    'deb': '32c163803151c33e71c21a7e09282a20581dc321ff3848f0bdb2af33ab06121a',
    'rollback': 'e3b1008fe2e50b2b0565ecf9f148b634dfb17056b3da2d0a2d1b37d235eb6fdc',
    'program': 'eef7395e809e597c0657037b13d3e8f3312711f822802ca68a620a47a901a9c1',
}
GVC_LINK = 'subprojects/gvc/.gitlab-ci/subprojects/gvc'


def require(valid):
    if not valid:
        raise ValueError('unexpected input')


def digest(path):
    item = path.lstat()
    require(stat.S_ISREG(item.st_mode) and item.st_size < 4 << 20)
    return hashlib.sha256(path.read_bytes()).hexdigest()


def tree_digest(root):
    # Compare source content before configuring. Ignore dpkg-source bookkeeping.
    files = {}
    link = False
    for directory, dirs, names in os.walk(root, onerror=raise_error):
        base = Path(directory)
        if base == root and '.pc' in dirs:
            require(not (base / '.pc').is_symlink())
            dirs.remove('.pc')
        for name in dirs.copy():
            entry = base / name
            if entry.is_symlink():
                require(str(entry.relative_to(root)) == GVC_LINK and os.readlink(entry) == '../../')
                dirs.remove(name)
                link = True
        for name in names:
            entry = base / name
            files[str(entry.relative_to(root))] = digest(entry)
    require(link and len(files) == 1061)
    return hashlib.sha256(json.dumps(files, sort_keys=True).encode()).hexdigest()


def raise_error(error):
    raise error


def check(kind, target):
    require(digest(HERE / 'route.patch') == PATCH)
    require(digest(HERE.parent / 'a22x-voice') == WORKER)
    require(not target.is_symlink())
    if kind == 'inputs':
        for name, pin in INPUTS.items():
            require(digest(target / name) == pin)
    elif kind in TREES:
        require(tree_digest(target) == TREES[kind])
    else:
        require(digest(target) == FILES[kind])


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('--confirm-a22x-debian-d13', action='store_true', required=True,
                        help='Acknowledge the documented target limits. No installation.')
    parser.add_argument('kind', choices=['inputs', *TREES, *FILES])
    parser.add_argument('target', type=Path)
    args = parser.parse_args()
    try:
        check(args.kind, args.target)
    except (OSError, ValueError, RuntimeError):
        parser.error('unrecognized source, patch, worker, package or executable')
    print(args.kind, 'OK')


if __name__ == '__main__':
    main()
