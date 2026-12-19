"""Both MM Simple handlers over a private bus and the real libmm-glib status decoder."""
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import types
import unittest

import gi
from gi.repository import Gio, GLib

NAME = 'org.freedesktop.ModemManager1'
SIMPLE = NAME + '.Modem.Simple'
PATHS = ['/org/freedesktop/ModemManager1/Modem/%d' % i for i in range(2)]
LIB = Path(__file__).resolve().parents[1] / 'root-usr/lib/a22x/lib'
V = GLib.Variant


def implementation():
    folder = LIB / 'a22x-d17-auto-v1'
    sys.path[:0] = [str(LIB / 'a22x-modem'), str(folder / 'lib')]
    spec = importlib.util.spec_from_file_location('d18_simple', folder / 'a22x-modemd.py')
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def fixture(m, state, reg):
    modem = m.modem_props()
    modem.update(State=V('i', state), AccessTechnologies=V('u', 16384),
                 CurrentBands=V('au', [31]), SignalQuality=V('(ub)', (73, True)))
    return {m.MM_MODEM: modem, m.MM_3GPP: {
        'RegistrationState': V('u', reg), 'OperatorCode': V('s', '0010%d' % reg),
        'OperatorName': V('s', 'Example %d' % reg)}}


def server(address):
    if not address.startswith('unix:'):
        raise ValueError('bad private address')
    m = implementation()
    bus = connect(address)
    d = m.Modemd.__new__(m.Modemd)
    d.persim = None
    d.mms = types.SimpleNamespace(reserved=lambda *args: False)
    m.PROPS[m.MODEM] = fixture(m, 8, 1)
    d.sim2 = types.SimpleNamespace(objects={m.MODEM2: fixture(m, 11, 5)})
    d.data2 = m.Sim2Data.__new__(m.Sim2Data)
    d.data2.owner = d
    for path, handler in [(m.MODEM, d.call), (m.MODEM2, d.data2.call)]:
        bus.register_object(path, m.info(SIMPLE, m.XML[SIMPLE]), handler, None, None)
    code, = bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
                          'RequestName', V('(su)', (NAME, 4)), None, Gio.DBusCallFlags.NONE, 1500, None).unpack()
    if code != 1:
        raise RuntimeError('private name unavailable')
    loop = GLib.MainLoop()
    GLib.timeout_add_seconds(12, loop.quit)
    print('ready', flush=True)
    loop.run()


def connect(address):
    return Gio.DBusConnection.new_for_address_sync(address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
                                                   Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)


class Status(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        def start(args):
            proc = subprocess.Popen(args, stdout=subprocess.PIPE, text=True)
            cls.addClassCleanup(proc.stdout.close)
            cls.addClassCleanup(proc.wait, timeout=4)
            cls.addClassCleanup(proc.terminate)
            return proc.stdout.readline().strip()

        addr = start(['dbus-daemon','--session','--nofork','--print-address=1'])
        if not addr.startswith('unix:') or start([sys.executable,'-IB',__file__,'--serve',addr]) != 'ready':
            raise RuntimeError('private fixture unavailable')
        cls.bus = connect(addr)
        cls.addClassCleanup(cls.bus.close_sync, None)

    def test_wire_types(self):
        for i,path in enumerate(PATHS):
            with self.subTest(line=i+1):
                data = self.bus.call_sync(NAME,path,SIMPLE,'GetStatus',None,None,
                                          Gio.DBusCallFlags.NO_AUTO_START,2500,None).get_child_value(0)
                for k, kind in [('state','u'),('signal-quality','(ub)'),('access-technologies','u'),
                                ('current-bands','au'),('m3gpp-registration-state','u'),
                                ('m3gpp-operator-code','s'),('m3gpp-operator-name','s')]:
                    self.assertEqual(data.lookup_value(k,None).get_type_string(),kind,k)

    def test_libmm_glib(self):
        try:
            gi.require_version('ModemManager', '1.0')
            from gi.repository import ModemManager as MM
        except (ValueError, ImportError):
            self.skipTest('libmm-glib introspection unavailable')
        for i,path in enumerate(PATHS):
            with self.subTest(line=i+1):
                proxy = MM.ModemSimple(g_connection=self.bus, g_name=NAME, g_object_path=path,
                                       g_interface_name=SIMPLE, g_flags=Gio.DBusProxyFlags.DO_NOT_AUTO_START)
                proxy.init(None)
                proxy.set_default_timeout(2500)
                status = proxy.get_status_sync(None)
                self.assertEqual(int(status.get_state()),(8,11)[i])
                self.assertEqual(int(status.get_3gpp_registration_state()),(1,5)[i])
                self.assertEqual(status.get_signal_quality(),(73,True))
                self.assertEqual(int(status.get_access_technologies()),16384)
                self.assertEqual(status.get_3gpp_operator_code(),('00101','00105')[i])
                self.assertEqual(status.get_3gpp_operator_name(),('Example 1','Example 5')[i])

    def test_absence_and_search_do_not_leak_old_network(self):
        m = implementation()
        for state in (0,2,3,6,7):
            x = fixture(m,state,5)
            data = m.simple_status(x).unpack()[0]
            self.assertEqual(data, {'state': state})
            self.assertEqual(x[m.MM_MODEM]['State'].get_type_string(),'i')

    def test_missing_optional_values(self):
        m = implementation()
        x = fixture(m,8,1)
        x[m.MM_3GPP].update(OperatorCode=V('s',''), OperatorName=V('s',''))
        x[m.MM_MODEM].update(CurrentBands=V('au',[]))
        data = m.simple_status(x).unpack()[0]
        self.assertEqual(set(data), {'state','m3gpp-registration-state','access-technologies','signal-quality'})


if __name__ == '__main__':
    if len(sys.argv)==3 and sys.argv[1]=='--serve':
        server(sys.argv[2])
    else:
        unittest.main(verbosity=2)
