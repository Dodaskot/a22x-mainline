# SPDX-License-Identifier: GPL-3.0-or-later
"""Test Calls and Chatty history upgrades and rollback entirely under a disposable prefix."""

import argparse
import hashlib
import json
import os
import shlex
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def build_payload(calls, chatty, stage, current):
    stage.mkdir()
    flags = ["-DTEST_CURRENT"] if current else []
    gom = shlex.split(
        subprocess.check_output(
            ["pkg-config", "--cflags", "--libs", "gom-1.0", "gio-2.0"], text=True
        )
    )
    subprocess.run(
        [
            "cc",
            *flags,
            HERE / "rollback-calls.c",
            calls / "src/calls-call-record.c",
            "-I",
            calls / "src",
            *gom,
            "-o",
            stage / "calls",
        ],
        check=True,
    )
    entry = next(
        row
        for row in json.loads((chatty / "compile_commands.json").read_text())
        if row["file"].endswith("/tests/history.c")
    )
    cmd = shlex.split(entry["command"])
    obj = stage / "rollback.o"
    cmd[cmd.index(entry["file"])] = str(HERE / "rollback-chatty.c")
    cmd[cmd.index("-o") + 1] = str(obj)
    for flag in ("-MT", "-MF"):
        if flag in cmd:
            cmd[cmd.index(flag) + 1] = str(obj if flag == "-MT" else obj.with_suffix(".d"))
    subprocess.run([*cmd, *flags], cwd=chatty, check=True)
    lines = subprocess.check_output(
        ["ninja", "-t", "commands", "tests/history"], cwd=chatty, text=True
    ).splitlines()
    link = shlex.split(lines[-1])
    link[link.index(entry["output"])] = str(obj)
    link[link.index("-o") + 1] = str(stage / "chatty")
    subprocess.run(link, cwd=chatty, check=True)
    source = (chatty / entry["file"]).resolve().parents[1]
    shutil.copyfile(
        calls / "data/org.gnome.Calls.gschema.xml", stage / "org.gnome.Calls.gschema.xml"
    )
    shutil.copyfile(
        source / "data/sm.puri.Chatty.gschema.xml", stage / "sm.puri.Chatty.gschema.xml"
    )
    subprocess.run(["glib-compile-schemas", "--strict", stage], check=True)


def digests(directory):
    return {
        str(p.relative_to(directory)): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in directory.rglob("*")
        if p.is_file()
    }


def leave_committed_wal(path):
    # A previous process committed a write, then exited before checkpointing.
    # The helper targets only the temporary database passed by this test.
    code = """
import os,sqlite3,sys
c=sqlite3.connect(sys.argv[1])
assert c.execute("PRAGMA journal_mode=WAL").fetchone()==("wal",)
c.execute("PRAGMA wal_autocheckpoint=0")
c.execute("PRAGMA application_id=314159")
c.commit()
os._exit(0)
"""
    subprocess.run([sys.executable, "-IB", "-c", code, path], check=True)
    assert Path(str(path) + "-wal").stat().st_size > 32
    assert Path(str(path) + "-shm").is_file()


def exercise(tmp):
    home = tmp / "home"
    data = home / "data"
    data.mkdir(parents=True)
    prefix = tmp / "prefix"
    offline = "unix:path=" + str(tmp / "no-bus")
    env = dict(
        os.environ,
        HOME=str(home),
        XDG_DATA_HOME=str(data),
        XDG_CACHE_HOME=str(tmp / "cache"),
        XDG_CONFIG_HOME=str(home / "config"),
        XDG_RUNTIME_DIR=str(tmp),
        A22X_UI_SYNTHETIC="1",
        GSETTINGS_BACKEND="keyfile",
        GSETTINGS_SCHEMA_DIR=str(prefix),
        DBUS_SESSION_BUS_ADDRESS=offline,
        DBUS_SYSTEM_BUS_ADDRESS=offline,
        GIO_USE_VFS="local",
        G_DEBUG="fatal-criticals",
        GTK_A11Y="none",
    )
    for key in ("DISPLAY", "WAYLAND_DISPLAY"):
        env.pop(key, None)

    def deploy(name):
        if prefix.exists():
            prefix.rename(tmp / ("retired-" + name))
        shutil.copytree(tmp / name, prefix)
        assert digests(prefix) == digests(tmp / name)

    def run(action, count):
        for binary in ("calls", "chatty"):
            subprocess.run([prefix / binary, action, str(count)], env=env, check=True, timeout=15)

    def setting(app, key, value=None):
        args = ["gsettings", "get" if value is None else "set", app, key]
        if value is not None:
            args.append(value)
        return subprocess.check_output(args, env=env, text=True).strip()

    def verify_schema(version, extended):
        from contextlib import closing

        with (
            closing(sqlite3.connect(data / "records.db")) as calls,
            closing(sqlite3.connect(data / "history.db")) as sms,
        ):
            for db in (calls, sms):
                assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
                assert db.execute("PRAGMA application_id").fetchone() == (314159,)
            assert calls.execute("SELECT max(version) FROM _gom_version").fetchone() == (version,)
            assert sms.execute("PRAGMA user_version").fetchone() == (4,)
            assert (
                bool(
                    sms.execute(
                        "SELECT 1 FROM sqlite_master WHERE name='chatty_sms_lines_v1'"
                    ).fetchone()
                )
                == extended
            )
            if extended:
                assert sms.execute("SELECT count(*) FROM chatty_sms_lines_v1").fetchone() == (1,)

    deploy("legacy")
    run("add", 1)
    setting("org.gnome.Calls", "auto-use-default-origins", "false")
    setting("sm.puri.Chatty", "send-receipts", "true")
    for db in ("records.db", "history.db"):
        leave_committed_wal(data / db)
    before = digests(home)
    backup = tmp / "backup"
    shutil.copytree(home, backup)
    assert digests(backup) == before
    print("PASS legacy snapshots include both databases, WAL, SHM and keyfile settings", flush=True)
    deploy("current")
    run("add", 2)
    setting("org.gnome.Calls", "preferred-voice-line", "'test-voice'")
    setting("sm.puri.Chatty", "preferred-sms-line", "'test-sms'")
    assert setting("org.gnome.Calls", "preferred-voice-line") == "'test-voice'"
    assert setting("sm.puri.Chatty", "preferred-sms-line") == "'test-sms'"
    verify_schema(3, True)
    print("PASS upgraded clients preserve old rows and distinguish new line labels", flush=True)
    deploy("legacy")
    run("read", 2)
    verify_schema(3, True)
    print("PASS previous clients read upgraded databases without losing new rows", flush=True)

    # Quiescent copy only. Preserve the newer state separately for reconciliation.
    def restore(source):
        if digests(source) != before:
            raise ValueError("Incomplete or corrupt snapshot")
        home.rename(tmp / "post-upgrade")
        shutil.copytree(source, home)

    broken = tmp / "incomplete"
    shutil.copytree(backup, broken)
    (broken / "data/history.db-wal").write_bytes(b"truncated")
    after = digests(home)
    try:
        restore(broken)
    except ValueError:
        assert digests(home) == after
    else:
        raise AssertionError("Corrupt snapshot accepted")
    print("PASS damaged WAL rejected before any changes to the upgraded state")
    restore(backup)
    assert digests(home) == before
    run("read", 1)
    verify_schema(2, False)
    assert setting("org.gnome.Calls", "auto-use-default-origins") == "false"
    assert setting("sm.puri.Chatty", "send-receipts") == "true"
    assert digests(backup) == before
    print(
        "PASS full snapshot restored byte for byte, prior clients replay WAL and read old settings"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in (
        "legacy_calls_source",
        "current_calls_source",
        "legacy_chatty_build",
        "current_chatty_build",
    ):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    if not __debug__:
        raise RuntimeError("Run without -O so test assertions remain active")
    with tempfile.TemporaryDirectory() as work:
        tmp = Path(work)
        build_payload(
            args.legacy_calls_source.resolve(),
            args.legacy_chatty_build.resolve(),
            tmp / "legacy",
            False,
        )
        build_payload(
            args.current_calls_source.resolve(),
            args.current_chatty_build.resolve(),
            tmp / "current",
            True,
        )
        exercise(tmp)


if __name__ == "__main__":
    main()
