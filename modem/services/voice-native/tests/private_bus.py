#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Run the test-only bus clients against a fresh synthetic login, MM and sensor.

The executable must be the test harness emitted by cargo test --no-run.
There are no activation directories or connections to existing buses.
"""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

MM = "org.freedesktop.ModemManager1"
MROOT = "/org/freedesktop/ModemManager1"
VOICE = MM + ".Modem.Voice"
CALL = MM + ".Call"
AUTHORITY = "org.a22x.ModemAuthority1"
FIRST = (1 << 32) + 1
CROOT = f"{MROOT}/Call/{FIRST}"
SECOND = f"{MROOT}/Call/{FIRST + 1}"
AUDIO = "org.a22x.CallAudio"
LOGIN = "org.freedesktop.login1"
LROOT = "/org/freedesktop/login1"
SESSION = LROOT + "/session/fixture"
SEAT = LROOT + "/seat/seat0"
USER = LROOT + "/user/_fixture"
SENSOR = "net.hadess.SensorProxy"
SROOT = "/net/hadess/SensorProxy"
PROPS = "org.freedesktop.DBus.Properties"
FIXTURE = "org.example.VoiceFixture1"
method = dbus.service.method
signal = dbus.service.signal


class State:
    def __init__(self, path):
        self.path = path
        self.mode = "home"
        self.checks = 0
        self.claimed = []


class Props(dbus.service.Object):
    def __init__(self, bus, path, state):
        self.path = path
        self.state = state
        super().__init__(bus, path)

    @signal(PROPS, signature="sa{sv}as")
    def PropertiesChanged(self, iface, changed, lost):
        pass


class Login(Props):
    @method(LOGIN + ".Manager", in_signature="s", out_signature="o")
    def GetSeat(self, seat):
        assert seat == "seat0"
        return dbus.ObjectPath(SEAT)

    @method(PROPS, in_signature="ss", out_signature="v")
    def Get(self, iface, key):
        st = self.state
        if key == "ActiveSession" and iface == LOGIN + ".Seat":
            st.checks += 1
            name = "replaced" if st.mode == "race" and st.checks > 1 else "fixture"
            return dbus.Struct((name, dbus.ObjectPath(SESSION)), signature="so")
        assert key == "RuntimePath" and iface == LOGIN + ".User"
        return str({"symlink": st.path / "link", "unknown-runtime": st.path / "missing"}
                   .get(st.mode, st.path))

    @method(PROPS, in_signature="s", out_signature="a{sv}")
    def GetAll(self, iface):
        assert self.path == SESSION and iface == LOGIN + ".Session"
        mode = self.state.mode
        uid = 0 if mode == "root" else os.geteuid()
        who = dbus.Struct((dbus.UInt32(uid), dbus.ObjectPath(USER)), signature="uo")
        return {"Id": "fixture",
                "Class": "greeter" if mode == "greeter" else "user",
                "Type": "tty" if mode == "tty" else "wayland",
                "Seat": dbus.Struct(("seat1" if mode == "seat" else "seat0", dbus.ObjectPath(SEAT)), signature="so"),
                "Active": dbus.Boolean(mode != "inactive"),
                "Remote": dbus.Boolean(mode == "remote"),
                "User": "bad" if mode == "invalid-user-type" else who}


class Modem(Props):
    @signal(CALL, signature="iiu")
    def StateChanged(self, old, current, reason):
        pass

    # mode: (state of the second call, its SIM)
    TWO = {"simultaneous": (4, 1), "waiting": (3, 1), "other-sim-waiting": (3, 2), "old-call": (7, 2)}

    @signal(AUTHORITY, signature="")
    def Changed(self):
        pass

    @method(AUTHORITY, in_signature="", out_signature="ua{o(outu)}a{o(utb)}")
    def GetSnapshot(self):
        mode = self.state.mode
        flags = 0x47 | (32 if mode == "sms-uncertain" else 0)
        lines = {dbus.ObjectPath(f"{MROOT}/Modem/{i}"): dbus.Struct(
            (dbus.ObjectPath(f"{MROOT}/SIM/{i}"), dbus.UInt32(i + 1), dbus.UInt64(7 + i), dbus.UInt32(flags)),
            signature="outu") for i in range(2)}
        row = lambda sim, pending=False: dbus.Struct(
            (dbus.UInt32(sim), dbus.UInt64(6 + sim), dbus.Boolean(pending)), signature="utb")
        calls = dbus.Dictionary(signature="o(utb)")
        if mode != "empty":
            calls[dbus.ObjectPath(CROOT)] = row(2 if mode == "second-sim" else 1, mode == "pending")
        if mode in self.TWO:
            calls[dbus.ObjectPath(SECOND)] = row(self.TWO[mode][1])
        return dbus.UInt32(2 if mode == "malformed-snapshot" else 1), lines, calls

    @method(PROPS, in_signature="ss", out_signature="v")
    def Get(self, iface, key):
        mode = self.state.mode
        if iface == VOICE and key == "Calls":
            sim = int(self.path[-1]) + 1
            paths = [CROOT] if sim == (2 if mode == "second-sim" else 1) and mode not in ["empty", "roster"] else []
            if mode in self.TWO and self.TWO[mode][1] == sim:
                paths.append(SECOND)
            return dbus.Array([dbus.ObjectPath(path) for path in paths], signature="o")
        if iface == CALL and key == "State":
            if self.path == SECOND:
                return dbus.Int32(self.TWO[mode][0])
            assert self.path == CROOT
            if mode == "malformed-state":
                return dbus.UInt32(4)
            return dbus.Int32({"inactive-call": 7, "ringing": 3, "dialing": 1, "held": 5}.get(mode, 4))
        assert iface == AUDIO and self.path == MROOT
        if key == "Speaker" and mode == "malformed-speaker":
            return dbus.Int32(0)
        return dbus.Boolean(mode == {"Speaker": "speaker", "BluetoothRequested": "requested",
                                    "BluetoothActive": "bluetooth", "BluetoothBlocked": "blocked"}[key])


class Sensor(Props):
    @method(SENSOR, in_signature="", out_signature="", sender_keyword="sender")
    def ClaimProximity(self, sender):
        assert not self.state.claimed
        self.state.claimed.append(sender)

    @method(SENSOR, in_signature="", out_signature="", sender_keyword="sender")
    def ReleaseProximity(self, sender):
        assert self.state.claimed == [sender]
        self.state.claimed.append(sender)

    @method(PROPS, in_signature="ss", out_signature="v", sender_keyword="sender")
    def Get(self, iface, key, sender):
        assert self.state.claimed == [sender] and iface == SENSOR
        if key == "HasProximity":
            return dbus.Boolean(self.state.mode != "no-sensor")
        assert key == "ProximityNear"
        if self.state.mode == "stale-near":
            self.PropertiesChanged(SENSOR, {"ProximityNear": dbus.Boolean(False)}, [])
            self.connection.flush()
        return dbus.Boolean(self.state.mode != "far")


class Control(Props):
    @method(FIXTURE, in_signature="s", out_signature="")
    def Scenario(self, name):
        st = self.state
        st.mode = str(name)
        st.checks = 0
        if name == "unrelated":
            st.mm.PropertiesChanged(AUDIO, {"Mute": dbus.Boolean(True)}, [])
        if name == "invalidate":
            st.mm.PropertiesChanged(AUDIO, {}, ["Speaker"])
        if name == "emit-speaker":
            st.mm.PropertiesChanged(AUDIO, {"Speaker": dbus.Boolean(True)}, [])
        if name == "emit-far":
            st.sensor.PropertiesChanged(SENSOR, {"ProximityNear": dbus.Boolean(False)}, [])
            st.sensor.connection.flush()
        if name == "emit-changed":
            st.mm.Changed()
        if name == "emit-other-sim":
            st.other.PropertiesChanged(VOICE, {"Calls": dbus.Array([], signature="o")}, [])
        if name == "covered-device":
            st.sensor.PropertiesChanged(SENSOR, {"HasProximity": dbus.Boolean(True),
                                                 "ProximityNear": dbus.Boolean(True)}, [])
            st.sensor.connection.flush()
        if name == "emit-state":
            st.call.StateChanged(4, 7, 6)
        if name == "replace-sensor":
            st.sensor.connection.release_name(SENSOR)
            assert self.connection.request_name(SENSOR) == 1


@contextmanager
def daemon(root):
    address = f"unix:path={root}/bus"
    config = root / "config"
    config.write_text(f"""<busconfig>
      <type>session</type><listen>{address}</listen><auth>EXTERNAL</auth>
      <policy context="default">
        <allow user="{os.getuid()}"/><allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/>
      </policy>
    </busconfig>""")
    with subprocess.Popen(["dbus-daemon", "--nofork", "--print-address=1", "--config-file", str(config)],
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True,
                          env={"PATH": "/usr/bin:/bin", "HOME": str(root)}) as bus:
        try:
            if bus.stdout.readline().strip().split(",")[0] != address:
                raise RuntimeError("private bus startup")
            yield address
        finally:
            bus.terminate()
            bus.wait(timeout=3)


def exercise(root, address, command):
    primary = dbus.bus.BusConnection(address)
    aux = dbus.bus.BusConnection(address)
    try:
        for name in [LOGIN, MM, FIXTURE]:
            assert primary.request_name(name) == 1
        assert aux.request_name(SENSOR) == 1
        st = State(root)
        st.login = [Login(primary, name, st) for name in [LROOT, SEAT, SESSION, USER]]
        st.modem = Modem(primary, MROOT + "/Modem/0", st)
        st.other = Modem(primary, MROOT + "/Modem/1", st)
        st.second = Modem(primary, SECOND, st)
        st.mm = Modem(primary, MROOT, st)
        st.call = Modem(primary, CROOT, st)
        st.sensor = Sensor(aux, SROOT, st)
        st.control = Control(primary, "/control", st)
        env = {"HOME": str(root), "PATH": "/usr/bin:/bin", "LANG": "C",
               "DBUS_SYSTEM_BUS_ADDRESS": address, "DBUS_SESSION_BUS_ADDRESS": address,
               "A22X_VOICE_TEST_DIR": str(root), "A22X_VOICE_FIXTURE_PID": str(os.getpid())}
        # The shell stands for the voice process between service and worker.
        shell = ["/usr/bin/bash", "-c", '"$@"; exit $?', "voice"]
        with subprocess.Popen(shell + command + ["--ignored", "--test-threads=1", "private_"],
                              env=env, stdin=subprocess.DEVNULL) as child:
            try:
                context = GLib.MainContext.default()
                until = time.monotonic() + 30
                while child.poll() is None:
                    if time.monotonic() >= until:
                        raise TimeoutError("private client timeout")
                    if not context.iteration(False):
                        time.sleep(0.001)
                if child.returncode != 0:
                    raise RuntimeError("private client failed")
                assert len(st.claimed) == 2 and st.claimed[0] == st.claimed[1]
                print("PASS one private proximity claim and release from the same unique owner")
            finally:
                if child.poll() is None:
                    child.kill()
    finally:
        aux.close()
        primary.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("artifacts", type=Path, help="cargo test --no-run --message-format json output")
    parser.add_argument("--arm64-sysroot", type=Path)
    args = parser.parse_args()
    if not os.geteuid():
        raise SystemExit("fixture requires an unprivileged user")
    records = map(json.loads, args.artifacts.read_text().splitlines())
    binary, = [entry["executable"] for entry in records
               if entry.get("executable") and entry["profile"]["test"] and entry["target"]["name"] == "a22x-voice"]
    cmd = ["qemu-aarch64", "-L", str(args.arm64_sysroot.resolve(strict=True))] if args.arm64_sysroot else []
    DBusGMainLoop(set_as_default=True)
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="voice-bus-") as directory:
        path = Path(directory)
        (path / "link").symlink_to(path)
        # This process has no desktop or modem access. Only the test
        # harness executes it with two anonymous pipes and an empty env.
        worker = path / "fixture-graph"
        worker.write_text("""#!/usr/bin/bash
set -eu
printf L
while IFS= read -rn1 command; do
    case "$command" in
      o) printf P ;;
      u) printf U ;;
      m) printf M ;;
      q) exit 0 ;;
      x) printf XX ;;
      *) exit 21 ;;
    esac
done
exit 22
""")
        worker.chmod(0o700)
        with socket.socket(socket.AF_UNIX) as endpoint, daemon(path) as addr:
            endpoint.bind(str(path / "pipewire-0"))
            exercise(path, addr, cmd + [binary])
