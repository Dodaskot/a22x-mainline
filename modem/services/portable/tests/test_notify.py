"""Model logind and the desktop. No real D-Bus service or child process is used."""
from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path
import stat
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


class Variant:
    def __init__(self, _signature, value):
        self.value = value

    def unpack(self):
        return self.value


class Notification(unittest.TestCase):
    def setUp(self):
        self.uid = 42
        self.runtime = '/synthetic'
        self.session = 'active'
        self.fields = dict(Id=self.session, Seat=('seat0', '/seat'), Active=True, Remote=False,
                           Class='user', Type='wayland', User=(self.uid, '/account'))
        self.desktop = Mock()
        self.connect = Mock(return_value=self.desktop)
        gio = SimpleNamespace(DBusCallFlags=SimpleNamespace(NO_AUTO_START=1, NONE=0),
                              DBusConnectionFlags=SimpleNamespace(AUTHENTICATION_CLIENT=1, MESSAGE_BUS_CONNECTION=2),
                              DBusConnection=SimpleNamespace(new_for_address_sync=self.connect),
                              dbus_address_escape_value=lambda s: s)
        glib = SimpleNamespace(Variant=Variant, VariantType=SimpleNamespace(new=str), Error=RuntimeError)
        repo = SimpleNamespace(Gio=gio, GLib=glib)
        self.login = Mock()
        self.login.call_sync.side_effect = self.answer
        helper = Path(__file__).resolve().parents[2] / 'modem-userspace/root-usr/lib/a22x/lib/a22x-modem/a22x-notify.py'
        spec = spec_from_file_location('desktop', helper)
        self.helper = module_from_spec(spec)
        with patch.dict(sys.modules, {'gi': SimpleNamespace(repository=repo), 'gi.repository': repo}):
            spec.loader.exec_module(self.helper)
        self.euid = Mock(return_value=self.uid)
        self.helper.os = SimpleNamespace(geteuid=self.euid, path=self.helper.os.path, defpath='')
        self.helper.pwd = SimpleNamespace(getpwuid=Mock(return_value=SimpleNamespace(pw_gid=7)))
        self.run = Mock(return_value=SimpleNamespace(returncode=0))
        self.helper.subprocess = SimpleNamespace(run=self.run)
        self.directory = SimpleNamespace(st_mode=stat.S_IFDIR, st_uid=self.uid)
        self.endpoint = SimpleNamespace(st_mode=stat.S_IFSOCK, st_uid=self.uid)
        self.enterContext(patch.object(Path, 'lstat', lambda path: self.virtual_stat(path)))

    def virtual_stat(self, path):
        return self.endpoint if path.name == 'bus' else self.directory

    def answer(self, _service, path, _interface, method, parameters, *_rest):
        if method == 'GetSeat':
            result = '/seat'
        elif method == 'GetAll':
            result = dict(self.fields)
        elif parameters.value[1] == 'RuntimePath':
            result = self.runtime
        else:
            result = (self.session, '/session')
        return Variant(None, (result,))

    def send(self):
        return self.helper.send(self.login, 'cell-broadcast', 'title', 'body')

    def test_local_target(self):
        self.assertEqual(self.helper.active_target(self.login), (self.session, self.uid, self.runtime))

    def test_remote_inactive_and_non_graphical(self):
        for field, value in (('Remote', True), ('Active', False), ('Class', 'greeter'),
                             ('Type', 'tty'), ('User', (0, '/account')), ('Id', 'changed'),
                             ('Seat', ('different', '/seat'))):
            with patch.dict(self.fields, {field: value}):
                self.assertFalse(self.send())
        self.run.assert_not_called()
        self.connect.assert_not_called()

    def test_missing_session(self):
        self.session = ''
        self.assertFalse(self.send())

    def test_non_absolute_runtime_refused(self):
        self.runtime = 'relative'
        self.assertFalse(self.send())

    def test_foreign_desktop_refused(self):
        self.euid.return_value = self.uid + 1
        self.assertFalse(self.send())
        self.run.assert_not_called()
        self.connect.assert_not_called()

    def test_runtime_or_bus_wrong_owner(self):
        for node in (self.directory, self.endpoint):
            with patch.object(node, 'st_uid', self.uid + 1):
                self.assertFalse(self.send())
        self.connect.assert_not_called()

    def test_file_or_link_instead_of_socket(self):
        for kind in (stat.S_IFREG, stat.S_IFLNK):
            with patch.object(self.endpoint, 'st_mode', kind):
                self.assertFalse(self.send())
        self.connect.assert_not_called()

    def test_desktop_session_changed_before_delivery(self):
        self.connect.side_effect = lambda *a: (self.fields.update(Active=False), self.desktop)[1]
        self.assertFalse(self.send())
        self.desktop.call_sync.assert_not_called()
        self.desktop.close_sync.assert_called_once()

    def test_notification_style(self):
        self.assertTrue(self.send())
        call = self.desktop.call_sync.call_args.args
        self.assertEqual(call[3], 'Notify')
        self.assertEqual(call[4].value[3:5], ('title', 'body'))
        self.assertEqual(call[4].value[6]['urgency'].unpack(), 2)
        self.assertEqual(call[4].value[-1], 0)
        self.desktop.close_sync.assert_called_once()
        self.run.assert_not_called()

    def test_modelled_child_environment(self):
        self.euid.return_value = 0
        self.assertTrue(self.send())
        self.connect.assert_not_called()
        args, kwargs = self.run.call_args
        self.assertEqual(args[0][1:5], ['-I', '-', '--deliver', self.session])
        self.assertEqual(set(kwargs['env']), {'PATH'})
        self.assertEqual(kwargs['user'], self.uid)
        self.assertEqual(kwargs['group'], 7)
        self.assertTrue(kwargs['close_fds'])
        self.assertFalse(kwargs['extra_groups'])

    def test_logind_error(self):
        self.login.call_sync.side_effect = RuntimeError
        self.assertFalse(self.send())
        self.connect.assert_not_called()

    def test_desktop_error(self):
        self.desktop.call_sync.side_effect = RuntimeError
        self.assertFalse(self.send())
        self.desktop.close_sync.assert_called_once()


if __name__ == '__main__':
    unittest.main()
