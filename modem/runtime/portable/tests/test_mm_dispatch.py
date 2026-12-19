# SPDX-License-Identifier: GPL-2.0-or-later
"""Synthetic MM selection. No execution of the selected program and no system bus."""
from contextlib import contextmanager
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import mm_dispatch as dispatch
import next_boot as nb
from test_userspace_v2 import (OWNER, MEDIA, VERSION, elf, pair, put, rt, p, update,
                               record, add_component, provide_units)

UNIT = HERE.parent / "profiles/mm-v2/a22x-modemd.service"
DROPIN = b"[Service]\nExecCondition=/bin/sh /run/a22x/libexec/a22x-layout %n\n"
POLICY = "dbus-1/system.d/a22x-modemd.conf"
READER = b"def mm_run_pair():\n    return (41333789012, 41333789012)\n"
GEN = "41333789012"
PYTHON = ["/usr/bin/python3", "-Bsu", "/run/a22x-selected/" + p.ENTRY]
RUST = ["/run/a22x-selected/" + p.MM_BINARY, "--service", "--run-ns", GEN]


def install_manager(root, elf_bytes, commit="1"*40, lock="2"*64):
    descriptor = p.mm_descriptor(elf_bytes, commit, lock)
    put(root / p.MM_BINARY, elf_bytes, 0o755)
    put(root / p.MM_DESCRIPTOR, descriptor)
    return p.digest(descriptor)


def install_layout(root):
    put(root / rt.MM_UNIT, UNIT.read_bytes())
    put(root / (rt.MM_UNIT + ".d") / rt.CONDITION, DROPIN)
    put(root / rt.MM_GENERATION, READER)
    put(root / rt.MM_DISPATCH, Path(dispatch.__file__).read_bytes())
    for base in ("etc", "run/a22x/share"):
        put(root / base / POLICY, (HERE.parent / "policy/a22x-modemd.conf").read_bytes())
    for name in p.MEDIA:
        put(root / rt.BOOT / name, MEDIA[name], 0o600)
    (root / rt.MM_STATE).mkdir(mode=0o700)


@contextmanager
def laboratory(*, schema=p.SCHEMA_V2):
    with pair(boot=p.SCHEMA_V2, package=schema) as (root, _, boot, package), \
         patch.object(rt, "MM_GENERATION_SHA256", p.digest(READER)):
        provide_units(root)
        install_layout(root)
        pins = {}
        for source, folder in (("boot", rt.BOOT), ("package", rt.PACKAGE)):
            pins[source] = install_manager(root / folder, elf(source))
            pins[source + "-ofono"] = add_component(root / folder, elf("ofono-" + source))
        path = root / "var/lib/dpkg/status"
        put(path, path.read_bytes() + (
            f"Package: {p.MM_PACKAGE}\nStatus: install ok installed\nArchitecture: arm64\n"
            f"Version: {p.MM_RELEASE}\n\n").encode())
        yield root, boot, package, pins


def option(source, package, manager, *, ofono=False, adapter=None):
    extra = {} if source == "boot" else {"pin": package, "fallback": "refuse"}
    return update.request(source, ofono, mm_native_sha256=manager, ofono_native_sha256=adapter, **extra)


def choose(root, boot, raw):
    return rt.snapshot(root, OWNER, boot, MEDIA, rt.preference(raw))


def manager_service(*, pid=None):
    expected = (rt.DAEMON_UNIT, "loaded", "/" + rt.MM_UNIT, "/" + rt.MM_UNIT + ".d/" + rt.CONDITION,
                "dbus", rt.MM, "no", str(os.getpid() if pid is None else pid))
    return (*expected, "{ path=/usr/bin/python3 ; argv[]=" + dispatch.WRAPPER +
            " ; ignore_errors=no ; status=0/0 }")


class Dispatch(unittest.TestCase):
    def test_revoked_manager_rejected_even_with_matching_component_pin(self):
        with laboratory() as (root, boot, package, pins):
            with patch.object(p, "MM_REVOKED", p.digest(elf("package"))):
                with self.assertRaisesRegex(p.Refused, "revoked-mm-binary"):
                    choose(root, boot, option("package", package, pins["package"]))
            self.assertFalse((root / rt.SELECTED).exists())

    def test_pending_added_while_publishing(self):
        with laboratory() as (root, boot, package, pins):
            check = rt.verify_snapshot
            def changed(*args, **kwargs):
                status = check(*args, **kwargs)
                put(root / rt.MM_STATE / "pending.new", b"", 0o600)
                return status
            with patch.object(rt, "verify_snapshot", changed):
                with self.assertRaisesRegex(p.Refused, "mm-transition-pending"):
                    choose(root, boot, option("package", package, pins["package"]))
            self.assertFalse((root / rt.SELECTED).exists())
            self.assertFalse(list((root / "run").glob(".a22x-stage-*")))
            self.assertTrue((root / rt.MM_STATE / "pending.new").exists())

    def test_receipt_exec_immutable_despite_package_or_choice_change(self):
        for source in "boot", "package":
            with self.subTest(source=source), laboratory() as (root, boot, package, pins):
                raw = option(source, package, pins[source])
                result = choose(root, boot, raw)
                folder = root / rt.SELECTED
                self.assertEqual(result["mm_native_sha256"], pins[source])
                self.assertEqual(result["manifest_sha256"], boot if source == "boot" else package)
                self.assertEqual(result["entry"], RUST[0])
                self.assertEqual((folder / rt.MM_MARKER).read_bytes(), b"1\n")
                self.assertEqual((folder / p.MM_BINARY).read_bytes(), elf(source))
                self.assertFalse((folder / "ofono.native").exists())
                self.assertFalse((folder / "mm.run").exists())
                self.assertEqual(result, rt.verify_snapshot(folder, OWNER, MEDIA, boot_pin=boot))
                self.assertEqual(rt.sim2_command(root, OWNER), ["/" + rt.SELECTED + "/" + p.KICK])
                before = record(root / "run")
                put(root / rt.PREFERENCE, update.request("boot", True), 0o600)
                put(root / rt.PACKAGE / p.MM_BINARY, b"upgrade", 0o755)
                self.assertEqual(rt.mm_dispatch(root, OWNER).command(rt, root, OWNER), RUST)
                self.assertEqual(record(root / "run"), before)

    def test_previous_profiles_never_load_generation(self):
        for mode in "off", "python", "native":
            with self.subTest(mode=mode), laboratory() as (root, boot, package, pins):
                raw = option("package", package, None, ofono=mode != "off",
                             adapter=pins["package-ofono"] if mode == "native" else None)
                result = choose(root, boot, raw)
                self.assertEqual(result["schema"], "a22x-selection-v1")
                self.assertEqual(result["entry"], PYTHON[2])
                self.assertEqual("ofono_native_sha256" in result, mode == "native")
                self.assertNotIn("mm_component", result)
                self.assertFalse((root / rt.SELECTED / rt.MM_MARKER).exists())
                (root / rt.MM_GENERATION).unlink()
                self.assertEqual(dispatch.command(rt, root, OWNER, generation_check=self.fail), PYTHON)
                put(root / rt.SELECTED / rt.MM_MARKER, b"1\n")
                with self.assertRaises(p.Refused):
                    dispatch.command(rt, root, OWNER)

    def test_wrong_profiles_and_no_fallback(self):
        manager = "a"*64
        for kwargs in ({"ofono": True}, {"ofono_native_sha256": manager}, {"fallback": "boot"},
                       {"mm_native_sha256": "B"*64}, {"mm_native_sha256": 0}):
            values = dict(ofono=False, mm_native_sha256=manager, pin="d"*64, fallback="refuse")
            with self.subTest(case=kwargs), self.assertRaises(p.Refused):
                update.request("package", **{**values, **kwargs})
        with laboratory(schema=p.SCHEMA) as (root, boot, package, pins):
            with self.assertRaisesRegex(p.Refused, "native-mm-unavailable"):
                choose(root, boot, option("package", package, pins["package"]))
        with laboratory() as (root, boot, package, pins):
            with self.assertRaisesRegex(p.Refused, "mm-component-digest"):
                choose(root, boot, option("package", package, pins["boot"]))
            self.assertFalse((root / rt.SELECTED).exists())

    def test_marker_component_layout_and_policy_integrity(self):
        for rel in (p.MM_DESCRIPTOR, p.MM_BINARY, rt.MM_MARKER, "selection.json",
                    p.MANIFEST, p.ENTRY, "extra"):
            with self.subTest(rel=rel), laboratory() as (root, boot, package, pins):
                choose(root, boot, option("boot", package, pins["boot"]))
                put(root / rt.SELECTED / rel, b"changed")
                with self.assertRaises(p.Refused):
                    dispatch.command(rt, root, OWNER)
        for rel in (rt.MM_UNIT, rt.MM_UNIT + ".d/" + rt.CONDITION, rt.MM_DISPATCH,
                    rt.MM_GENERATION, "usr/share/" + POLICY, "etc/" + POLICY):
            with self.subTest(rel=rel), laboratory() as (root, boot, package, pins):
                choose(root, boot, option("boot", package, pins["boot"]))
                put(root / rel, b"changed")
                with self.assertRaises(p.Refused):
                    rt.mm_dispatch(root, OWNER).command(rt, root, OWNER)

    def test_unit_restart_owner_pid_and_only_one_exec(self):
        correct = manager_service()
        with patch.object(rt, "unit_fields", return_value=correct):
            dispatch.service(rt, starting=True)
            with self.assertRaises(p.Refused):
                dispatch.service(rt, starting=False)
        for i, bad in enumerate(("other.service", "error", "/usr/lib/unit", "", "exec", "org.ofono",
                                 "on-failure", "0", correct[-1] + " " + correct[-1])):
            altered = list(correct)
            altered[i] = bad
            with self.subTest(field=i), patch.object(rt, "unit_fields", return_value=tuple(altered)), \
                    self.assertRaises(p.Refused):
                dispatch.service(rt, starting=True)

    def test_generation_full_pair_and_source_before_execution(self):
        for value in (1, 9007199254740993, (1 << 64)-2):
            self.assertEqual(dispatch.generation((value, value)), str(value))
        for value in (0, -1, True, 1.0, "100", (1 << 64)-1, 1 << 64):
            with self.assertRaises(p.Refused):
                dispatch.generation((value, value))
        for pair in ((1, 1 + (1 << 32)*1_000_000), (1,), None, [1, 1], (100, 101)):
            with self.assertRaises(p.Refused):
                dispatch.generation(pair)
        with laboratory() as (root, boot, package, pins):
            choose(root, boot, option("boot", package, pins["boot"]))
            put(root / rt.MM_GENERATION, b"raise AssertionError('must never execute')\n")
            with self.assertRaisesRegex(p.Refused, "wrong-mm-generation"):
                dispatch.command(rt, root, OWNER)

    def test_empty_pending_blocks_both_providers_even_during_admission(self):
        for use_native in False, True:
            with laboratory() as (root, boot, package, pins):
                raw = option("package", package, pins["package"] if use_native else None)
                item = root / rt.MM_STATE / "pending.empty"
                put(item, b"", 0o600)
                before = record(root)
                with self.assertRaisesRegex(p.Refused, "mm-transition-pending"):
                    choose(root, boot, raw)
                self.assertEqual(record(root), before)
                item.rename(item.with_name("done.1"))
                choose(root, boot, raw)
                def during(*args):
                    put(item, b"", 0o600)
                    return (1, 1)
                if not use_native:
                    put(item, b"", 0o600)
                with self.assertRaisesRegex(p.Refused, "mm-transition-pending"):
                    dispatch.command(rt, root, OWNER, generation_check=during)
                self.assertTrue(item.is_file())

    def test_next_boot_transaction_and_rollback_state(self):
        with laboratory() as (root, boot, package, pins):
            older = option("package", package, None, ofono=True, adapter=pins["package-ofono"])
            choose(root, boot, older)
            put(root / rt.PREFERENCE, older, 0o600)
            before = record(root / "run")
            state = record(root / "var")
            new = option("package", package, pins["package"])
            plan = p.canonical(nb.execute(root, OWNER, boot, "package", previous=p.digest(older),
                                          request=new, version=VERSION))
            def review(action, document):
                return nb.execute(root, OWNER, boot, action, input_bytes=document,
                                  digest=p.digest(document))
            status = root / "var/lib/dpkg/status"
            saved = status.read_bytes()
            put(status, saved.replace(p.MM_PACKAGE.encode(), b"incomplete"))
            with self.assertRaises(p.Refused):
                review("apply", plan)
            self.assertEqual((root / rt.PREFERENCE).read_bytes(), older)
            put(status, saved)
            state = record(root / "var")
            self.assertEqual(review("apply", plan)["pending"]["mm_native_sha256"], pins["package"])
            undo = p.canonical(review("restore", plan))
            review("apply", undo)
            self.assertEqual((root / rt.PREFERENCE).read_bytes(), older)
            self.assertEqual(before, record(root / "run"))
            self.assertEqual(state, record(root / "var"))

    def test_active_manager_rollback_needs_retirement_and_clean_journal(self):
        with laboratory() as (root, boot, package, pins):
            raw = option("package", package, pins["package"])
            choose(root, boot, raw)
            put(root / rt.PREFERENCE, raw, 0o600)
            def plan():
                return nb.execute(root, OWNER, boot, "boot", previous=p.digest(raw),
                                  request=option("boot", package, None, ofono=True,
                                                 adapter=pins["boot-ofono"]))
            with self.assertRaisesRegex(p.Refused, "cannot-check-mm-retirement"):
                plan()
            with patch.object(nb, "mm_stopped") as stopped:
                approved = p.canonical(plan())
                self.assertEqual(stopped.call_count, 1)
                put(root / rt.MM_STATE / "pending.", b"", 0o600)
                with self.assertRaisesRegex(p.Refused, "mm-transition-pending"):
                    nb.execute(root, OWNER, boot, "apply", input_bytes=approved, digest=p.digest(approved))
                self.assertEqual((root / rt.PREFERENCE).read_bytes(), raw)


if __name__ == "__main__":
    unittest.main()
