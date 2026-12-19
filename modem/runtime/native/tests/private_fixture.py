"""Short-lived D-Bus fixture. No session/system bus lookup or activation dirs."""
import contextlib
import os
from pathlib import Path
import select
import subprocess
import tempfile

import dbus
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib
from runner import command, executable

MM = "org.freedesktop.ModemManager1"
MROOT = "/org/freedesktop/ModemManager1"
OF = "org.ofono"
TEST = "org.a22x.Replay1"
CONTROL = "/org/a22x/Replay"
OM = "org.freedesktop.DBus.ObjectManager"
PROPS = "org.freedesktop.DBus.Properties"
INTROSPECT = "org.freedesktop.DBus.Introspectable"
VOICE = MM + ".Modem.Voice"
MSG = MM + ".Modem.Messaging"
CALL = MM + ".Call"
SMS = MM + ".Sms"
SIM = MM + ".Sim"
MODEM = MM + ".Modem"
REG = MODEM + ".Modem3gpp"
SIMPLE = MODEM + ".Simple"
HERE = Path(__file__).resolve().parents[1]
PROGRAM = executable("a22x-replay-bus")


def launch(command, env):
    proc = subprocess.Popen(command, env=env, stdout=subprocess.PIPE, text=True)
    try:
        if not select.select([proc.stdout], [], [], 10)[0]:
            raise TimeoutError(f"{command[0]} startup")
        ready = proc.stdout.readline().strip()
        if not ready:
            raise RuntimeError(f"{command[0]} did not start")
        return proc, ready
    except BaseException:
        stop(proc)
        raise


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=3)
    proc.stdout.close()


class Private:
    def __init__(self, path, program):
        self.socket = path / "bus"
        self.address = "unix:path=" + str(self.socket)
        self.environment = dict(os.environ, DBUS_SYSTEM_BUS_ADDRESS=self.address,
                                DBUS_SESSION_BUS_ADDRESS=self.address)
        self.command = command(program) + ["--private-socket", str(self.socket)]
        self.service = None
        self.signals = []

    def start(self):
        if self.service is not None:
            raise RuntimeError("already running")
        self.service, ready = launch(self.command, self.environment)
        if ready != "READY":
            raise RuntimeError("unexpected readiness response")

    def shutdown(self):
        if self.service is not None:
            stop(self.service)
            self.service = None

    def call(self, name, path, iface, method, signature="", *args):
        return self.bus.call_blocking(name, path, iface, method, signature, args, timeout=5)

    def test(self, method, signature="", *args):
        return self.call(TEST, CONTROL, TEST, method, signature, *args)

    def mm(self, path, iface, method, signature="", *args):
        return self.call(MM, path, iface, method, signature, *args)

    def of(self, path, iface, method, signature="", *args):
        return self.call(OF, path, OF+"."+iface, method, signature, *args)

    def line(self, slot, generation, state):
        return self.test("SetLine", "yts", slot, generation, state)

    def expect(self, slot, generation, action, result="ok"):
        return self.test("Expect", "ytss", slot, generation, action, result)

    def get(self, path, iface, prop):
        return self.mm(path, PROPS, "Get", "ss", iface, prop)

    def cli(self, *args):
        return subprocess.run(["mmcli","--test-session","--timeout=4",*args],
                              env=self.environment, check=True, stdout=subprocess.PIPE,
                              text=True, timeout=8).stdout

    def collect(self, _, message):
        if (message.get_type() == dbus.lowlevel.MESSAGE_TYPE_SIGNAL and
                message.get_interface() != "org.freedesktop.DBus"):
            self.signals.append((message.get_path(), message.get_interface(), message.get_member(),
                                 str(message.get_signature()), message.get_args_list()))

    def take(self):
        # Serialized round-trip is a barrier for previous signals from this server.
        self.test("Stats")
        loop = GLib.MainContext.default()
        while loop.pending():
            loop.iteration(False)
        signals, self.signals = self.signals, []
        return signals


@contextlib.contextmanager
def fixture(program=PROGRAM, *, start=True, activatable=None, systemd_activation=False):
    DBusGMainLoop(set_as_default=True)
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="a22x-v5-bus-") as directory:
        path = Path(directory)
        api = Private(path, program)
        services = path / "services"
        services.mkdir()
        if activatable is not None:
            if activatable not in (MM, OF, 'org.mobian_project.CallAudio'):
                raise ValueError("unexpected activation fixture")
            (services / (activatable + ".service")).write_text(
                "[D-BUS Service]\nName=" + activatable + "\nExec=/usr/bin/false\n" +
                ("SystemdService=dbus-" + activatable + ".service\n" if systemd_activation else ""))
        config = path / "bus.conf"
        config.write_text(f"""<busconfig>
          <type>session</type><servicedir>{services}</servicedir><listen>{api.address}</listen><auth>EXTERNAL</auth>
          <policy context="default">
            <allow send_destination="*" eavesdrop="false"/>
            <allow receive_sender="*"/>
            <allow own="*"/>
          </policy>
        </busconfig>""")
        activation = ["--systemd-activation"] if systemd_activation else []
        daemon, address = launch(["dbus-daemon",*activation,"--nofork","--print-address=1",
                                  "--config-file="+str(config)],api.environment)
        try:
            if address.split(",")[0] != api.address:
                raise RuntimeError("private bus address mismatch")
            api.bus = dbus.bus.BusConnection(api.address)
            try:
                api.bus.add_message_filter(api.collect)
                api.bus.add_match_string("type='signal'")
                if start:
                    api.start()
                yield api
            finally:
                api.shutdown()
                api.bus.close()
        finally:
            stop(daemon)


if __name__ == "__main__":
    with fixture() as f:
        f.line(1,8,"home")
        f.line(2,14,"roaming")
        print(f.cli("-L"))
        print([str(path) for path,_ in f.of("/", "Manager", "GetModems")])
        print([(i, s, t) for _,i,s,t,_ in f.take()])
