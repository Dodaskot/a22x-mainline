#!/usr/bin/env python3
"""Replace the GNOME Calls 48.2-1 ModemManager plugin on Debian arm64."""
import argparse
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import stat
import subprocess
import tempfile
import time

PLUGIN = Path('/usr/lib/aarch64-linux-gnu/calls/plugins/provider/mm/libmm.so')
BIN = Path('/usr/bin/gnome-calls')
STOCK = 'e46b3b6cc2ee4f47892b4d7d32ae9c6616b7e6cb3a18636b28c99f3dd99a4204'
BINARY = 'db9709dd66438a4bd9d3bd82279eb5c967a79d08de014e9ac163464c1f487535'
APP = 'org.gnome.Calls'
MM = 'org.freedesktop.ModemManager1'
MODEMS = '/org/freedesktop/ModemManager1/Modem'
MODEM_PATH = re.compile(re.escape(MODEMS) + r'/[0-9]+')
DBUS = 'org.freedesktop.DBus'
UNIT = 'calls-daemon.service'


def require(test, message):
    if not test:
        raise RuntimeError(message)


def trusted_path(path):
    for parent in (path, *path.parents):
        st = parent.lstat()
        require(st.st_uid == os.geteuid() and not st.st_mode & 0o022 and
                (stat.S_ISDIR(st.st_mode) or stat.S_ISREG(st.st_mode)),
                "Untrusted file or directory in deployment path")


def stamp(path):
    try:
        st = path.lstat()
    except FileNotFoundError:
        return None
    require(stat.S_ISREG(st.st_mode), "Expected a regular file")
    return [hashlib.sha256(path.read_bytes()).hexdigest(), stat.S_IMODE(st.st_mode),
            st.st_uid, st.st_gid]


def sync_dir(path):
    fd = os.open(path, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


@contextlib.contextmanager
def temporary(path):
    fd, temp = tempfile.mkstemp(prefix=".stage-gnome-calls-", dir=path.parent)
    os.close(fd)
    temp = Path(temp)
    try:
        yield temp
    finally:
        temp.unlink(missing_ok=True)


def preserve(src, dst):
    subprocess.run(["cp", "--preserve=all", "--", src, dst], check=True)
    require(stamp(src) == stamp(dst), "Exact file copy verification failed")


def publish(temp, path):
    with temp.open("rb") as f:
        os.fsync(f.fileno())
    os.replace(temp, path)
    sync_dir(path.parent)


def backup(path):
    return path.with_name(path.name + ".before-d13")


def command(argv, soft=False):
    result = subprocess.run(argv, capture_output=True, text=True, timeout=15)
    if result.returncode:
        if soft:
            return None
        raise RuntimeError('Service or D-Bus query failed')
    return result.stdout.strip()


def mapping(pid, plugin, proc=Path('/proc')):
    expected = plugin.stat()
    rows = (proc / str(pid) / 'maps').read_text().splitlines()
    providers = set()
    mapped = False
    for line in rows:
        fields = line.split(maxsplit=5)
        if len(fields) != 6 or 'x' not in fields[1]:
            continue
        path = fields[5]
        if '/calls/plugins/provider/' in path:
            providers.add(path)
        if path != str(plugin):
            continue
        major, minor = (int(s, 16) for s in fields[3].split(':'))
        mapped |= ((os.makedev(major, minor), int(fields[4])) ==
                   (expected.st_dev, expected.st_ino))
    return mapped, providers


class GUI:
    def __init__(self, uid):
        self.uid = uid
        username = pwd.getpwuid(uid).pw_name
        self.prefix = ['runuser', '-u', username, '--', 'env', 'LC_ALL=C',
                       f'XDG_RUNTIME_DIR=/run/user/{uid}',
                       f'DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus']

    def bus(self, *args, soft=False):
        return command([*self.prefix, 'busctl', '--user', '--timeout=3', *args], soft=soft)

    def holder(self):
        return self.bus('call', DBUS, '/org/freedesktop/DBus', DBUS, 'GetNameOwner',
                        's', APP, soft=True)

    @classmethod
    def select(cls, pending_uid=None):
        sessions = []
        for socket in Path('/run/user').glob('*/bus'):
            text = socket.parent.name
            if text.isdecimal() and socket.is_socket():
                session = cls(int(text))
                if session.holder():
                    sessions.append(session)
        if len(sessions) == 1:
            session, = sessions
            require(pending_uid is None or session.uid == pending_uid,
                    'GNOME Calls owner changed during transaction')
            return session
        if not sessions and pending_uid is not None:
            return cls(pending_uid)
        raise RuntimeError('Could not identify one active GNOME Calls owner')

    def systemctl(self, *args):
        return command([*self.prefix, 'systemctl', '--user', *args])

    def identity(self, pending=False):
        values = self.systemctl('show', UNIT, '-p', 'ActiveState', '-p', 'MainPID')
        unit = dict(line.split('=', 1) for line in values.splitlines())
        pid = int(unit['MainPID'])
        holder = self.holder()
        if pending and not holder and not pid and unit['ActiveState'] in ('inactive', 'failed'):
            return None
        require(holder is not None and re.fullmatch(r's ":[0-9]+\.[0-9]+"', holder),
                'GUI service has no established bus owner')
        unique = holder.split('"')[1]
        owner = self.bus('call', DBUS, '/org/freedesktop/DBus', DBUS,
                         'GetConnectionUnixProcessID', 's', unique)
        require(unit['ActiveState'] == 'active' and pid > 1 and owner == f'u {pid}',
                'GUI service and bus owner disagree')
        unix_user = self.bus('call', DBUS, '/org/freedesktop/DBus', DBUS,
                             'GetConnectionUnixUser', 's', unique)
        require(Path(f'/proc/{pid}/exe').samefile(BIN) and unix_user == f'u {self.uid}',
                'Unexpected GUI executable or UID')
        return pid, unique

    def idle(self, identity):
        # List only object paths. A second modem may have its own active call.
        # Data-only modems do not implement Modem.Voice.
        from xml.etree import ElementTree
        paths = command(['busctl', '--system', '--list', 'tree', MM]).splitlines()
        voice_modems = []
        for path in paths:
            if not MODEM_PATH.fullmatch(path.strip()):
                continue
            path = path.strip()
            xml = command(['busctl', '--system', '--xml-interface', 'introspect', MM, path])
            if not any(iface.get('name') == MM + '.Modem.Voice'
                       for iface in ElementTree.fromstring(xml).findall('interface')):
                continue
            voice_modems.append(path)
            calls = command(['busctl', '--system', '--timeout=3', 'call', MM, path,
                             MM + '.Modem.Voice', 'ListCalls'])
            require(calls == 'ao 0', 'Modem call list is not empty')
        require(voice_modems, 'No ModemManager voice modem available for preflight')
        if identity:
            paths = self.bus('--list', 'tree', identity[1]).splitlines()
            require(not any(p.strip().startswith('/org/gnome/Calls/Call/') for p in paths),
                    'GNOME Calls still exposes a call')

    def action(self, unique, name, signature):
        data = json.loads(self.bus('--json=short', 'call', unique, '/org/gnome/Calls',
                                   'org.gtk.Actions', 'Describe', 's', name))
        require(data.get('type') == '(bgav)' and len(data['data']) == 1,
                'Unexpected action description')
        enabled, parameter, _state = data['data'][0]
        require(parameter == signature and isinstance(enabled, bool), 'Unexpected action signature')
        return enabled

    def health(self, plugin, identity, witness=None):
        require(identity is not None, 'GUI process is unavailable')
        pid, unique = identity
        mapped, providers = mapping(pid, plugin)
        require(mapped, 'GUI did not map the installed plugin inode')
        require(self.action(unique, 'dial', 's') and self.action(unique, 'dial-tel', '(ss)'),
                'Dial or telephone origin is not ready')
        # In 48.2 dial-tel is enabled iff a tel origin exists. With no
        # alternative provider it proves MM is that origin. SIP, when active,
        # always contributes a sip origin. A matching startup IPC can
        # disambiguate installations with additional loaded providers.
        other = {p for p in providers if p != str(plugin)}
        only_mm = not other or (all('/provider/sip/' in p for p in other)
                                and not self.action(unique, 'dial-sip', '(ss)'))
        require(only_mm or (witness is not None and witness(pid)),
                'Could not attribute the active tel origin to the loaded MM plugin')
        require(self.identity() == identity, 'GUI owner changed during verification')
        self.proof = dict(dial=True, dial_tel=True,
                          mm_origin='loaded providers' if only_mm else 'CallWaitingQuery sender')

    def restart(self):
        self.systemctl('restart', UNIT)

    def wait(self, plugin, old, witness):
        deadline = time.monotonic() + 16
        error = None
        while time.monotonic() < deadline:
            try:
                new = self.identity()
                require(old is None or (new[0] != old[0] and new[1] != old[1]),
                        'GUI PID or bus owner did not change')
                self.health(plugin, new, witness)
                return new
            except (OSError, ValueError, RuntimeError) as exc:
                error = exc
                time.sleep(.2)
        raise RuntimeError(f'GUI postcheck failed: {error}')


@contextlib.contextmanager
def observe_origin():
    # For an ambiguous provider set, attribute the constructor's side-effect-free
    # CallWaitingQuery to the new GUI through its unique SYSTEM bus sender.
    from gi.repository import Gio, GLib
    from threading import Lock
    flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
    conn = Gio.DBusConnection.new_for_address_sync(Gio.dbus_address_get_for_bus_sync(Gio.BusType.SYSTEM),
                                                   flags, None, None)
    conn.set_exit_on_close(False)
    lock = Lock()
    senders = set()
    iface = MM + '.Modem.Voice'
    rule = f"type='method_call',interface='{iface}',member='CallWaitingQuery',path_namespace='{MODEMS}'"

    def record(_connection, message, incoming, _data):
        if incoming and message.get_message_type() == Gio.DBusMessageType.METHOD_CALL:
            if (message.get_interface() == iface and message.get_member() == 'CallWaitingQuery'
                    and MODEM_PATH.fullmatch(message.get_path() or '')):
                with lock:
                    senders.add((message.get_sender(), message.get_destination()))
            return None
        return message

    conn.add_filter(record, None)
    try:
        try:
            conn.call_sync(DBUS, '/org/freedesktop/DBus', DBUS + '.Monitoring', 'BecomeMonitor',
                           GLib.Variant('(asu)', ([rule], 0)), None, Gio.DBusCallFlags.NONE, 3000, None)
        except GLib.Error:
            # The normal single-provider test remains available without monitoring.
            pass

        def confirmed(pid):
            with lock:
                seen = list(senders)
            for sender, destination in seen:
                if destination != MM:
                    name = command(['busctl', '--system', 'call', DBUS, '/org/freedesktop/DBus',
                                    DBUS, 'GetNameOwner', 's', MM], soft=True)
                    if name != f's "{destination}"':
                        continue
                owner = command(['busctl', '--system', 'call', DBUS, '/org/freedesktop/DBus',
                                 DBUS, 'GetConnectionUnixProcessID', 's', sender], soft=True)
                if owner == f'u {pid}':
                    return True
            return False
        yield confirmed
    finally:
        if not conn.is_closed():
            conn.close_sync(None)


def attrs(path):
    return {name: hashlib.sha256(os.getxattr(path, name)).hexdigest()
            for name in sorted(os.listxattr(path))}


def original_metadata(path):
    return {'mtime_ns': path.stat().st_mtime_ns, 'xattrs': attrs(path)}


def receipt_path(plugin):
    return plugin.with_name(plugin.name + '.d13-transaction.json')


def save(path, state):
    with temporary(path) as tmp:
        tmp.write_text(json.dumps(state, sort_keys=True))
        publish(tmp, path)


def inspect(plugin, pin):
    current = stamp(plugin)
    saved = backup(plugin)
    original = stamp(saved)
    journal = receipt_path(plugin)
    state = None
    if journal.exists() or journal.is_symlink():
        st = journal.lstat()
        require(stat.S_ISREG(st.st_mode) and not st.st_mode & 0o077 and st.st_uid == os.geteuid(),
                'Invalid transaction receipt')
        state = json.loads(journal.read_text())
        require(original == state['original'] and original is not None
                and original_metadata(saved) == state['metadata'], 'Backup differs from transaction')
        if pin is None:
            pin = state['pin']
            require(re.fullmatch(r'[0-9a-f]{64}', pin) and pin != STOCK, 'Invalid recorded candidate SHA')
        require(state['pin'] == pin or (not state['pending'] and current == original),
                'A different candidate still owns this installation')
    require(current is not None and current[0] in (STOCK, pin), 'Unexpected installed plugin')
    if original is not None:
        require(original[0] == STOCK and original[1:] == current[1:]
                and attrs(saved) == attrs(plugin), 'Backup metadata mismatch')
        if state is None:
            require(current == original and original_metadata(saved) == original_metadata(plugin),
                    'Unrecorded backup differs from stock plugin')
    require(current[0] == STOCK or (original is not None and state is not None),
            'Candidate has no verified baseline receipt')
    return current, original, state


def replace(plugin, src, fingerprint):
    with temporary(plugin) as tmp:
        preserve(backup(plugin), tmp)
        if src is not None:
            tmp.write_bytes(src)
        require(stamp(tmp) == fingerprint and attrs(tmp) == attrs(backup(plugin)),
                'Prepared plugin failed verification')
        if src is None:
            require(original_metadata(tmp) == original_metadata(backup(plugin)),
                    'Restored metadata mismatch')
        publish(tmp, plugin)
    require(stamp(plugin) == fingerprint, 'Installed plugin verification failed')


def inputs(candidate, pin):
    require(re.fullmatch(r'[0-9a-f]{64}', pin) and pin != STOCK, 'Invalid independent candidate SHA')
    if candidate is None:
        return None
    require(not candidate.is_symlink(), 'Candidate is a symbolic link')
    data = candidate.read_bytes()
    require(hashlib.sha256(data).hexdigest() == pin, 'Candidate SHA mismatch')
    require(data[:6] == b'\x7fELF\x02\x01' and data[16:20] == b'\x03\x00\xb7\x00',
            'Expected an AArch64 shared ELF')
    return data


def transact(plugin, action, pin, data, gui, witness=None):
    current, original, state = inspect(plugin, pin)
    if pin is None and state is not None:
        pin = state['pin']
    pending = bool(state and state['pending'])
    if pending:
        require(state['uid'] == gui.uid, 'Pending transaction belongs to a different desktop')
    old = gui.identity(pending)
    gui.idle(old)
    if action == 'preflight':
        gui.health(plugin, old, witness)
        require(stamp(plugin) == current, 'Installed target changed during verification')
        return old
    desired = pin if action == 'install' else STOCK
    if not pending and desired == current[0]:
        gui.health(plugin, old, witness)
        require(stamp(plugin) == current, 'Installed target changed during verification')
        return old
    if not pending and action == 'install':
        gui.health(plugin, old, witness)
    require(action == 'rollback' or data is not None, 'Candidate not staged')
    saved = backup(plugin)
    if original is None:
        require(current[0] == STOCK, 'Initial plugin is not the package baseline')
        with temporary(saved) as tmp:
            preserve(plugin, tmp)
            publish(tmp, saved)
        original = stamp(saved)
        require(original == current and original_metadata(saved) == original_metadata(plugin),
                'Backup verification failed')
    journal = receipt_path(plugin)
    state = dict(original=original, metadata=original_metadata(saved), pin=pin, pending=True, uid=gui.uid)
    save(journal, state)
    wanted = [desired, *original[1:]]
    try:
        if current != wanted:
            require(stamp(plugin) == current, 'Plugin changed after preflight')
            replace(plugin, data if action == 'install' else None, wanted)
        require(gui.identity(pending) == old, 'GUI owner changed before restart')
        gui.idle(old)
        gui.restart()
        result = gui.wait(plugin, old, witness)
        require(stamp(plugin) == wanted and stamp(saved) == original,
                'Verified files changed during postcheck')
    except BaseException:
        if action == 'install':
            restored, bak, _ = inspect(plugin, pin)
            require(bak == original, 'Backup changed before rollback')
            if restored != original:
                replace(plugin, None, original)
            # If a new call or a foreign owner intervened, the original is
            # already back on disk and the receipt allows finishing later.
            now = gui.identity(True)
            gui.idle(now)
            gui.restart()
            gui.wait(plugin, now, witness)
            require(stamp(plugin) == original, 'Automatic rollback did not restore baseline')
            state['pending'] = False
            save(journal, state)
        raise
    state['pending'] = False
    save(journal, state)
    return result


@contextlib.contextmanager
def package_locks():
    with contextlib.ExitStack() as stack:
        for path in ('/var/lib/dpkg/lock-frontend', '/var/lib/dpkg/lock'):
            handle = stack.enter_context(open(path, 'r+b'))
            fcntl.lockf(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('preflight', 'install', 'rollback'))
    parser.add_argument('--candidate-sha256')
    parser.add_argument('--candidate', type=Path)
    args = parser.parse_args()
    require(os.geteuid() == 0, 'Run on the Debian system as root')
    for target in [Path(__file__).absolute(), PLUGIN, BIN]:
        trusted_path(target)
    pin = args.candidate_sha256
    if pin is not None:
        require(re.fullmatch(r'[0-9a-f]{64}', pin) and pin != STOCK, 'Invalid candidate SHA')
    if args.candidate is not None:
        require(pin is not None, 'Supply an independently verified --candidate-sha256')
        trusted_path(args.candidate.absolute())
        data = inputs(args.candidate, pin)
    else:
        data = None
    require(args.action != 'install' or data is not None, 'Missing candidate')
    fd = os.open(PLUGIN.parent, os.O_DIRECTORY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        _cur, _backup, state = inspect(PLUGIN, pin)
        gui = GUI.select(state['uid'] if state and state['pending'] else None)
        monitor = contextlib.nullcontext(None) if args.action == 'preflight' else observe_origin()
        locks = contextlib.nullcontext() if args.action == 'preflight' else package_locks()
        with locks, monitor as witness:
            package = command(['dpkg-query', '-W', '-f=${Status} ${Version} ${Architecture}', 'gnome-calls:arm64'])
            require(package == 'install ok installed 48.2-1 arm64', 'Unexpected GNOME Calls package')
            require(stamp(BIN)[0] == BINARY, 'GNOME Calls executable differs from Debian 48.2-1')
            transact(PLUGIN, args.action, pin, data, gui, witness)
        print(json.dumps(dict(action=args.action, sha256=stamp(PLUGIN)[0], **gui.proof),
                         sort_keys=True))
    finally:
        os.close(fd)


if __name__ == '__main__':
    main()
