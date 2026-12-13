#!/usr/bin/env python3
"""Link the upstream dummy model against an already built ARM64 selector."""
import hashlib
import os
from pathlib import Path
import shlex
import subprocess as sp
import sys
import tempfile

HERE = Path(__file__).absolute().parent


def need(ok):
    if not ok:
        raise RuntimeError('Expected the verified Debian arm64 source and built targets')


def main():
    need(os.geteuid() != 0 and sys.flags.isolated and sys.flags.dont_write_bytecode and len(sys.argv) == 3)
    source = Path(sys.argv[1]).absolute()
    obj = source / 'obj-aarch64-linux-gnu'
    dest = Path(sys.argv[2]).absolute()
    need(not dest.exists() and not dest.is_symlink() and dest.parent.is_dir())
    files = {'src/calls-call-selector-item.c':
             ('12e2ae681b04b5e3496079fd4aaecd6114ccaca920b742c2b0aa76a7ee21ec4b',
              '4ebfd7a657ad8c6dc29e5196e42f988e7179d8108234e380aff30bd0ff93bfdf'),
             'subprojects/libcall-ui/tests/dummy-call.c':
             ('fb0b8cea324f3040b6b55e5f5b1a9037bdcd7337fa7a17a89ddfdfba221c4ef1',),
             'subprojects/libcall-ui/tests/dummy-call.h':
             ('fb5eed9af4c1412eeaf7b4038a7a1fbf1429044098e81d3f5100aedddd782baa',)}
    for path, hashes in files.items():
        need(hashlib.sha256((source / path).read_bytes()).hexdigest() in hashes)
    commands = sp.check_output(['ninja', '-C', str(obj), '-t', 'commands', 'src/gnome-calls'], text=True)
    compiler = '/usr/bin/aarch64-linux-gnu-gcc'
    lines = [shlex.split(row) for row in commands.splitlines() if row.startswith(compiler + ' ')]
    cc, = [line for line in lines if line[-1] == '../src/calls-call-selector-item.c']
    selector = cc[cc.index('-o') + 1]
    prefix = cc[:cc.index('-MD')] + ['-I../subprojects/libcall-ui/tests']
    link, = [line for line in lines if line[1:3] == ['-o', 'src/gnome-calls']]
    link[2] = str(dest)
    for archive in ('src/libcalls-vala.a', 'src/libcalls.a'):
        link.remove(archive)
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        objects = []
        for src in (HERE / 'selector-model.c', source / 'subprojects/libcall-ui/tests/dummy-call.c'):
            path = str(Path(tmp) / (src.stem + '.o'))
            sp.run([*prefix, '-o', path, '-c', str(src)], cwd=obj, check=True)
            objects.append(path)
        idx = link.index('src/gnome-calls.p/main.c.o')
        link[idx:idx+1] = [*objects, selector]
        sp.run(link, cwd=obj, check=True)


if __name__ == '__main__':
    main()
