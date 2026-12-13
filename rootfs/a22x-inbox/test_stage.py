"""Install and roll back a fresh, synthetic overlay. Never inspect a live service."""
from contextlib import redirect_stderr, redirect_stdout
import io
import json
import os
from pathlib import Path
import sys
import tempfile
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import stage

checks = []


def check(label, condition):
    if not condition or label in checks:
        raise AssertionError(label)
    checks.append(label)


def refused(label, operation, *args, **kwargs):
    try:
        operation(*args, **kwargs)
    except (stage.Refused, OSError, RuntimeError):
        check(label, True)
    else:
        raise AssertionError(label)


def cli(*args):
    with redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
        try:
            stage.main(list(args))
        except (stage.Refused, OSError, RuntimeError):
            return 2
        except SystemExit as exc:
            return exc.code
    return 0


def install(path):
    return stage.install(path, inactive=True, owner_count=0)


def rollback(path):
    return stage.rollback(path, inactive=True)


def admission(root):
    dest = root / 'not selected'
    refused('active selection', stage.install, dest, inactive=False, owner_count=0)
    refused('no declaration', stage.install, dest)
    for count in (None, False, '0', -1, 1, 2):
        refused('owner count ' + repr(count), stage.install, dest, inactive=True, owner_count=count)
    check('unknown count fails on CLI', cli('install', str(dest), '--inactive') == 2)
    check('second count cannot override first',
          cli('install', str(dest), '--inactive', '--owner-count', '1', '--owner-count', '0') == 2)
    check('unknown option fails', cli('install', str(dest), '--inactive', '--owner-c', '0') == 2)
    check('refusals leave destination absent', not dest.exists())
    refused('source subtree is not an output', stage.target, stage.HERE / 'forbidden')
    existing = root / 'existing'
    existing.mkdir()
    refused('empty pre-existing directory', install, existing)
    # This file deliberately has neither the package unit name nor its install path.
    foreign = existing / 'usr/lib/systemd/system/independent.service'
    foreign.parent.mkdir(parents=True)
    foreign.write_text('[Service]\nExecStart=/synthetic/other-reader\n')
    before = foreign.read_bytes()
    refused('renamed legacy writer with a false zero declaration', install, existing)
    refused('renamed writer cannot be rolled back', rollback, existing)
    check('other service preserved', before == foreign.read_bytes() and not (existing / stage.UNIT).exists())
    alias = root / 'alias'
    alias.symlink_to(existing, target_is_directory=True)
    refused('linked target', install, alias)
    refused('linked parent', install, alias / 'child')
    refused('path traversal', install, existing / '..' / 'escape')
    check('alias did not receive files', not (existing / 'child').exists() and not (root / 'escape').exists())


def lifecycle(root):
    dest = root / 'with spaces'
    check('clean CLI install', cli('install', str(dest), '--inactive', '--owner-count', '0') == 0)
    check('verify CLI', cli('verify', str(dest)) == 0)
    first = {p: (dest / p).read_bytes() for p in stage.FILES}
    check('installed bytes equal all three source files',
          len(first) == 3 and all(data == (stage.HERE / p.name).read_bytes() for p, data in first.items()))
    check('one selected service', list(dest.rglob('*.service')) == [dest / stage.UNIT])
    check('no activation or spool', not list(dest.rglob('*.wants')) and not (dest / 'var').exists())
    refused('repeated install', install, dest)
    refused('active rollback', stage.rollback, dest, inactive=False)
    check('inactive flag required by CLI', cli('rollback', str(dest)) == 2)
    check('failed operations preserve exact stage', stage.verify(dest) == dest)
    check('clean CLI rollback', cli('rollback', str(dest), '--inactive') == 0 and not dest.exists())
    refused('already absent rollback', rollback, dest)
    install(dest)
    check('reproducible reinstall', first == {p: (dest / p).read_bytes() for p in stage.FILES})
    rollback(dest)
    check('second rollback', not dest.exists())


def drift(root):
    for rel in stage.FILES:
        dest = install(root / 'drift')
        file = dest / rel
        saved = file.read_bytes()
        file.write_bytes(saved + b'\n')
        refused('changed ' + rel.name, rollback, dest)
        check('drift preserved ' + rel.name, file.read_bytes() == saved + b'\n' and
              all((dest / p).is_file() for p in stage.FILES))
        file.write_bytes(saved)
        file.unlink()
        refused('missing ' + rel.name, rollback, dest)
        file.write_bytes(saved)
        rollback(dest)
    dest = install(root / 'extra')
    extra = dest / 'etc/systemd/system/another-name.service'
    extra.write_text('[Service]\n')
    refused('extra service blocks rollback', rollback, dest)
    check('extra service left intact', extra.is_file() and (dest / stage.UNIT).is_file())
    extra.unlink()
    link = dest / stage.LIB / 'sms_store.py'
    real = root / 'saved'
    link.rename(real)
    link.symlink_to(real)
    refused('file symlink blocks rollback', rollback, dest)
    link.unlink()
    os.link(real, link)
    refused('hard link blocks rollback', rollback, dest)
    link.unlink()
    real.rename(link)
    folder = dest / stage.LIB
    outside = root / 'outside'
    folder.rename(outside)
    folder.symlink_to(outside, target_is_directory=True)
    refused('directory alias blocks rollback', rollback, dest)
    check('aliased directory left intact', (outside / link.name).is_file())
    folder.unlink()
    outside.rename(folder)
    rollback(dest)


def errors(root):
    opened = Path.open
    for target in stage.FILES:
        dest = root / 'interrupted'
        def failure(path, mode='r', *args, **kwargs):
            if mode == 'xb' and path == dest / target:
                raise OSError('synthetic allocation failure')
            return opened(path, mode, *args, **kwargs)
        with patch.object(Path, 'open', failure):
            refused('creation fault ' + target.name, install, dest)
        check('clean after fault ' + target.name, not dest.exists())
    dest = root / 'short'
    class ShortFile:
        def __init__(self, path):
            self.file = opened(path, 'xb')
        def __enter__(self):
            return self
        def __exit__(self, *exc):
            self.file.close()
        def fileno(self):
            return self.file.fileno()
        def write(self, data):
            return self.file.write(data[:7])
    def short(path, mode='r', *args, **kwargs):
        if mode == 'xb' and path == dest / stage.UNIT:
            return ShortFile(path)
        return opened(path, mode, *args, **kwargs)
    with patch.object(Path, 'open', short):
        refused('short unit write', install, dest)
    check('short unit leaves no partial installation', not dest.exists())
    dest = root / 'foreign record'
    unrelated = dest / 'etc/systemd/system/unrelated.service'
    def interrupted(path, mode='r', *args, **kwargs):
        if mode == 'xb' and path == dest / stage.UNIT:
            unrelated.write_bytes(b'preserve this synthetic entry')
            raise OSError('synthetic interruption')
        return opened(path, mode, *args, **kwargs)
    with patch.object(Path, 'open', interrupted):
        refused('interrupted with unrelated file', install, dest)
    check('cleanup leaves foreign content untouched',
          unrelated.read_bytes() == b'preserve this synthetic entry' and
          not any((dest / p).exists() for p in stage.FILES))
    for missing in stage.FILES:
        local = root / 'local'
        local.mkdir(exist_ok=True)
        for p in stage.FILES:
            (local / p.name).write_bytes((stage.HERE / p.name).read_bytes())
        (local / missing.name).write_bytes(b'changed')
        dest = root / 'invalid'
        with patch.object(stage, 'HERE', local):
            refused('changed source ' + missing.name, install, dest)
        check('source rejected before writing ' + missing.name, not dest.exists())


def main():
    with tempfile.TemporaryDirectory(prefix='synthetic-inbox-stage-') as name:
        work = Path(name).resolve()
        admission(work)
        lifecycle(work)
        drift(work)
        errors(work)
    print(json.dumps(dict(status='OFFLINE_PASS', count=len(checks), checks=checks), indent=2))


if __name__ == '__main__':
    main()
