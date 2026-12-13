#!/usr/bin/env python3
"""Install or restore the verified GNOME Calls selector pair on Debian arm64.

This program keeps the existing D16 provider, journal and backups intact. Keep
the two multi-call options disabled while the UI owner is being replaced.
Run with python3 -IB from a private, trusted directory, as documented.
"""
import argparse
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import types

HERE = Path(__file__).absolute().parent
PRIOR = HERE.parent
D16 = '5dbb903a04bd5cd7109a8ea90045a0d38ae608c77e95019ea035c09700a2b631'
PINS = {'libmm.so': '49b4507a51e7b46e724710c34a68769a62c5b2ebd1bf5867cea2a213fc3a16a0',
        'gnome-calls': '5733554de171d6332cd89796bf4c953086c3bd0d625080ce7d99649c8528c65c'}


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def predecessor():
    path = PRIOR / 'ui_pair.py'
    require(path.is_file() and not path.is_symlink() and path.resolve() == path,
            'Missing regular D16 helper')
    data = path.read_bytes()
    require(digest(data) == D16, 'D16 pair helper differs')
    mod = types.ModuleType('calls_d16_pair')
    mod.__file__ = str(path)
    exec(compile(data, str(path), 'exec'), vars(mod))
    return mod


d16 = predecessor()
d = d16.d
snapshot = d16.snapshot


def receipt(plugin):
    return plugin.with_name('libmm.so.calls-selector-pair.json')


def backup(p):
    return p.with_name(p.name + '.before-selector')


def legacy(plugin, app):
    return [*d16.legacy(plugin, app), snapshot(d16.receipt(plugin)),
            snapshot(d16.backup(plugin)), snapshot(d16.backup(app))]


def prior_receipt(plugin, uid):
    rec = d16.load_record(plugin)
    require(rec and rec['uid'] == uid and rec['status'] == 'installed',
            'A verified, installed D16 pair is required')
    return rec


def original_pair(paths, uid):
    d16.verify(paths, prior_receipt(paths['libmm.so'], uid))


def load_record(plugin):
    path = receipt(plugin)
    try:
        s = path.lstat()
    except FileNotFoundError:
        return None
    require(stat.S_ISREG(s.st_mode) and not s.st_mode & 0o077 and s.st_uid == os.geteuid()
            and s.st_nlink == 1 and s.st_size <= 65536, 'Invalid pair receipt')
    rec = json.loads(path.read_text())
    require(rec['version'] == 1 and rec['pins'] == PINS and rec['status'] in
            ('baseline', 'pending', 'installed') and type(rec['uid']) is int,
            'Unrecognized pair receipt')
    return rec


def source(folder):
    files = {}
    for key, pin in PINS.items():
        path = folder / key
        require(not path.is_symlink() and path.is_file() and path.stat().st_size <= 2000000,
                'Invalid candidate file')
        data = path.read_bytes()
        require(digest(data) == pin and data[:6] == b'\x7fELF\x02\x01'
                and data[16:20] == b'\x03\x00\xb7\x00', 'Candidate hash or ELF differs')
        files[key] = data
    return files


def copy_before(p, original):
    saved = backup(p)
    if snapshot(saved) is None:
        with d.temporary(saved) as temp:
            d.preserve(p, temp)
            require(snapshot(temp) == original == snapshot(p), 'Backup verification failed')
            with temp.open('rb') as f:
                os.fsync(f.fileno())
            os.link(temp, saved)
            temp.unlink()
            d.sync_dir(saved.parent)
    require(snapshot(saved) == original, 'Refusing to overwrite an existing backup')


def verify(paths, rec):
    plugin, app = paths['libmm.so'], paths['gnome-calls']
    old = prior_receipt(plugin, rec['uid'])
    require(legacy(plugin, app) == rec['legacy'], 'Earlier receipt or backup changed')
    baseline = rec['base']
    require({k: v['stamp'][0] for k, v in baseline.items()} == d16.PINS,
            'Unexpected D16 baseline')
    for key, path in paths.items():
        require(snapshot(backup(path)) == baseline[key], 'Pair backup does not match')
    # Both pairs have the identical provider. Do not replace its inode.
    require(snapshot(plugin) == baseline['libmm.so'], 'D16 provider changed')
    prior = baseline['gnome-calls']
    current = snapshot(app)
    if current == prior:
        require(rec['status'] != 'installed', 'Expected selector application on disk')
        d16.verify(paths, old)
    else:
        require(rec['status'] != 'baseline' and current is not None and
                current['stamp'] == [PINS['gnome-calls'], *prior['stamp'][1:]] and
                current['meta']['xattrs'] == prior['meta']['xattrs'],
                'Unrecognized application')


def fresh(paths, uid):
    plugin = paths['libmm.so']
    original_pair(paths, uid)
    base = {k: snapshot(p) for k, p in paths.items()}
    for key, path in paths.items():
        existing = snapshot(backup(path))
        require(existing is None or existing == base[key], 'Conflicting unrecorded backup')
    return dict(version=1, uid=uid, status='baseline', pins=PINS, base=base,
                legacy=legacy(plugin, paths['gnome-calls']))


def rewrite(path, before, payload):
    """Inherit all metadata from the verified original, then publish by rename."""
    initial = snapshot(path)
    require(snapshot(backup(path)) == before, 'Backup changed before staging')
    target = before['stamp'][0] if payload is None else PINS[path.name]
    if initial['stamp'][0] == target:
        return
    with d.temporary(path) as tmp:
        d.preserve(backup(path), tmp)
        if payload is not None:
            require(digest(payload) == target, 'Wrong replacement bytes')
            tmp.write_bytes(payload)
        final = snapshot(tmp)
        require(final['stamp'] == [target, *before['stamp'][1:]] and
                final['meta']['xattrs'] == before['meta']['xattrs'] and
                (payload is not None or final == before), 'Prepared file verification failed')
        require(snapshot(path) == initial and snapshot(backup(path)) == before,
                'File changed during payload preparation')
        d.publish(tmp, path)
        require(snapshot(path) == final, 'File changed during publication')


class GUI(d16.GUI):
    def identity(self, pending=False):
        if not pending:
            return super().identity(False)
        # During the application rename the old GUI can still be serving from its
        # detached executable. Check its exact expected path and contents.
        unit = dict(row.split('=', 1) for row in
                    self.systemctl('show', d.UNIT, '-p', 'ActiveState', '-p', 'MainPID').splitlines())
        pid = int(unit['MainPID'])
        holder = self.holder()
        if not holder and not pid and unit['ActiveState'] in ('inactive', 'failed'):
            return None
        require(holder is not None and re.fullmatch(r's ":[0-9]+\.[0-9]+"', holder),
                'GUI service has no established owner')
        unique = holder.split('"')[1]
        args = ['call', d.DBUS, '/org/freedesktop/DBus', d.DBUS]
        owner = self.bus(*args, 'GetConnectionUnixProcessID', 's', unique)
        uid = self.bus(*args, 'GetConnectionUnixUser', 's', unique)
        require(unit['ActiveState'] == 'active' and pid > 1 and owner == f'u {pid}'
                and uid == f'u {self.uid}', 'GUI service, process, and owner disagree')
        exe = Path(f'/proc/{pid}/exe')
        if not exe.samefile(d.BIN):
            require(os.readlink(exe) == str(d.BIN) + ' (deleted)' and
                    digest(exe.read_bytes()) in (d16.PINS['gnome-calls'], PINS['gnome-calls']),
                    'Unexpected detached GUI executable')
        return pid, unique


def transact(plugin, app, action, data, gui, witness=None):
    require(action in ('preflight', 'install', 'rollback'), 'Unknown pair action')
    paths = {'libmm.so': plugin, 'gnome-calls': app}
    require(action == 'install' or data is None, 'Unexpected pair input')
    if action == 'install':
        require(data and set(data) == set(PINS) and
                all(digest(data[k]) == v for k, v in PINS.items()), 'Both verified inputs required')
    existing = load_record(plugin)
    rec = existing or fresh(paths, gui.uid)
    require(rec['uid'] == gui.uid, 'Desktop owner changed')
    pending = rec['status'] == 'pending'
    require(not pending or action == 'rollback', 'Pending pair transaction requires rollback')
    if existing:
        verify(paths, rec)
    old = gui.identity(pending)
    gui.idle(old)
    if not pending:
        gui.health(plugin, old, witness)
    if action == 'preflight' or (action == 'install' and rec['status'] == 'installed') or (
            action == 'rollback' and rec['status'] == 'baseline'):
        return rec['status']
    if not existing:
        for name, p in paths.items():
            copy_before(p, rec['base'][name])
        verify(paths, rec)
    rec['status'] = 'pending'
    d.save(receipt(plugin), rec)
    restarted = False

    def commit(desired, expected):
        nonlocal restarted
        require(gui.identity(True) == expected, 'Owner changed during pair update')
        gui.idle(expected)
        verify(paths, rec)
        rewrite(app, rec['base']['gnome-calls'], desired['gnome-calls'] if desired else None)
        require(gui.identity(True) == expected, 'Owner changed before restart')
        gui.idle(expected)
        final = dict(rec, status='installed' if desired else 'baseline')
        verify(paths, final)
        restarted = True
        gui.restart()
        new = gui.wait(plugin, expected, witness)
        require(gui.identity() == new, 'Owner changed after restart')
        verify(paths, final)
        if not desired:
            original_pair(paths, rec['uid'])
        gui.idle(new)
        require(gui.identity() == new, 'Owner changed after postcheck')
        verify(paths, final)
        d.save(receipt(plugin), final)
        return final['status']

    try:
        return commit(data if action == 'install' else None, old)
    except BaseException:
        if action == 'install' and load_record(plugin) == rec:
            # Unknown files, a new call or lost ownership block rollback. The
            # private receipt keeps both original fingerprints for recovery.
            current = gui.identity(True)
            require(restarted or current == old, 'Unexpected new GUI owner before restart')
            gui.idle(current)
            if not restarted and all(snapshot(p) == rec['base'][k] for k, p in paths.items()):
                # No target had been replaced. Keep the existing GUI.
                final = dict(rec, status='baseline')
                verify(paths, final)
                d.save(receipt(plugin), final)
            else:
                commit(None, current)
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('preflight', 'install', 'rollback'))
    parser.add_argument('--folder', type=Path)
    args = parser.parse_args()
    require(os.geteuid() == 0 and sys.flags.isolated and sys.flags.dont_write_bytecode,
            'Use python3 -IB as root on the Debian target')
    for p in (Path(__file__).absolute(), PRIOR / 'deploy_plugin.py', PRIOR / 'd9_pair.py',
              PRIOR / 'ui_pair.py', d.PLUGIN, d.BIN):
        d.trusted_path(p)
    data = None
    require((args.action == 'install') == bool(args.folder), 'Supply a pair for install only')
    if args.folder:
        for file in PINS:
            d.trusted_path(args.folder.absolute() / file)
        data = source(args.folder)
    with contextlib.ExitStack() as stack:
        fd = os.open(d.PLUGIN.parent, os.O_DIRECTORY)
        stack.callback(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        rec = load_record(d.PLUGIN)
        gui = GUI.select(rec['uid'] if rec else None)
        witness = None
        if args.action != 'preflight':
            stack.enter_context(d.package_locks())
            witness = stack.enter_context(d.observe_origin())
        package = d.command(['dpkg-query', '-W', '-f=${Status} ${Version} ${Architecture}', 'gnome-calls:arm64'])
        require(package == 'install ok installed 48.2-1 arm64', 'Unexpected package version')
        status = transact(d.PLUGIN, d.BIN, args.action, data, gui, witness)
        print(json.dumps(dict(action=args.action, status=status, **gui.proof), sort_keys=True))


if __name__ == '__main__':
    main()
