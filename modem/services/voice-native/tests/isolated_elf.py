#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Run the actual release ELF with only FIFO speech, tmpfs and fake audio commands.

No host system or session bus, sound device, ALSA command, network or profile is
present. There is deliberately no fallback if bubblewrap is unavailable.
"""
import argparse
import errno
import fcntl
import hashlib
import os
from pathlib import Path
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time

ROOT = Path("/sys/kernel/debug/a22x_sms")
AUD = ROOT / "aud"
CTL = Path("/run/a22x-voice-ctl")
TONE = Path("/run/a22x-voice-tone")
LOG = Path("/run/voice-test-log")
VERSION = "a22x-voice 0.1.0\n"
FAKE = """#!/usr/bin/bash
set -eu
tool="/usr/bin/${0##*/}"
printf '%s %s\\n' "$tool" "$*" >> /run/voice-test-log
case "$tool" in
  /usr/bin/amixer)
    if [[ "$3" = cget ]]; then printf '%s\\n' '  : values=off'; fi ;;
  /usr/bin/aplay|/usr/bin/arecord)
    printf '%d\\n' "$$" >> /run/voice-test-workers
    if [[ "${!#}" = "-" ]]; then
        exec /usr/bin/python3 -IB -c 'import sys,time,pathlib; data=sys.stdin.buffer.read(960000); pathlib.Path("/run/period").write_bytes(data);time.sleep(120)'
    fi
    exec /usr/bin/sleep 120 ;;
  *) exit 30 ;;
esac
"""


def require(condition, label):
    if not condition:
        raise RuntimeError(label)


def until(label, action, limit=7):
    end = time.monotonic() + limit
    while time.monotonic() < end:
        if action():
            return
        time.sleep(0.002)
    raise RuntimeError("timeout " + label)


def provide(data):
    def send():
        try:
            fd = os.open(AUD, os.O_WRONLY | os.O_NONBLOCK)
        except OSError as err:
            if err.errno == errno.ENXIO:
                return False
            raise
        try:
            require(os.write(fd, data) == len(data), "synthetic input length")
            # This same FIFO changes direction for each kernel open. Never
            # open our own reader until the client consumed the entire reply.
            until("FIFO drain", lambda: struct.unpack("i", fcntl.ioctl(fd, termios.FIONREAD, bytes(4)))[0] == 0)
        finally:
            os.close(fd)
        return True
    until("voice read", send)


def acknowledge(seq, ident):
    message = struct.pack("<IHHII", 0xFFFFFFFF, 0, ident | 0x8000, 5, 0)
    provide(f"header\n{seq} 16 {message.hex()}\n".encode())


def capture(expected):
    received = bytearray()

    def read():
        try:
            part = os.read(fd, 4096)
        except BlockingIOError:
            return False
        received.extend(part)
        return len(received) >= len(expected)
    fd = os.open(AUD, os.O_RDONLY | os.O_NONBLOCK)
    try:
        until(f"voice write {expected[:16].hex()}", read)
    finally:
        os.close(fd)
    require(bytes(received) == expected, "packet diverges from Python")


def reference():
    packets = {}
    for row in Path("/reference").read_text().splitlines():
        if row.startswith(("info ", "mail ")):
            kind, ident, arg, bits, data = row.split()
            if kind == "mail" or arg == "48000":
                packets[int(ident), int(arg) if kind == "mail" else 0] = bytes.fromhex(data)
    return packets


def launch(binary, mode):
    return subprocess.Popen([*binary, *mode], stdin=subprocess.DEVNULL,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)


def memory(process, stage):
    if Path("/cross").is_dir():
        return  # The host emulator footprint is not ARM64 runtime memory.
    fields = {}
    rollup = Path("/proc", str(process.pid), "smaps_rollup").read_text().splitlines()
    for row in rollup:
        if row.split(":")[0] in ["Rss", "Pss", "Private_Clean", "Private_Dirty"]:
            fields[row.split(":")[0]] = int(row.split()[1])
    private_kib = fields["Private_Clean"] + fields["Private_Dirty"]
    print(f"MEASURE x86_64 {stage} rss={fields['Rss']} pss={fields['Pss']} private={private_kib} KiB voice process only", flush=True)


def end(process):
    out, err = process.communicate(timeout=6)
    require(process.returncode == 0 and (not out or Path("/reference.py").is_file()) and not err, f"voice exit {process.returncode} {err[:250]!r}")



def fault_paths(binary, packets):
    # This function is called only after private() has verified the two tmpfs
    # mounts, the stub commands and the absence of sound devices.
    require(Path(__file__).resolve() == Path("/driver.py") and os.geteuid() == 0 and
            AUD.is_fifo() and not Path("/dev/snd").exists(), "private FIFO driver required")

    def startup():
        provide(b"header\n")
        capture(packets[0x2F20, 0])
        acknowledge(1, 0x2F20)
        capture(packets[0x2F00, -10] + packets[0x2F01, 92] + packets[0x2F02, 0])
        acknowledge(2, 0x2F02)
        time.sleep(0.02)

    def shutdown(proc, expected_status=0):
        capture(packets[0x2F21, 0])
        acknowledge(8, 0x2F21)
        out, err = proc.communicate(timeout=2.5)
        require(proc.returncode == expected_status and not out, f"shutdown status {proc.returncode}")
        if expected_status:
            require(err == b"a22x-voice: session ended with an error\n", "sensitive error output")
        else:
            require(not err, "unexpected error output")
        require((ROOT / "aud-route").read_bytes() == b"0", "local route release")

    def reap(proc):
        if proc.poll() is None:
            proc.kill()
            proc.wait()

    CTL.unlink(missing_ok=True)
    TONE.unlink(missing_ok=True)
    for grant in [False, True]:
        before = LOG.read_bytes()
        proc = subprocess.Popen([*binary, "--ims-receive"], stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            provide(b"header\n")
            capture(packets[0x2F20, 0])
            acknowledge(1, 0x2F20)
            capture(packets[0x2F02, 1])
            acknowledge(2, 0x2F02)
            # The FIFO stands in for a series of independent sysfs opens.
            # Let the helper see EOF before supplying the next snapshot.
            time.sleep(0.03)
            provide(b"header\n")
            time.sleep(0.03)
            require(LOG.read_bytes() == before and (ROOT / "aud-route").read_bytes() == b"0",
                    "mixer, ADC and PCM must remain idle until Active")
            if grant:
                proc.stdin.write(b"A")
                proc.stdin.flush()
                provide(b"header\n")
                capture(packets[0x2F00, -10] + packets[0x2F01, 92] + packets[0x2F02, 0])
                acknowledge(3, 0x2F02)
                require((ROOT / "aud-route").read_bytes() == b"1", "active local route")
                require(b"/usr/bin/arecord " in LOG.read_bytes()[len(before):],
                        "microphone only after explicit activation")
                # The next tick waits in the fake kernel read.
                time.sleep(0.1)
            proc.stdin.close()
            proc.stdin = None
            provide(b"header\n")
            shutdown(proc, expected_status=1)
        finally:
            reap(proc)
    print("PASS staged IMS keeps PCM closed until grant and stops on parent loss before/after grant",
          flush=True)

    for sig in [signal.SIGHUP, signal.SIGINT]:
        (ROOT / "aud-on").write_bytes(b"")
        proc = launch(binary, ["run", "speaker"])
        try:
            until("early startup", lambda: (ROOT / "aud-on").read_bytes() == b"Y")
            start = time.monotonic()
            proc.send_signal(sig)
            provide(b"header\n")
            shutdown(proc)
            require(time.monotonic() - start < 2.5, "early shutdown exceeded parent budget")
        finally:
            reap(proc)
    print("PASS SIGHUP and SIGINT during startup within local parent window", flush=True)

    for case in ["oversize", "link", "malformed"]:
        proc = launch(binary, ["run", "earpiece"])
        try:
            startup()
            if case == "oversize":
                CTL.write_bytes(b"x" * 513)
            elif case == "link":
                CTL.symlink_to(LOG)
            else:
                CTL.write_bytes(b"route=speaker\n\xff")
            provide(b"header\n")
            shutdown(proc, expected_status=1)
        finally:
            CTL.unlink(missing_ok=True)
            reap(proc)
    print("PASS malformed, oversize and linked controls fail closed with cleanup", flush=True)

    proc = launch(binary, ["run", "earpiece"])
    try:
        startup()
        status = Path("/run/a22x-voice-bt-status")
        CTL.write_text("route=bluetooth\nbt=1\n")
        provide(b"header\n")
        time.sleep(0.05)
        require(not status.exists(), "stale Bluetooth token")
        token = time.monotonic_ns()
        CTL.write_text(f"route=bluetooth\nbt={token}\n")
        provide(b"header\n")
        until("failed Bluetooth preflight", status.exists)
        require(status.read_text() == f"{token} reverted\n", "missing Bluetooth fallback")
        require((ROOT / "aud-route").read_bytes() == b"1", "preflight detached active direct path")
        previous = status.stat().st_ino
        provide(b"header\n")
        time.sleep(0.01)
        require(status.stat().st_ino == previous, "failed token reopened graph")
        proc.terminate()
        shutdown(proc)
    finally:
        CTL.unlink(missing_ok=True)
        reap(proc)
    print("PASS stale and consumed Bluetooth requests rejected, missing card reverts before detach", flush=True)

    # Live acknowledgements come only from the verified FIFO inside tmpfs.
    # An empty synthetic modem must not hang the separate off command.
    proc = launch(binary, ["off"])
    try:
        capture(packets[0x2F21, 0])
        start = time.monotonic()
        while proc.poll() is None and time.monotonic() - start < 2.5:
            try:
                fd = os.open(AUD, os.O_WRONLY | os.O_NONBLOCK)
            except OSError as err:
                if err.errno != errno.ENXIO:
                    raise
            else:
                try:
                    os.write(fd, b"\n")
                finally:
                    os.close(fd)
            time.sleep(0.01)
        elapsed = time.monotonic() - start
        out, err = proc.communicate(timeout=1)
        require(0.95 <= elapsed < 2.5 and proc.returncode == 0 and not out, "off timeout window")
        require(err == b"a22x-voice: no answer af21\n", "missing off acknowledgement")
    finally:
        reap(proc)
    print(f"PASS unacknowledged off bounded at {elapsed:.3f}s", flush=True)

    calls = ROOT / "calls"
    for immediate in [True, False]:
        old = "1 3 020200\n"
        calls.write_text(old)
        proc = launch(binary, ["answer", "earpiece"])
        try:
            provide(b"header\n")
            time.sleep(0.02)
            calls.write_text(old + "2 3 020200\n3 3 020200\n")
            start = time.monotonic()
            provide(b"header\n")
            time.sleep(0.02)
            if immediate:
                calls.write_text("4 7 02050000000004\n")
            else:
                while not calls.read_bytes().startswith(b"answer"):
                    require(time.monotonic() - start < 3.5, "no synthetic answer")
                    provide(b"header\n")
                    time.sleep(0.015)
                require(time.monotonic() - start >= 1.95, "answered too soon")
                calls.write_text("4 3 020200\n")
                provide(b"header\n")
                time.sleep(0.02)
                require(not calls.read_bytes().startswith(b"answer"), "repeated answer")
                calls.write_text("5 7 02050000000004\n")
            provide(b"header\n")
            end(proc)
            require(not calls.read_bytes().startswith(b"answer"), "answered a released call")
        finally:
            reap(proc)
    print("PASS diagnostic synthetic new ring answered once and release cancels pending action", flush=True)


def private():
    require(Path(__file__).resolve() == Path("/driver.py") and os.geteuid() == 0, "private driver only")
    for directory in ["/sys", "/run"]:
        require(any(row.split()[4] == directory and " - tmpfs " in row
                    for row in Path("/proc/self/mountinfo").read_text().splitlines()), "tmpfs required")
        require(not list(Path(directory).iterdir()), "fresh mount required")
    require(not Path("/dev/snd").exists() and not Path("/etc").exists(), "unexpected host paths")
    for tool in ["amixer", "aplay", "arecord"]:
        require(Path("/usr/bin", tool).read_text() == FAKE, "only fake audio tools permitted")
    binary = (["/usr/bin/qemu-aarch64", "-L", "/cross"] if Path("/cross").is_dir() else []) + ["/a22x-voice"]
    if Path("/reference.py").is_file():
        binary = ["/usr/bin/python3", "-IB", "/reference.py"]
    else:
        result = subprocess.run([*binary, "--version"], capture_output=True, timeout=5)
        require(result.returncode == 0 and result.stdout == VERSION.encode() and not result.stderr, "version")
        help_result = subprocess.run([*binary, "--help"], capture_output=True, timeout=5)
        require(help_result.returncode == 0 and b"Usage: a22x-voice" in help_result.stdout, "help")
        for args in [("unknown",), ("answer", "unknown"), ("--earpiece-panel", "2"), ("off", "anything")]:
            result = subprocess.run([*binary, *args], capture_output=True, timeout=5)
            require(result.returncode == 2, "invalid mode")
        require(not LOG.exists(), "unexpected control access")
        print("PASS help/version + invalid modes before device access", flush=True)
    ROOT.mkdir(parents=True)
    for name in ["aud-on", "aud-route", "calls"]:
        (ROOT / name).touch()
    os.mkfifo(AUD)
    packets = reference()

    process = launch(binary, ["run", "earpiece"])
    try:
        provide(b"header\n")
        capture(packets[0x2F20, 0])
        acknowledge(1, 0x2F20)
        capture(packets[0x2F00, -10] + packets[0x2F01, 92] + packets[0x2F02, 0])
        require((ROOT / "aud-on").read_bytes() == b"Y" and (ROOT / "aud-route").read_bytes() == b"1",
                "start routing")
        memory(process, "speech-on")
        CTL.write_text("route=speaker\nmute=1\n")
        TONE.write_text("ringback\n")
        acknowledge(2, 0x2F02)
        time.sleep(0.02)
        provide(b"header\n")
        for seq, (ident, value) in enumerate([(0x2F03, 1), (0x2F02, 1), (0x2F2B, 0),
                                               (0x2F03, 0), (0x2F02, 1)], 3):
            capture(packets[ident, value])
            acknowledge(seq, ident)
        period = Path("/run/period")
        _, length, digest = next(row for row in Path("/reference").read_text().splitlines()
                                 if row.startswith("period ")).split()
        until("ringback period", lambda: period.exists() and period.stat().st_size == int(length))
        require(hashlib.sha256(period.read_bytes()).hexdigest() == digest, "ringback content")
        memory(process, "ringback")
        print("PASS run + gains + muted speaker route + 960000 ringback bytes", flush=True)
        time.sleep(0.02)
        TONE.write_text("")
        provide(b"header\n")
        until("tone teardown", lambda: LOG.read_text().count(" -t raw /dev/zero") >= 2)
        # Deliver the signal while the loop is in its normal 50 ms interval.
        # If processing took longer, release an already waiting reader once.
        process.send_signal(signal.SIGTERM)
        time.sleep(0.01)
        try:
            fd = os.open(AUD, os.O_WRONLY | os.O_NONBLOCK)
        except OSError as err:
            if err.errno != errno.ENXIO:
                raise
        else:
            try:
                os.write(fd, b"header\n")
            finally:
                os.close(fd)
        capture(packets[0x2F21, 0])
        acknowledge(8, 0x2F21)
        end(process)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
    logs = LOG.read_text()
    for expected in ["/usr/bin/aplay -q -D hw:mt6833mt6359,0 -f S16_LE -r 48000 -c 2 -t raw /dev/zero",
                     "/usr/bin/arecord -q -D hw:mt6833mt6359,3 -f S16_LE -r 48000 -c 2 -t raw /dev/null",
                     "/usr/bin/aplay -q -D hw:mt6833mt6359,0 -f S16_LE -r 48000 -c 2 -t raw -",
                     "name='Speaker Switch' on", "name='ADC_L_Mux' Idle"]:
        require(expected in logs, f"missing {expected}")
    workers = Path("/run/voice-test-workers").read_text().splitlines()
    require(len(workers) >= 4 and all(not Path("/proc", pid).exists() for pid in workers), "worker left behind")
    require((ROOT / "aud-route").read_bytes() == b"0", "local route release")
    require((ROOT / "calls").read_bytes() == b"", "unexpected diagnostic action")
    print("PASS SIGTERM + route release + workers reaped", flush=True)
    proc = launch(binary, ["off"])
    try:
        capture(packets[0x2F21, 0])
        acknowledge(9, 0x2F21)
        end(proc)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
    print("PASS separate off command", flush=True)
    if not Path("/reference.py").is_file():
        fault_paths(binary, packets)


def isolated(elf, cross):
    elf = elf.resolve(strict=True)
    digest = hashlib.sha256(elf.read_bytes()).hexdigest()
    reference_python = digest == "d77d4c7f984e6e32a63179c126ffd5b3b9a57364631a70b4dec3b20f478111aa"
    if reference_python:
        require(not cross, "Python is only measured natively")
    else:
        require(elf.read_bytes()[:4] == b"\x7fELF", "unknown input")
    print(f"{'Python' if reference_python else 'ELF'} SHA256 {digest}", flush=True)
    with tempfile.TemporaryDirectory(prefix="voice-elf-") as root:
        fake = Path(root) / "stub"
        fake.write_text(FAKE)
        fake.chmod(0o755)
        argv = ["bwrap", "--unshare-all", "--uid", "0", "--gid", "0", "--cap-drop", "ALL",
                "--clearenv", "--die-with-parent", "--new-session",
                "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/sys", "--tmpfs", "/run",
                "--tmpfs", "/tmp", "--ro-bind", "/usr/lib", "/usr/lib",
                "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64",
                "--symlink", "usr/bin", "/bin", "--ro-bind", str(elf), "/reference.py" if reference_python else "/a22x-voice",
                "--ro-bind", str(Path(__file__).resolve()), "/driver.py",
                "--ro-bind", str(Path(__file__).resolve().with_name("reference.txt")), "/reference"]
        for tool in ["python3", "bash", "sleep"]:
            argv += ["--ro-bind", str(Path("/usr/bin", tool).resolve(strict=True)), "/usr/bin/" + tool]
        for tool in ["aplay", "arecord", "amixer"]:
            argv += ["--ro-bind", str(fake), "/usr/bin/" + tool]
        if cross:
            argv += ["--ro-bind", "/usr/bin/qemu-aarch64", "/usr/bin/qemu-aarch64",
                     "--ro-bind", str((cross / "usr/lib").resolve(strict=True)), "/cross/usr/lib",
                     "--symlink", "usr/lib", "/cross/lib"]
        argv += ["/usr/bin/python3", "-IB", "/driver.py", "--private-driver"]
        subprocess.run(argv, check=True, timeout=45, stdin=subprocess.DEVNULL)


if __name__ == "__main__":
    if sys.argv[1:] == ["--private-driver"]:
        private()
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("elf", type=Path, help="release ELF or the hash-pinned Python baseline")
        parser.add_argument("--arm64-sysroot", type=Path)
        options = parser.parse_args()
        isolated(options.elf, options.arm64_sysroot)
