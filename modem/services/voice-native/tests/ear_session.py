#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Whole calls with the real ELF: voice process, sensor worker and panel writer.

Everything outside the ELF is synthetic and private: a tmpfs /sys and /run, a
system bus of its own, a service process that starts the voice process as its
child, and a sensor process that, like iio-sensor-proxy, sends its signals only
to clients with a claim. inotify, pipes, signals and process ends are real.
There is no fallback without bubblewrap. Usage: ear_session.py ELF [--before]
"""
import os
from pathlib import Path
import signal
import struct
import subprocess
import sys
import tempfile
import time

ROOT = Path("/sys/kernel/debug/a22x_sms")
LIGHT = Path("/sys/class/backlight/14013000.dsi-ml.0")
DRM = Path("/sys/class/drm/card1-DSI-1")
PANEL = Path("/sys/firmware/devicetree/base/display-ml/dsi-ml@14013000/panel@0/compatible")
CTL = Path("/run/a22x-voice-ctl")
JACK = Path("/run/jack")
KEY = Path("/dev/input/event0")
SOCKET = "/run/dbus/system_bus_socket"
CONF = f"""<busconfig><type>system</type><listen>unix:path={SOCKET}</listen><auth>EXTERNAL</auth>
<policy context="default"><allow user="*"/><allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/></policy>
</busconfig>"""
FAKE = """#!/usr/bin/bash
case "${0##*/}" in
  amixer) if [[ "$3" = cget ]]; then echo "  : values=$(</run/jack)"; fi ;;
  *) exec /usr/bin/sleep 600 ;;
esac
"""
MM = "org.freedesktop.ModemManager1"
MROOT = "/org/freedesktop/ModemManager1"
FIRST = (1 << 32) + 1


def loop(handle):
    """Commands from stdin inside the GLib loop, each answered with one line."""
    from gi.repository import GLib
    main = GLib.MainLoop()

    def ready(fd, _):
        line = sys.stdin.readline()
        if not line:
            main.quit()
            return False
        print(handle(*line.split()) or "ok", flush=True)
        return True
    GLib.io_add_watch(sys.stdin, GLib.IO_IN | GLib.IO_HUP, ready)
    print("ready", flush=True)
    main.run()


def service():
    import dbus
    import dbus.service
    from dbus.mainloop.glib import DBusGMainLoop
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SystemBus()
    calls = {}  # id: [state, sim]
    audio = dict.fromkeys(["Speaker", "BluetoothRequested", "BluetoothActive", "BluetoothBlocked"], False)
    props = "org.freedesktop.DBus.Properties"

    class Node(dbus.service.Object):
        def __init__(self, path):
            self.path = path
            super().__init__(bus, path)

        @dbus.service.signal(props, signature="sa{sv}as")
        def PropertiesChanged(self, iface, changed, lost):
            pass

        @dbus.service.signal(MM + ".Call", signature="iiu")
        def StateChanged(self, old, new, reason):
            pass

        @dbus.service.method(props, in_signature="ss", out_signature="v")
        def Get(self, iface, key):
            if key == "Calls":
                return listed(int(self.path[-1]) + 1)
            if key == "State":
                return dbus.Int32(calls[int(self.path.rsplit("/", 1)[1])][0])
            return dbus.Boolean(audio[key])

        @dbus.service.method("org.a22x.ModemAuthority1", out_signature="ua{o(outu)}a{o(utb)}")
        def GetSnapshot(self):
            lines = {dbus.ObjectPath(f"{MROOT}/Modem/{i}"): dbus.Struct(
                (dbus.ObjectPath(f"{MROOT}/SIM/{i}"), dbus.UInt32(i + 1), dbus.UInt64(3 + i), dbus.UInt32(0x47)),
                signature="outu") for i in range(2)}
            rows = dbus.Dictionary({dbus.ObjectPath(f"{MROOT}/Call/{n}"): dbus.Struct(
                (dbus.UInt32(sim), dbus.UInt64(2 + sim), dbus.Boolean(False)), signature="utb")
                for n, (_, sim) in calls.items()}, signature="o(utb)")
            return dbus.UInt32(1), lines, rows

    def listed(sim):
        return dbus.Array([dbus.ObjectPath(f"{MROOT}/Call/{n}") for n, (_, s) in calls.items() if s == sim],
                          signature="o")
    root = Node(MROOT)
    modems = [Node(f"{MROOT}/Modem/{i}") for i in range(2)]
    nodes = {}
    children = []

    def handle(verb, *args):
        if verb == "call":
            n, state, sim = FIRST + int(args[0]), int(args[1]), int(args[2])
            old = calls.get(n)
            calls[n] = [state, sim]
            if old:
                nodes[n].StateChanged(old[0], state, 0)
            else:
                nodes[n] = Node(f"{MROOT}/Call/{n}")
                modems[sim - 1].PropertiesChanged(MM + ".Modem.Voice", {"Calls": listed(sim)}, [])
        elif verb == "delete":
            n = FIRST + int(args[0])
            _, sim = calls.pop(n)
            nodes.pop(n).remove_from_connection()
            modems[sim - 1].PropertiesChanged(MM + ".Modem.Voice", {"Calls": listed(sim)}, [])
        elif verb == "audio":
            audio[args[0]] = args[1] == "1"
            root.PropertiesChanged("org.a22x.CallAudio", {args[0]: dbus.Boolean(audio[args[0]])}, [])
        elif verb == "start":
            children.append(subprocess.Popen(["/a22x-voice", "run", "earpiece"], stdin=subprocess.DEVNULL,
                                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
            return str(children[-1].pid)
        elif verb == "reap":
            return str(children.pop().wait(timeout=8))
    assert bus.request_name(MM) == 1
    loop(handle)


def sensor():
    import dbus
    import dbus.service
    from dbus.mainloop.glib import DBusGMainLoop
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SystemBus()
    name = "net.hadess.SensorProxy"
    state = {"near": False}
    claims = set()

    class Proxy(dbus.service.Object):
        @dbus.service.method(name, sender_keyword="sender")
        def ClaimProximity(self, sender):
            claims.add(sender)

        @dbus.service.method(name, sender_keyword="sender")
        def ReleaseProximity(self, sender):
            claims.discard(sender)

        @dbus.service.method("org.freedesktop.DBus.Properties", in_signature="ss", out_signature="v")
        def Get(self, iface, key):
            return dbus.Boolean(True if key == "HasProximity" else state["near"])
    proxy = Proxy(bus, "/net/hadess/SensorProxy")

    def handle(verb, *args):
        if verb == "claims":
            return str(len(claims))
        state["near"] = verb == "near"
        for peer in claims:
            msg = dbus.lowlevel.SignalMessage("/net/hadess/SensorProxy", "org.freedesktop.DBus.Properties",
                                              "PropertiesChanged")
            msg.set_destination(peer)
            msg.append(name, {"ProximityNear": dbus.Boolean(state["near"])}, [], signature="sa{sv}as")
            bus.send_message(msg)
    assert bus.request_name(name) == 1
    assert proxy
    loop(handle)


class Peer:
    def __init__(self, role):
        self.proc = subprocess.Popen(["/usr/bin/python3", "-IB", "/driver.py", role], text=True, bufsize=1,
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        assert self.proc.stdout.readline() == "ready\n", role

    def __call__(self, *words):
        self.proc.stdin.write(" ".join(map(str, words)) + "\n")
        answer = self.proc.stdout.readline().strip()
        assert answer, words
        return answer


def power():
    return (LIGHT / "bl_power").read_text().strip()


def wait(value, limit, label):
    start = time.monotonic()
    while power() != value:
        if time.monotonic() - start > limit:
            raise SystemExit(f"FAIL {label}: bl_power {power()}, expected {value} in {limit} s")
        time.sleep(0.005)
    return time.monotonic() - start


def stays(value, seconds, label):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if power() != value:
            raise SystemExit(f"FAIL {label}: bl_power became {power()}")
        time.sleep(0.005)


def workers():
    found = {}
    for path in Path("/proc").glob("[0-9]*"):
        try:
            args = (path / "cmdline").read_bytes().split(b"\0")
            alive = "\nState:\tZ" not in (path / "status").read_text()
        except (FileNotFoundError, ProcessLookupError):
            continue
        if args[0].endswith(b"a22x-voice") and alive:
            key = {b"--earpiece-signal": "sensor", b"--earpiece-panel": "panel"}.get(args[1], "voice")
            found[key] = int(path.name)
    return found


class Call:
    """One voice session, ready when the audio path has granted its lease."""
    def __init__(self, near=False, state=4, watched=True):
        assert not workers()
        JACK.write_text("off")
        CTL.unlink(missing_ok=True)
        self.mm, self.sensor = Peer("service"), Peer("sensor")
        self.sensor("near" if near else "far")
        self.mm("call", 0, state, 1)
        self.pid = int(self.mm("start"))
        end = time.monotonic() + 6
        while (ROOT / "aud-route").read_text() != "1" or \
                (watched and self.sensor("claims") == "0"):
            assert time.monotonic() < end, "session start"
            time.sleep(0.01)
        time.sleep(0.9)

    def ear(self, label):
        self.sensor("near")
        return wait("4", 1.5, label)

    def close(self, label, end=True):
        if end:
            self.mm("call", 0, 7, 1)
            os.kill(self.pid, signal.SIGTERM)
        wait("0", 1.0, label + ", end of call")
        limit = time.monotonic() + 6
        while workers():
            assert time.monotonic() < limit, f"{label}: left {workers()}"
            time.sleep(0.02)
            if self.mm.proc.poll() is None and "voice" not in workers():
                break
        for peer in [self.mm, self.sensor]:
            peer.proc.kill()
            peer.proc.wait()
        while workers():
            assert time.monotonic() < limit, f"{label}: left {workers()}"
            time.sleep(0.02)
        stays("0", 0.3, label + ", after the call")
        assert (LIGHT / "brightness").read_text() == "37\n" and (DRM / "dpms").read_text() == "On\n"


def before():
    call = Call(watched=False)
    left = workers()
    call.sensor("far")
    call.sensor("near")
    stays("0", 4, "old build")
    print(f"BEFORE accepted call at the ear for 4 s: bl_power 0, processes {sorted(left)}")
    call.close("old build")


def session():
    call = Call()
    dark = call.ear("ear")
    stays("4", 7, "longer than one lease")
    call.sensor("far")
    lit = wait("0", 1, "far")
    print(f"PASS ear and away: dark after {dark * 1000:.0f} ms, light after {lit * 1000:.0f} ms, dark for over 7 s")
    times = []
    for _ in range(6):
        times.append(call.ear("again") * 1000)
        time.sleep(0.31)
        call.sensor("far")
        wait("0", 1, "away again")
        time.sleep(0.23)
    print("MEASURE dark after ms", *(round(t) for t in times))
    call.ear("second approach")
    call.close("near at the end")
    print("PASS call ended at the ear: light back, no process left")

    call = Call(near=True)
    stays("0", 4, "covered from the start")
    call.sensor("far")
    call.ear("uncovered")
    call.close("covered sensor")
    print("PASS sensor near from the start: lit until far was seen once")

    for state, name in [(3, "ringing"), (1, "dialling")]:
        call = Call(state=state)
        call.sensor("near")
        stays("0", 2.5, name)
        call.mm("call", 0, 4, 1)
        wait("4", 1.5, "accepted")
        call.mm("call", 0, 5, 1)
        wait("0", 1, "held")
        call.close(name)
        print(f"PASS {name}: lit, dark when accepted at the ear, lit when held")

    call = Call()
    call.ear("first call")
    call.mm("call", 1, 3, 2)
    wait("0", 1, "second call rings")
    stays("0", 2, "second call rings")
    call.mm("call", 1, 7, 2)
    wait("4", 2.5, "second call ended, still listed")
    call.mm("delete", 1)
    wait("4", 2.5, "second call deleted")
    call.close("second call")
    print("PASS second call on the other SIM: light while it rings, dark after it ended")

    call = Call()
    call.ear("route")
    CTL.write_text("route=speaker\n")
    wait("0", 1, "speaker by the audio path alone")
    CTL.write_text("route=earpiece\n")
    wait("4", 12, "earpiece again")  # both route changes wait for a modem that never answers
    for key in ["Speaker", "BluetoothRequested", "BluetoothActive", "BluetoothBlocked"]:
        call.mm("audio", key, 1)
        wait("0", 1, key)
        call.mm("audio", key, 0)
        wait("4", 1.5, key + " off")
    JACK.write_text("on")
    wait("0", 1.5, "headset plugged in")
    stays("0", 1, "headset")
    call.close("route")
    print("PASS speaker, Bluetooth flags and wired headset give the light back")

    call = Call()
    call.ear("power button")
    (DRM / "dpms").write_text("Off\n")
    time.sleep(0.6)
    (LIGHT / "bl_power").write_text("0\n")
    (DRM / "dpms").write_text("On\n")
    stays("0", 4, "after the power button, still near")
    call.sensor("far")
    call.ear("next approach")
    call.close("power button")
    print("PASS power button: the screen stays lit until the next approach")

    call = Call()
    call.ear("power key")
    key = os.open(KEY, os.O_WRONLY)
    os.write(key, struct.pack("qqHHi", 0, 0, 1, 116, 1))
    lit = wait("0", 1, "power key")
    stays("0", 4, "after the power key, still near")
    call.sensor("far")
    call.ear("next approach after the key")
    os.close(key)
    call.close("power key")
    print(f"PASS power key pressed at the ear: light after {lit * 1000:.0f} ms, before the display is switched")

    for victim in ["voice", "sensor", "panel", "service", "proxy", "panel+voice", "panel+sensor"]:
        call = Call()
        call.ear(victim)
        if victim in ["service", "proxy"]:
            (call.mm if victim == "service" else call.sensor).proc.kill()
        else:
            left = workers()
            for name in victim.split("+"):
                os.kill(left[name], signal.SIGKILL)
        lit = wait("0", 1.5, "SIGKILL " + victim)
        stays("0", 1, "SIGKILL " + victim)
        if victim == "service":
            left = workers().get("voice")
            if left:
                os.kill(left, signal.SIGTERM)
            call.close(victim, end=False)
        else:
            call.close(victim, end="voice" not in victim)
        print(f"PASS SIGKILL of {victim}: light after {lit * 1000:.0f} ms")

    call = Call()
    call.ear("busy service")
    os.kill(call.mm.proc.pid, signal.SIGSTOP)
    stays("4", 2.5, "short silence of the service")
    lit = wait("0", 6, "long silence of the service")
    os.kill(call.mm.proc.pid, signal.SIGCONT)
    wait("4", 2.5, "service answers again")
    os.kill(call.mm.proc.pid, signal.SIGSTOP)
    time.sleep(0.2)
    os.kill(call.pid, signal.SIGTERM)
    wait("0", 1, "end while the service is silent")
    os.kill(call.mm.proc.pid, signal.SIGCONT)
    call.close("busy service", end=False)
    print("PASS silent service: short silence keeps it dark, a lease without an answer runs out")

    # A session killed as a whole leaves the mask. The next one removes it.
    call = Call()
    call.ear("whole group")
    left = workers()
    for pid in left.values():
        os.kill(pid, signal.SIGSTOP)
    for pid in left.values():
        os.kill(pid, signal.SIGKILL)
    time.sleep(0.5)
    assert power() == "4", "expected limit of the design"
    for peer in [call.mm, call.sensor]:
        peer.proc.kill()
        peer.proc.wait()
    call = Call()
    stays("0", 1, "next session")
    call.close("next session")
    print("PASS LIMIT: SIGKILL of all three at once stays dark until the power button or the next call, which lights it")


def private():
    assert os.geteuid() == 0 and not Path("/dev/snd").exists()
    for path in [ROOT, LIGHT, DRM, PANEL.parent, Path(SOCKET).parent]:
        path.mkdir(parents=True, exist_ok=True)
    PANEL.write_bytes(b"jdi,hx83112f-a22x\0")
    for base, values in [(LIGHT, {"max_brightness": "255", "brightness": "37", "bl_power": "0"}),
                         (DRM, {"status": "connected", "enabled": "enabled", "dpms": "On"})]:
        for name, value in values.items():
            (base / name).write_text(value + "\n")
    keys = Path("/sys/class/input/event0/device/capabilities/key")
    keys.parent.mkdir(parents=True)
    keys.write_text("10000000000000 0\n")
    KEY.parent.mkdir()
    os.mkfifo(KEY)
    for name in ["aud-on", "aud-route"]:
        (ROOT / name).write_text("0")
    Path("/etc").mkdir(exist_ok=True)
    Path("/etc/passwd").write_text("root:x:0:0::/:/usr/bin/false\n")
    Path("/etc/group").write_text("root:x:0:\n")
    Path("/run/bus.conf").write_text(CONF)
    bus = subprocess.Popen(["/usr/bin/dbus-daemon", "--nofork", "--nopidfile", "--config-file=/run/bus.conf"])
    while not Path(SOCKET).exists():
        assert bus.poll() is None
        time.sleep(0.01)
    try:
        before() if "--before" in sys.argv else session()
    finally:
        bus.kill()


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory() as directory:
        fake = Path(directory, "fake")
        fake.write_text(FAKE)
        fake.chmod(0o755)
        args = ["bwrap", "--unshare-all", "--uid", "0", "--gid", "0", "--clearenv", "--die-with-parent", "--new-session",
                "--cap-drop", "ALL", "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
                "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64", "--dev", "/dev", "--proc", "/proc",
                "--tmpfs", "/sys", "--tmpfs", "/run", "--tmpfs", "/tmp",
                "--dev-bind", "/dev/null", str(ROOT / "aud"),
                "--ro-bind", str(binary), "/a22x-voice", "--ro-bind", str(Path(__file__).resolve()), "/driver.py",
                "--setenv", "PATH", "/usr/bin", "--setenv", "LANG", "C.UTF-8"]
        for name in {os.path.realpath(f"/usr/bin/{tool}") for tool in ["amixer", "aplay", "arecord"]}:
            args += ["--ro-bind", str(fake), name]
        sys.exit(subprocess.run([*args, "/usr/bin/python3", "-IB", "/driver.py", "private", *sys.argv[2:]]).returncode)


if __name__ == "__main__":
    role = sys.argv[1] if len(sys.argv) > 1 else sys.exit(__doc__)
    {"service": service, "sensor": sensor, "private": private}.get(role, main)()
