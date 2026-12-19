# SPDX-License-Identifier: GPL-2.0-or-later
"""Only a synthetic busybox is visible to the script under test.

The test root has no physical devices and cannot run a real applet.
Input is the public stock script text extracted by a qualified local builder.
"""
from pathlib import Path
import os
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import build_boot as builder
import payload

STUB = b'''#!/bin/sh
if [ "$1" = sh ]; then
    shift
    exec /bin/sh "$@"
fi
[ "$#" = 4 ] && [ "$1" = devmem ] || exit 47
printf '%s %s %s %s\\n' "$@"
'''


def verify(script):
    # Consult only this exact, pinned shell text. No applet is ever copied in.
    raw = script.read_bytes()
    rewritten = builder.relocate_script(builder.SRAM, raw)
    for invalid in (raw[:-1], raw + b"#changed", rewritten):
        try:
            builder.relocate_script(builder.SRAM, invalid)
        except payload.Refused:
            pass
        else:
            raise AssertionError("unapproved source")
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        for name, blob in (("busybox", STUB), ("a22x-sram", rewritten)):
            (root/name).write_bytes(blob)
            (root/name).chmod(0o755)
        argv = ["bwrap", "--unshare-all", "--new-session", "--die-with-parent",
                "--clearenv", "--cap-drop", "ALL", "--ro-bind", "/usr", "/usr",
                "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib",
                "--symlink", "usr/lib", "/lib64", "--dev", "/dev", "--tmpfs", "/run",
                "--ro-bind", str(root), "/run/a22x/conn", "/" + builder.SRAM]
        for mode, value in (("normal", "0x12345670"), ("download", "0x12345671"),
                            ("recovery", "0x12345674"), ("clear", "0")):
            proc = subprocess.run([*argv, mode], stdin=subprocess.DEVNULL,
                                  capture_output=True, timeout=5, check=True)
            reason = "0" if mode == "clear" else "0x12345678"
            assert proc.stdout == (f"devmem 0x11d534 32 {reason}\n"
                                   f"devmem 0x11d538 32 {value}\n").encode() and not proc.stderr
        for args in (["unknown"], []):
            proc = subprocess.run([*argv, *args], stdin=subprocess.DEVNULL,
                                  capture_output=True, timeout=5, check=False)
            assert proc.returncode == 2 and not proc.stdout and b"usage:" in proc.stderr
    print("A22X_CONN OFFLINE_PASS applet=stub valid=4 invalid=2 physical=NOT_RUN")


if __name__ == "__main__":
    if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
        raise SystemExit("use python3 -IB")
    verify(Path(sys.argv[1]))
