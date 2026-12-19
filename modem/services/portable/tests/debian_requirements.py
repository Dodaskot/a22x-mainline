#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Read-only Debian 13 ARM64 userspace checks. No system bus or radio access."""
import ast
import ctypes
import importlib
import json
import os
from pathlib import Path
import runpy
import shutil
import sys
import xml.etree.ElementTree as ET

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import payload as p

TOOLS = ("python3", "env", "dash", "sh", "loginctl", "systemd-inhibit", "aplay", "arecord", "cat", "cut", "grep",
         "mkdir", "mktemp", "mv", "rm", "rmdir", "sha256sum", "sleep", "sync", "wc")
ABSOLUTE = ("/usr/bin/amixer", "/usr/bin/journalctl", "/usr/bin/loginctl", "/usr/bin/pw-dump",
            "/usr/bin/pw-record", "/usr/bin/systemctl", "/bin/sh", "/usr/bin/python3", "/usr/bin/env")
LOCAL_TOOLS = {"VOICE": "lib/a22x-modem/a22x-voice", "binary": p.BRIDGE}


def command_paths(tree, *, native_notify=False):
    """Include the indirect ALSA player and recorder selected by a22x-voice."""
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and any(isinstance(t, ast.Name) and t.id == "STREAMS"
                                                for t in node.targets):
            assert isinstance(node.value, ast.Dict)
            for stream in node.value.values:
                yield ast.literal_eval(stream.elts[0])
        if not isinstance(node, ast.Call) or not node.args:
            continue
        call = ast.unparse(node.func)
        if call not in ("subprocess.run", "subprocess.Popen", "subprocess.call",
                        "subprocess.check_call", "subprocess.check_output", "shutil.which"):
            continue
        target = node.args[0]
        if isinstance(target, (ast.List, ast.Tuple)):
            target = target.elts[0]
        if isinstance(target, ast.Constant):
            yield target.value
        else:
            symbol = ast.unparse(target)
            if symbol == "*NOTIFY_COMMAND" and native_notify:
                assert call == "subprocess.Popen"
                assert ast.unparse(node.args[0]) == "[*NOTIFY_COMMAND, 'cell-broadcast', title, text]"
                assert sum(isinstance(item, ast.Assign) and len(item.targets) == 1
                           and ast.unparse(item.targets[0]) == "NOTIFY_COMMAND"
                           and ast.unparse(item.value) ==
                           "_notification_command(Path(__file__), Path('/run/a22x-selected'))"
                           for item in tree.body) == 1
                continue
            # c is populated from STREAMS and argv from the nmcli connection request.
            assert symbol in ("sys.executable", "argv", "c", *LOCAL_TOOLS), symbol


def audit(root, digest):
    assert os.uname().machine == "aarch64"
    assert sys.version_info[:2] >= tuple(map(int, p.REQUIRES["python_min"].split(".")))
    image = p.verify(root, digest, owner=os.geteuid())
    requirements = p.requirements(image.schema)
    local = {Path(path).stem for path in image.files if path.endswith(".py")}
    external = set()
    executables = set()
    python_files = 0
    for name, blob in image.files.items():
        if not (name.endswith(".py") or (blob.startswith(b"#!") and b"python3" in blob.partition(b"\n")[0])):
            continue
        tree = ast.parse(blob, filename=name)
        python_files += 1
        executables.update(command_paths(tree, native_notify=(
            image.schema == p.SCHEMA_V2 and name == p.DAEMON)))
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                external.update(alias.name.split(".")[0] for alias in node.names)
            elif isinstance(node, ast.ImportFrom) and node.module:
                external.add(node.module.split(".")[0])
    external -= local
    assert external - sys.stdlib_module_names == {"gi", "phonenumbers"}
    for module in sorted(external - {"phonenumbers"}):
        importlib.import_module(module)
    from gi.repository import Gio, GLib
    assert Gio.DBusCallFlags.NO_AUTO_START and GLib.Variant("s", "test").unpack() == "test"
    try:
        import phonenumbers
        assert callable(phonenumbers.parse)
        normalizer = "python3-phonenumbers"
    except ImportError:
        lib = ctypes.CDLL("libebook-contacts-1.2.so.4")
        assert lib.e_phone_number_is_supported()
        normalizer = "libebook-contacts"
    for lane in p.LANES:
        api = runpy.run_path(str(root / lane / "dialplan.py"))
        # Reserved fictional number. Pure formatting, no call or signalling.
        assert api["normalize_national"]("2025550123", "US") == "+12025550123"
        assert api["normalize_national"]("1", "US") is None
        for name in ("PROVIDERS", "APNS_CONF"):
            assert len(ET.parse(api[name]).getroot()) > 0
    commands = set(TOOLS) | set(requirements["commands"])
    if image.schema == p.SCHEMA_V2:
        p.validate_libc(os.confstr("CS_GNU_LIBC_VERSION"))
        for path in p.ELF_V2:
            p.check_arm64(image.files[path], "wrong-userspace-elf")
            assert os.access(root / path, os.X_OK)
        for tool in p.V2_COMMANDS:
            assert os.access(Path("/usr/bin") / tool, os.X_OK)
    else:
        assert {"aplay", "arecord"} <= executables
    assert executables <= commands | set(ABSOLUTE), executables - commands - set(ABSOLUTE)
    for relative in LOCAL_TOOLS.values():
        assert relative in image.files and os.access(root / relative, os.X_OK), relative
    for name in sorted(commands):
        assert shutil.which(name), name
    for name in ABSOLUTE:
        assert Path(name).is_file() and os.access(name, os.X_OK), name
    for name in requirements["libraries"]:
        ctypes.CDLL(name)
    for service in p.REQUIRES["services"]:
        assert (Path("/usr/lib/systemd/system") / service).is_file(), service
    for service in p.REQUIRES["user_services"]:
        assert (Path("/usr/lib/systemd/user") / service).is_file(), service
    return dict(result="OFFLINE_PASS", version=image.version, public_files=len(image.files),
                python_files=python_files, imports=len(external), commands=len(commands),
                python_command_paths=len(executables), internal_commands=len(LOCAL_TOOLS),
                libraries=len(requirements["libraries"]), normalizer=normalizer,
                national_formats=2, physical="NOT_RUN")


if __name__ == "__main__":
    if not __debug__ or not sys.flags.isolated or not sys.flags.dont_write_bytecode:
        raise SystemExit("use python3 -IB")
    print(json.dumps(audit(Path(sys.argv[1]), sys.argv[2]), sort_keys=True))
