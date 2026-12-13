#!/usr/bin/env python3
"""Install or restore the verified Bluetooth-capable GNOME Calls pair on Debian arm64.

This program never changes the modem, its options or desktop enablement. Keep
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
from xml.etree import ElementTree

HERE = Path(__file__).absolute().parent
HELPER = 'a8336d614b56f7f31adec461a31a4d571ce45c5394d20de946900470c7188665'
D13 = 'ff5f713e205804404d79f599af1340990e5becf2229cf2cb8d8b7d163d307ebe'
PREVIOUS = 'f70e2be470075befd36345cc7f6573dd3443a936fc25bb5e5ed7145da2e60e82'
PINS = {'libmm.so': '49b4507a51e7b46e724710c34a68769a62c5b2ebd1bf5867cea2a213fc3a16a0',
        'gnome-calls': '8a7f2998e9eb1b04bf87387d4b12166eea97463584438f26945c6a1b9da6b54b'}


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def helper():
    path = HERE / 'deploy_plugin.py'
    require(path.is_file() and not path.is_symlink(), 'Missing pinned D13 deployment helper')
    data = path.read_bytes()
    require(digest(data) == HELPER, 'D13 deployment helper differs')
    mod = types.ModuleType('calls_deploy')
    exec(compile(data, str(path), 'exec'), vars(mod))
    return mod


d = helper()


def predecessor():
    path = HERE / 'd9_pair.py'
    require(path.is_file() and not path.is_symlink(), 'Missing pinned D9 pair helper')
    data = path.read_bytes()
    require(digest(data) == PREVIOUS, 'D9 pair helper differs')
    mod = types.ModuleType('calls_d9_pair')
    mod.__file__ = str(path)
    exec(compile(data, str(path), 'exec'), vars(mod))
    return mod


d9 = predecessor()


def receipt(plugin):
    return plugin.with_name('libmm.so.calls-bt-pair.json')


def backup(p):
    return p.with_name(p.name + '.before-d16')


def snapshot(p):
    stamp = d.stamp(p)
    if stamp is None:
        return None
    require(p.lstat().st_nlink == 1, 'Expected one regular file link')
    return {'stamp': stamp, 'meta': d.original_metadata(p)}


def legacy(plugin, app):
    return [snapshot(p) for p in (d.backup(plugin), d.receipt_path(plugin),
                                  d9.receipt(plugin), d9.backup(plugin), d9.backup(app))]


def original_pair(paths, uid):
    """Verify an earlier D9 installation with its exact unmodified helper."""
    plugin = paths['libmm.so']
    record = d9.load_record(plugin)
    if record:
        require(record['uid'] == uid and record['status'] != 'pending',
                'D9 owner differs or transaction is pending')
        d9.verify(paths, record)
        if record['status'] == 'installed':
            return
    else:
        require(all(snapshot(d9.backup(p)) is None for p in paths.values()),
                'Unrecorded D9 pair backup')
    _, _, state = d.inspect(plugin, D13)
    require(not state or not state['pending'], 'Outstanding D13 transaction')
    require(snapshot(paths['gnome-calls'])['stamp'][0] == d.BINARY, 'Wrong GNOME Calls baseline')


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
    require(legacy(paths['libmm.so'], paths['gnome-calls']) == rec['legacy'],
            'Original receipt or backup changed')
    baseline = rec['base']
    hashes = {k: v['stamp'][0] for k, v in baseline.items()}
    require(set(baseline) == set(PINS) and
            ((hashes['gnome-calls'] == d.BINARY and hashes['libmm.so'] in (D13, d.STOCK))
             or (hashes == d9.PINS and rec['legacy'][2] is not None)), 'Unexpected baseline pair')
    for key, p in paths.items():
        before = baseline[key]
        require(snapshot(backup(p)) == before, 'Pair backup does not match')
        cur = snapshot(p)
        if cur == before:
            require(rec['status'] != 'installed', 'Expected candidate on disk')
        else:
            require(rec['status'] != 'baseline' and cur is not None and
                    cur['stamp'] == [PINS[key], *before['stamp'][1:]] and
                    cur['meta']['xattrs'] == before['meta']['xattrs'], 'Unrecognized current file')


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


def mm_quiet():
    """The original GUI helper also checks all voice paths and exported Calls."""
    paths = d.command(['busctl', '--system', '--list', 'tree', d.MM]).splitlines()
    seen = False
    for p in (v.strip() for v in paths):
        if not d.MODEM_PATH.fullmatch(p):
            continue
        xml = d.command(['busctl', '--system', '--xml-interface', 'introspect', d.MM, p])
        for iface in ElementTree.fromstring(xml).findall('interface'):
            name = iface.get('name')
            if name == d.MM + '.Modem.Voice':
                seen = True
                if any(prop.get('name') == 'A22xCallManagement' for prop in iface.findall('property')):
                    value = d.command(['busctl', '--system', '--timeout=3', 'get-property',
                                       d.MM, p, name, 'A22xCallManagement'])
                    require(value == 'b false', 'Disable both multi-call options before UI transition')
            if name == d.MM + '.Modem.Modem3gpp.Ussd':
                value = d.command(['busctl', '--system', '--timeout=3', 'get-property',
                                   d.MM, p, name, 'State'])
                require(value == 'u 1', 'A USSD session is not idle')
    require(seen, 'No voice provider available')


class GUI(d.GUI):
    def idle(self, identity):
        super().idle(identity)
        mm_quiet()

    def identity(self, pending=False):
        if not pending:
            return super().identity(False)
        # During the two renames the old GUI can still be serving from its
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
                    digest(exe.read_bytes()) in (d.BINARY, d9.PINS['gnome-calls'], PINS['gnome-calls']),
                    'Unexpected detached GUI executable')
        return pid, unique


def transact(plugin, app, action, data, gui, witness=None):
    require(action in ('preflight', 'install', 'rollback'), 'Unknown pair action')
    paths = {'libmm.so': plugin, 'gnome-calls': app}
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
        for key in (tuple(paths) if desired else tuple(reversed(paths))):
            require(gui.identity(True) == expected, 'Owner changed during pair update')
            gui.idle(expected)
            verify(paths, rec)
            rewrite(paths[key], rec['base'][key], desired[key] if desired else None)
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
    for p in (Path(__file__).absolute(), HERE / 'deploy_plugin.py', HERE / 'd9_pair.py', d.PLUGIN, d.BIN):
        d.trusted_path(p)
    data = None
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
