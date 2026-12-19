"""Differential replay on two disposable D-Bus daemons with no activatable services.

Run with python3 -I -B tests/private_bus.py /path/to/a22x-notify.
Pass --sysroot DIR to run the ARM64 executable through qemu-aarch64.
"""
import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

from gi.repository import Gio, GLib

ORACLE = (Path(__file__).resolve().parents[2] /
          'modem-userspace/root-usr/lib/a22x/lib/a22x-modem/a22x-notify.py')
LOGIN = 'org.freedesktop.login1'
PROPS = 'org.freedesktop.DBus.Properties'
NOTIFY = 'org.freedesktop.Notifications'
TITLE = 'Сповіщення (тест)'
BODY = 'Синтетичний текст.\n<test> % !'
BASE_ENV = {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C.UTF-8'}
V = GLib.Variant


@contextmanager
def isolated_bus(socket, name, handler):
    # No system or session configuration includes, service directories or TCP.
    config = socket.with_suffix('.xml')
    address = 'unix:path=' + Gio.dbus_address_escape_value(str(socket))
    config.write_text(f"""<busconfig>
      <listen>{address}</listen><auth>EXTERNAL</auth>
      <policy context="default">
        <allow user="*"/><allow send_destination="*"/>
        <allow receive_sender="*"/><allow own="*"/>
      </policy>
    </busconfig>""")
    with subprocess.Popen(['dbus-daemon', '--nofork', '--nopidfile', '--print-address=1',
                           f'--config-file={config}'], env=BASE_ENV, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, text=True) as daemon:
        try:
            assert daemon.stdout.readline().strip() and socket.is_socket()
            flags = (Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
                     Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION)
            conn = Gio.DBusConnection.new_for_address_sync(address, flags, None, None)
            try:
                reply = conn.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
                                       'org.freedesktop.DBus', 'RequestName', V('(su)', (name, 4)),
                                       GLib.VariantType.new('(u)'), Gio.DBusCallFlags.NONE, 1500, None)
                assert reply.unpack() == (1,)
                token = conn.add_filter(handler)
                try:
                    yield address
                finally:
                    conn.remove_filter(token)
            finally:
                conn.close_sync(None)
        finally:
            daemon.terminate()
            daemon.wait(timeout=3)


class Fixture:
    def __init__(self, base):
        self.base = base
        self.runtime = base / '%'
        self.runtime.mkdir()
        (base / 'link').symlink_to(self.runtime)
        (base / 's').mkdir()
        (base / 's/bus').symlink_to(self.runtime / 'bus')
        (base / 'f').mkdir()
        (base / 'f/bus').touch()

    def handle(self, conn, msg, incoming, _user=None):
        if not incoming or msg.get_message_type() != Gio.DBusMessageType.METHOD_CALL:
            return msg
        try:
            body = msg.get_body()
            call = (msg.get_destination(), msg.get_path(), msg.get_interface(), msg.get_member(),
                    bool(msg.get_flags() & Gio.DBusMessageFlags.NO_AUTO_START),
                    body.get_type_string(), body.unpack())
            self.calls.append(call)
            if call[0] == NOTIFY:
                hint = body.get_child_value(6).lookup_value('urgency', GLib.VariantType.new('y'))
                assert hint is not None and hint.get_byte() == 2
            result = self.answer(*call)
            if self.case == 'login-timeout' or (self.case == 'notify-timeout' and call[0] == NOTIFY):
                return None
            if result is None:
                reply = msg.new_method_error_literal('org.example.Unavailable', 'synthetic')
            else:
                reply = msg.new_method_reply()
                reply.set_body(result)
        except Exception as exc:
            self.failure = exc
            reply = msg.new_method_error_literal('org.example.TestFailure', 'synthetic')
        conn.send_message(reply, Gio.DBusSendMessageFlags.NONE)
        return None

    def answer(self, service, path, interface, method, no_start, signature, args):
        case = self.case
        if service == NOTIFY:
            assert path == '/org/freedesktop/Notifications'
            assert interface == NOTIFY and method == 'Notify' and not no_start
            assert signature == '(susssasa{sv}i)'
            icon, timeout = (('network-cellular-offline-symbolic', 20000)
                             if self.kind == 'modem' else ('dialog-warning-symbolic', 0))
            assert args == ('A22x', 0, icon, self.title, self.body, [], {'urgency': 2}, timeout)
            return {'notify-error': None, 'wrong-return': V('(s)', ('wrong',)),
                    'extra-return': V('(uu)', (1, 2)), 'empty-return': V('()', ())}.get(case, V('(u)', (9,)))
        assert service == LOGIN and no_start
        if method == 'GetSeat':
            assert path == '/org/freedesktop/login1' and interface == LOGIN + '.Manager'
            assert signature == '(s)' and args == ('seat0',)
            self.lookups += 1
            if case == 'login-error':
                return None
            return V('(o)', ('/seat',))
        assert interface == PROPS
        if path == '/seat':
            assert (method, signature, args) == ('Get', '(ss)', (LOGIN + '.Seat', 'ActiveSession'))
            session = '' if case == 'no-session' else 'active'
            if case == 'new-session' and self.lookups == 2:
                session = 'new'
            session_path = '/' if case == 'no-path' else '/session'
            return V('(v)', (V('(so)', (session, session_path)),))
        if path == '/session':
            assert (method, signature, args) == ('GetAll', '(s)', (LOGIN + '.Session',))
            uid = os.geteuid()
            if case == 'root':
                uid = 0
            elif case == 'foreign' or (case == 'changed-uid' and self.lookups == 3):
                uid += 1
            fields = {
                'Id': V('s', 'other' if case == 'changed-id' else
                        'new' if case == 'new-session' and self.lookups == 2 else 'active'),
                'Seat': V('(so)', ('seat1' if case == 'wrong-seat' else 'seat0', '/seat')),
                'Active': V('b', case != 'inactive' and not (case == 'switch' and self.lookups == 3)),
                'Remote': V('b', case == 'remote'),
                'Class': V('s', case if case.startswith('user') or case == 'greeter' else 'user'),
                'Type': V('s', case if case in ('x11', 'mir', 'tty') else 'wayland'),
                'User': V('(uo)', (uid, '/user')),
                'Other': V('a(so)', [('irrelevant', '/other')]),
            }
            if case == 'missing':
                del fields['Active']
            return V('(a{sv})', (fields,))
        assert path == '/user'
        assert (method, signature, args) == ('Get', '(ss)', (LOGIN + '.User', 'RuntimePath'))
        runtime = {'relative': 'relative', 'link-dir': self.base / 'link',
                   'link-file': self.base / 's', 'regular-file': self.base / 'f',
                   'absent': self.base / 'absent'}.get(case, self.runtime)
        if case == 'changed-runtime' and self.lookups == 3:
            runtime = self.base / 'other'
        if case == 'changed-spelling' and self.lookups == 3:
            runtime = str(runtime) + '/'
        return V('(v)', (V('s', str(runtime)),))

    def run(self, cmd, case, args, expected):
        self.case, self.calls, self.lookups, self.failure = case, [], 0, None
        self.kind, self.title, self.body = args[-3:] if len(args) >= 3 else ('', '', '')
        start = time.monotonic_ns()
        # Keep stdin open until the helper terminates. No stdin handshake is allowed.
        with subprocess.Popen(cmd + args, env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE) as child:
            try:
                child.wait(timeout=10)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
            stdout, stderr = child.communicate()
        elapsed_ms = (time.monotonic_ns() - start) / 1e6
        if case in ('login-timeout', 'notify-timeout'):
            assert elapsed_ms >= (900 if case == 'login-timeout' else 4900), elapsed_ms
        if self.failure:
            raise self.failure
        assert child.returncode == expected, (case, cmd[0], child.returncode, self.calls, stderr)
        assert not stdout and not stderr, (case, stdout, stderr)
        if expected == 0:
            assert self.lookups == (2 if args[0] == '--deliver' else 3)
        sent = sum(c[0] == NOTIFY for c in self.calls)
        assert sent == int(expected == 0 or case in ('notify-error', 'notify-timeout', 'wrong-return',
                                                    'extra-return', 'empty-return')), (case, sent)
        return self.calls, elapsed_ms


def compare(binary, sysroot):
    if not __debug__ or os.geteuid() == 0 or os.geteuid() != os.getuid():
        raise SystemExit('Run tests with assertions enabled as an ordinary unprivileged user')
    oracle = [sys.executable, '-I', '-B', str(ORACLE)]
    native = (['qemu-aarch64', '-L', sysroot] if sysroot else []) + [binary]
    default = ['cell-broadcast', TITLE, BODY]
    cases = [('ok', default, 0), ('modem', ['modem', '', ''], 0),
             ('child', ['--deliver', 'active', *default], 0),
             ('stale-child', ['--deliver', 'old', *default], 1),
             ('invalid-kind', ['unknown', TITLE, BODY], 1),
             ('missing-arg', default[:-1], 1), ('extra-arg', default + ['extra'], 1),
             ('invalid-child-kind', ['--deliver', 'active', 'unknown', TITLE, BODY], 1),
             ('bad-flag', ['--other', 'active', *default], 1)]
    cases += [(k, default, 0) for k in ('user-light', 'user-early', 'user-early-light', 'x11', 'mir')]
    cases += [(k, default, 1) for k in
              ('remote', 'inactive', 'greeter', 'tty', 'root', 'foreign', 'changed-id',
               'wrong-seat', 'missing', 'no-session', 'no-path', 'relative', 'link-dir',
               'link-file', 'regular-file', 'absent', 'switch', 'changed-runtime', 'changed-uid',
               'new-session', 'changed-spelling', 'login-error', 'notify-error', 'wrong-return', 'extra-return',
               'empty-return', 'login-timeout', 'notify-timeout')]
    timings = [[], []]
    with tempfile.TemporaryDirectory(prefix='', dir=os.getenv('EVIDENCE')) as tmp:
        base = Path(tmp).resolve()
        fixture = Fixture(base)
        with isolated_bus(base / 'login', LOGIN, fixture.handle) as system, \
                isolated_bus(fixture.runtime / 'bus', NOTIFY, fixture.handle):
            # A default session-bus lookup must fail, even in a successful case.
            fixture.env = dict(BASE_ENV, DBUS_SYSTEM_BUS_ADDRESS=system,
                               DBUS_SESSION_BUS_ADDRESS='unix:path=' + str(base / 'none'))
            for name, args, expected in cases:
                py, py_ms = fixture.run(oracle, name, args, expected)
                rs, rs_ms = fixture.run(native, name, args, expected)
                assert py == rs, (name, py, rs)
                if expected == 0:
                    timings[0].append(py_ms)
                    timings[1].append(rs_ms)
                print(f'PASS {name} calls={len(py)} exit={expected}')
    print(f'{len(cases)} differential cases, successful median wall ms '
          f'python={statistics.median(timings[0]):.2f} native={statistics.median(timings[1]):.2f}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary')
    parser.add_argument('--sysroot')
    options = parser.parse_args()
    compare(options.binary, options.sysroot)
