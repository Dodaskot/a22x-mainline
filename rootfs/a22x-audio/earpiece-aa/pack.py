"""Build or verify a single optional earpiece worker for the A22x AA source set."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import stat

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
MEMBER = 'usr/local/lib/a22x-modem/a22x-voice'
WORKER = 'fcfb8d2b1f13c72b0560ec9b99e29cb1c6e2c9042748f7d09a32a4961f678492'
ARCHIVE = 'f326ec22227b6c2716502113ca524a0cfbc8ec04409e5cbd7f5ca0f2151b89aa'
BUILDER = 'a22x-controller/bundle.py'
PINS = {
    BUILDER: '17f2f90e0ac362f08c15800135243e4f0982b94db9b4daddf836d8940ec4ef3b',
    'a22x-controller/a22x-modemd.py': 'ee70280b6ecdc09b88324fca91e4f40124f81b07f3c5602c4bbbbc9432cb51c6',
    'a22x-controller/a22x-modemd.service': '20f9a83755f2801ddbd73bc33874fe8c8901833ea77de8ecaa7f9b77805f82a4',
    'a22x-audio/a22x-callaudio': '1a36f70c3daac2b25bd8f4df989f6e8c8ab71388d7d9a5bd29638d7725cee1ae',
    'a22x-audio/a22x-voice': 'ae5f43dcfe94538c6c80ef01f026d21269aaf03b10737e70d7a03adc5319aab1',
    'a22x-audio/earpiece-aa/a22x-voice': WORKER,
}


def require(ok):
    if not ok:
        raise ValueError('unexpected AA source, archive or destination')


def checked(path, expected):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and 0 < info.st_size < 1 << 20)
    require(path.resolve(strict=True) == path.absolute())
    fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, 'rb') as src:
        body = src.read(1 << 20)
        end = os.fstat(fd)
    require(os.path.samestat(info, end) and len(body) == info.st_size == end.st_size
            and info.st_ctime_ns == end.st_ctime_ns and end.st_nlink == 1)
    require(hashlib.sha256(body).hexdigest() == expected)
    return body


def build():
    files = {path: checked(ROOT / path, pin) for path, pin in PINS.items()}
    path = ROOT / BUILDER
    base = dict(__name__='aa_archive', __file__=str(path))
    # Execute only the reviewed bytes. No controller or audio module is imported.
    exec(compile(files[BUILDER], str(path), 'exec'), base)
    require(base['paths']().get(MEMBER) == 'a22x-audio/a22x-voice' and MEMBER in base['EXECUTABLE'])
    voice = files['a22x-audio/earpiece-aa/a22x-voice']
    compile(voice, MEMBER, 'exec')
    data = base['archive']({MEMBER: voice})
    require(base['digest'](data) == ARCHIVE)
    return data, base['write_new']


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('action', choices=['build', 'verify'])
    parser.add_argument('file', type=Path)
    args = parser.parse_args()
    try:
        data, write_new = build()
        out = Path(os.path.abspath(args.file))
        require(args.file.parent.resolve(strict=True) == out.parent)
        if args.action == 'build':
            require(not os.path.lexists(out) and out.parent.resolve(strict=True) == out.parent)
            require(not out.is_relative_to(ROOT.parent))
            require(out.name.endswith('.tar'))
            previous = os.umask(0o077)
            try:
                write_new(out, data)
            finally:
                os.umask(previous)
        require(checked(out, ARCHIVE) == data)
    except (ValueError, SyntaxError, OSError, RuntimeError) as error:
        parser.error('AA earpiece archive refused (' + type(error).__name__ + ')')
    print(json.dumps(dict(files=1, member=MEMBER, worker=WORKER, sha256=ARCHIVE), sort_keys=True))


if __name__ == '__main__':
    main()
