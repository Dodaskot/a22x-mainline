# SPDX-License-Identifier: GPL-2.0-or-later
"""One-shot MM dispatch, loaded by the verified runtime. No independent CLI."""
import os
from pathlib import Path
import stat

import payload as p

POLICY_SHA256 = "55584a2cb107c689d16b88a53c337d725855c4243c2f437ad4df127f11a95a49"
WRAPPER = "/usr/bin/python3 -IB /run/a22x/libexec/a22x-runtime.py mm-exec"


def generation(pair):
    p.need(type(pair) is tuple and len(pair) == 2 and all(
        type(item) is int and 0 < item < (1 << 64) - 1 for item in pair)
        and pair[0] == pair[1], "mm-generation")
    return str(pair[0])


def generation_reader(rt, root, owner):
    # Reuse the exact bytes that passed the pin. No path import, pyc or environment override.
    source = rt.mm_generation_source(root, owner)
    scope = {"__name__": "a22x_mm_generation", "__file__": "/" + rt.MM_GENERATION}
    exec(compile(source, scope["__file__"], "exec", dont_inherit=True), scope)
    try:
        return scope["mm_run_pair"]()
    except (ValueError, KeyError, TypeError):
        raise p.Refused("mm-generation") from None


def policy(root, owner):
    key = "dbus-1/system.d/a22x-modemd.conf"
    paths = [base + "/" + key for base in ("etc", "usr/share")
             if os.path.lexists(root / base / key)]
    p.need(len(paths) == 1, "wrong-mm-policy")
    for path in ["run/a22x/share/" + key, *paths]:
        raw = p.read(root, path, owner=owner, limit=8192)
        p.need(p.digest(raw) == POLICY_SHA256, "wrong-mm-policy")


def service(rt, *, starting):
    fields = rt.unit_fields(rt.DAEMON_UNIT, "Id", "LoadState", "FragmentPath", "DropInPaths",
                            "Type", "BusName", "Restart", "MainPID", "ExecStart")
    expected = (rt.DAEMON_UNIT, "loaded", "/" + rt.MM_UNIT, rt.expected_dropins(rt.DAEMON_UNIT),
                "dbus", rt.MM, "no", str(os.getpid()) if starting else "0")
    p.need(fields[:-1] == expected, "wrong-mm-service")
    # systemd's text output also carries per-run fields such as the PID and start time.
    line = fields[-1]
    prefix = "{ path=/usr/bin/python3 ; argv[]=" + WRAPPER + " ; ignore_errors=no ; "
    p.need(line.startswith(prefix) and line.endswith(" }") and line.count("argv[]=") == 1,
           "wrong-mm-exec")


def command(rt, root, owner, *, generation_check=generation_reader, store_check=None):
    """The snapshot, never the updated /etc or /usr package, determines the provider."""
    rt.mm_idle(root, owner)
    inbox_profile = rt.mm_layout(root, owner)
    policy(root, owner)
    media = {name: p.read(root, rt.BOOT + "/" + name, owner=owner, private=True) for name in p.MEDIA}
    folder = root / rt.SELECTED
    decision = rt.verify_snapshot(folder, owner, media)
    p.need(stat.S_IMODE((folder / "selection.json").lstat().st_mode) == 0o644,
           "wrong-mm-selection-mode")
    if decision["schema"] == p.MM_RECEIPT:
        inbox = decision.get("mm_inbox_native") is True
        p.need(inbox is inbox_profile, "wrong-mm-profile")
        if inbox:
            p.need(callable(store_check), "inbox-needs-store-check")
            store_check()
        rt.native_idle(root, owner)
        run_ns = generation(generation_check(rt, root, owner))
        rt.mm_idle(root, owner)
        return ["/" + rt.SELECTED + "/" + p.MM_BINARY, "--service", "--run-ns", run_ns]
    p.need(decision["schema"] == "a22x-selection-v1" and decision.get("state") == "selected"
           and decision.get("source") in ("boot", "package") and decision["root"] == "/" + rt.SELECTED
           and decision["uapi"] == p.ABI and decision["state_schema"] == p.STATE,
           "wrong-mm-selection")
    return ["/usr/bin/python3", "-Bsu", "/" + rt.SELECTED + "/" + p.ENTRY]


def start(rt, root, owner):
    p.need(os.geteuid() == owner == 0 and root == Path("/") and root.joinpath("run").is_mount()
           and os.environ.get("A22X_RUNTIME") == "/" + rt.SELECTED, "wrong-root")
    service(rt, starting=True)
    # Inspect the bus before reading the generation, and never query the provider itself.
    rt.check_names(rt.Choice("boot", False))
    argv = command(rt, root, owner, store_check=rt.store_skipped)
    os.execv(argv[0], argv)
