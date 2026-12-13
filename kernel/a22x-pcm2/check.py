"""Validate a single A22x BOOT kernel change in an independent Git index."""
import argparse
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile

BASE = 'e9a60ea717bf720c6122136a78d097893e7fcb31'
TREE = '78b50cdcc2959b7b0a13ce19bacdf7bab1cce4d5'
EXPECTED_TREE = '909a37384eadcab3ec61e4e2c84e39a051de44a5'
DRIVER = 'sound/soc/mediatek/mt8192/mt6833-mt6359.c'
BEFORE = '91412cca7609bb8ca886d782502c01e637c3212f6cf5154e0fff9a8928582f93'
AFTER = '939bb6156cdd80fe78aec350dacf7a5ec582063a4a3f0c9d7f00ac73ca3f0c5e'
DELTA = 'c30d7367f4d4953b1fc45a93af98ad9b71c07ebfc246b426f95bb5c978b385e7'
PATCH = Path(__file__).resolve().with_name('mt6833-mt6359-pcm2.patch')


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def check(source, patch):
    require(sha(patch) == DELTA, 'unexpected patch bytes')
    env = dict(PATH=os.environ['PATH'], LC_ALL='C', GIT_NO_LAZY_FETCH='1', GIT_NO_REPLACE_OBJECTS='1')

    def git(*args, data=b''):
        command = ['git', '-c', 'core.hooksPath=/dev/null', '-C', str(source), *args]
        return subprocess.run(command, input=data, capture_output=True, check=True, timeout=120, env=env).stdout

    require(git('rev-parse', BASE + '^{tree}').decode().strip() == TREE, 'wrong base')
    objects = Path(os.fsdecode(git('rev-parse', '--path-format=absolute', '--git-path', 'objects').rstrip(b'\n')))
    require(objects.is_dir() and os.pathsep not in str(objects), 'object database')
    with tempfile.TemporaryDirectory() as name:
        work = Path(name)
        (work / 'objects').mkdir()
        env.update(GIT_INDEX_FILE=str(work / 'index'), GIT_OBJECT_DIRECTORY=str(work / 'objects'),
                   GIT_ALTERNATE_OBJECT_DIRECTORIES=str(objects))
        git('read-tree', TREE)
        require(sha(git('show', ':' + DRIVER)) == BEFORE, 'input driver')
        git('apply', '--cached', '--check', '--whitespace=error', data=patch)
        git('apply', '--cached', '--whitespace=error', data=patch)
        require(git('diff', '--cached', '--name-only', TREE) == (DRIVER + '\n').encode(), 'scope')
        result = git('show', ':' + DRIVER)
        require(sha(result) == AFTER and result.count(b'SND_SOC_DAILINK_REG(pcm2)') == 1, 'driver')
        tree = git('write-tree').decode().strip()
        require(tree == EXPECTED_TREE, 'unexpected patched source tree')
        git('apply', '--cached', '--reverse', '--whitespace=error', data=patch)
        require(git('write-tree').decode().strip() == TREE, 'rollback tree')
        require(sha(git('show', ':' + DRIVER)) == BEFORE, 'rollback driver')
        return tree


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path, help='local Linux Git repository containing the A22x BOOT #166 commit')
    args = parser.parse_args()
    print(check(args.source, PATCH.read_bytes()))
