"""Use under dbus-run-session. All services are local fixture processes."""
import mmap
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from gi.repository import Gio, GLib

import deploy_plugin as d


def server(plugin):
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    group = Gio.SimpleActionGroup()
    for name, signature, enabled in [('dial', 's', True), ('dial-tel','(ss)', True),
                                    ('dial-sip', '(ss)', False)]:
        action = Gio.SimpleAction.new(name, GLib.VariantType.new(signature))
        action.set_enabled(enabled)
        group.add_action(action)
    bus.export_action_group('/org/gnome/Calls', group)
    loop = GLib.MainLoop()
    with plugin.open('rb') as fd:
        with mmap.mmap(fd.fileno(), 0, flags=mmap.MAP_PRIVATE, prot=mmap.PROT_READ | mmap.PROT_EXEC):
            print(bus.get_unique_name(), flush=True)
            loop.run()


def checks():
    address = os.environ.get('DBUS_SESSION_BUS_ADDRESS', '')
    assert address.startswith('unix:path=') and 'GNOME_CALLS_PRIVATE_BUS_TEST' in os.environ
    # Gio and busctl must both use this private address as their system bus.
    os.environ['DBUS_SYSTEM_BUS_ADDRESS'] = address
    session = Gio.bus_get_sync(Gio.BusType.SESSION)
    test_bus = Gio.bus_get_sync(Gio.BusType.SYSTEM)
    def bus_id(b):
        return b.call_sync(d.DBUS,'/org/freedesktop/DBus',d.DBUS,'GetId',None,None,
                           Gio.DBusCallFlags.NONE,2000,None).unpack()[0]
    assert bus_id(session) == bus_id(test_bus)
    assert d.command(['busctl','--system','call',d.DBUS,'/org/freedesktop/DBus',d.DBUS,'GetId']) == f's "{bus_id(test_bus)}"'
    test_bus.call_sync(d.DBUS,'/org/freedesktop/DBus',d.DBUS,'RequestName',
                       GLib.Variant('(su)',(d.MM,4)),None,Gio.DBusCallFlags.NONE,2000,None)
    with d.observe_origin() as witness:
        try:
            session.call_sync(d.MM, d.MODEMS + '/27', d.MM+'.Modem.Voice','CallWaitingQuery',
                              None,None,Gio.DBusCallFlags.NONE,500,None)
        except GLib.Error:
            pass  # The fixture has no modem, only the outbound signal shape matters.
        for _ in range(20):
            if witness(os.getpid()):
                break
            time.sleep(.05)
        else:
            raise AssertionError('missing origin evidence')
        assert not witness(os.getpid()+50000)
    with tempfile.TemporaryDirectory() as work:
        plugin = Path(work) / 'calls/plugins/provider/mm/libmm.so'
        plugin.parent.mkdir(parents=True)
        plugin.write_bytes(bytes(range(255)))
        child = subprocess.Popen([sys.executable,'-B',__file__,'serve',str(plugin)],
                                 stdout=subprocess.PIPE,text=True)
        try:
            unique = child.stdout.readline().strip()
            assert re.fullmatch(r':[0-9]+\.[0-9]+', unique)
            gui = d.GUI.__new__(d.GUI)
            gui.uid = os.getuid()
            gui.bus = lambda *args, **kw: d.command(['busctl','--address='+address,*args], **kw)
            identity = (child.pid,unique)
            gui.identity = lambda: identity
            gui.health(plugin,identity)
            replacement = plugin.with_name('new')
            replacement.write_bytes(plugin.read_bytes())
            replacement.replace(plugin)
            try:
                gui.health(plugin,identity)
            except RuntimeError as err:
                assert 'inode' in str(err)
            else:
                raise AssertionError('stale mapping admitted')
        finally:
            child.terminate()
            child.wait(timeout=5)
    print('private bus: authenticated MM origin query and GUI action/ELF mapping checks passed')


if __name__ == '__main__':
    if len(sys.argv)>1 and sys.argv[1]=='serve':
        server(Path(sys.argv[2]))
    else:
        checks()
