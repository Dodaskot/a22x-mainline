# SPDX-License-Identifier: GPL-2.0-or-later
"""Synthetic systemd manager replies and descriptors. No host services."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from dataclasses import replace

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import payload as p
import runtime as rt
import build_boot as builder

DESC = (b"[D-BUS Service]\nName=org.freedesktop.ModemManager1\n"
        b"Exec=/usr/sbin/ModemManager\nUser=root\n"
        b"SystemdService=dbus-org.freedesktop.ModemManager1.service\n")
MAIN = rt.PROVIDERS[rt.MM]
ALIAS = rt.MM_ALIAS
SYSTEMD = "/etc/systemd/system/"


def put(path, data, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    path.chmod(mode)


class Activation(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.owner = os.geteuid()
        self.mask = self.root / "etc/systemd/system" / MAIN
        self.mask.parent.mkdir(parents=True)
        self.mask.symlink_to("/dev/null")
        self.alias = self.mask.with_name(ALIAS)
        self.service = self.root / "usr/share/dbus-1/system-services" / (rt.MM + ".service")
        put(self.service, DESC)
        self.mock = patch.object(rt, "DEBIAN_MM", p.digest(DESC))
        self.mock.start()
        self.addCleanup(self.mock.stop)

    def verify(self, name=rt.MM):
        return rt.stock_files(self.root, name, owner=self.owner)

    def test_mask_and_alias(self):
        expected = {MAIN: SYSTEMD + MAIN, ALIAS: ""}
        self.assertEqual(self.verify(), (ALIAS, expected))
        self.alias.symlink_to("/dev/null")
        self.assertEqual(self.verify(), (ALIAS, {MAIN: SYSTEMD + MAIN, ALIAS: SYSTEMD + ALIAS}))
        self.mask.unlink()
        with self.assertRaises(p.Refused):
            self.verify()

    def test_wrong_or_launchable_alias(self):
        for folder in rt.UNIT_DIRS:
            alias = self.root / folder / ALIAS
            put(alias, b"[Service]\nExecStart=/bin/false\n")
            with self.assertRaisesRegex(p.Refused, "stock-unit-" + ALIAS):
                self.verify()
            alias.unlink()
        for target in (MAIN, "/usr/lib/systemd/system/" + MAIN, "../dev/null"):
            self.alias.symlink_to(target)
            with self.assertRaises(p.Refused):
                self.verify()
            self.alias.unlink()
        self.mask.parent.chmod(0o777)
        with self.assertRaises(p.Refused):
            self.verify()

    def test_descriptor_fields_even_after_repin(self):
        for raw in (DESC.replace(b"Name=org.freedesktop.ModemManager1", b"Name=org.ofono"),
                    DESC.replace(b"/usr/sbin/ModemManager", b"/bin/false"),
                    DESC.replace(b"User=root", b"User=messagebus"),
                    DESC.replace(ALIAS.encode(), MAIN.encode()), DESC + b"Name=org.ofono\n",
                    DESC + b"SystemdService=another.service\n", DESC.replace(b"User=root\n", b""),
                    DESC.replace(b"[D-BUS Service]", b"[Service]")):
            put(self.service, raw)
            with patch.object(rt, "DEBIAN_MM", p.digest(raw)), self.assertRaises(p.Refused):
                self.verify()

    def test_unqualified_and_shadowed_descriptors(self):
        put(self.service, b"# different distribution\n" + DESC)
        with self.assertRaises(p.Refused):
            self.verify()
        put(self.service, DESC)
        for directory in rt.ACTIVATION_DIRS:
            duplicate = self.root / directory / self.service.name
            if duplicate == self.service:
                continue
            put(duplicate, DESC)
            with self.assertRaises(p.Refused):
                self.verify()
            duplicate.unlink()
        self.service.unlink()
        self.service.symlink_to("missing")
        with self.assertRaises(p.Refused):
            self.verify()

    def test_wrong_live_states(self):
        replies = {MAIN: ("masked", "inactive", SYSTEMD + MAIN, ""),
                   ALIAS: ("not-found", "inactive", "", "")}
        def verify():
            return rt.stock_units(self.root, rt.MM, owner=self.owner)
        with patch.object(rt, "unit_fields", side_effect=lambda n, *fields: replies[n]):
            self.assertEqual(verify(), (ALIAS, "masked"))
            for name in (MAIN, ALIAS):
                original = replies[name]
                for pos, value in ((0, "loaded"), (1, "active"), (1, "activating"),
                                   (1, "failed"), (2, "/etc/other.service"), (3, "/etc/override.conf")):
                    replies[name] = original[:pos] + (value,) + original[pos+1:]
                    with self.assertRaises(p.Refused):
                        verify()
                replies[name] = original
            self.alias.symlink_to("/dev/null")
            with self.assertRaises(p.Refused):
                verify()
            replies[ALIAS] = ("masked", "inactive", SYSTEMD + ALIAS, "")
            self.assertEqual(verify(), (ALIAS, "masked"))

    def test_live_bus_is_systemd_managed(self):
        executable = self.root / "usr/bin/dbus-daemon"
        proc = self.root / "proc/231"
        proc.mkdir(parents=True)
        put(executable, b"synthetic test binary", 0o755)
        (proc / "exe").symlink_to(executable)
        args = (b"/usr/bin/dbus-daemon\0--system\0--address=systemd:\0--nofork\0"
                b"--nopidfile\0--systemd-activation\0--syslog-only\0")
        put(proc / "cmdline", args)
        reply = ("loaded", "active", "231", "notify", "/usr/lib/systemd/system/dbus.service", "")
        def verify(pid=231, manager=1):
            rt.system_bus_activation(self.root, pid, manager, owner=self.owner)
        with patch.object(rt, "unit_fields", return_value=reply):
            verify()
            for pid, manager in ((231, 2), (232, 1), (0, 1)):
                with self.assertRaises(p.Refused):
                    verify(pid, manager)
            for raw in (args.replace(b"--systemd-activation\0", b""), args.replace(b"--system\0", b"--session\0"),
                        args.replace(b"=systemd:", b"=unix:path=/tmp/other"), args + b"--other\0",
                        args + b"--system\0", args[:-1], bytes(1025)):
                put(proc / "cmdline", raw)
                with self.assertRaises(p.Refused):
                    verify()
        put(proc / "cmdline", args)
        for pos, value in enumerate(("masked", "failed", "1", "simple", "/etc/dbus.service", "/etc/extra.conf")):
            changed = reply[:pos] + (value,) + reply[pos+1:]
            with patch.object(rt, "unit_fields", side_effect=[reply, changed]), self.assertRaises(p.Refused):
                verify()
        (proc / "exe").unlink()
        (proc / "exe").symlink_to(proc / "cmdline")
        with patch.object(rt, "unit_fields", return_value=reply), self.assertRaises(p.Refused):
            verify()


class Layout(unittest.TestCase):
    def test_units_and_dropins(self):
        rows = [(n, "loaded", "/run/systemd/system/" + n, rt.expected_dropins(n))
                for n in rt.CHECKED_UNITS]
        with patch.object(rt, "unit_records", return_value=rows):
            rt.check_layout()
            for i, original in enumerate(rows):
                for pos, field in ((1, "bad-setting"), (2, SYSTEMD + original[0]),
                                   (3, "/etc/other.conf")):
                    rows[i] = original[:pos] + (field,) + original[pos+1:]
                    with self.assertRaises(p.Refused):
                        rt.check_layout()
                rows[i] = original
            rows.pop()
            with self.assertRaises(p.Refused):
                rt.check_layout()

    def test_manager_output(self):
        names = ("first", "second")
        fields = ("Id", "DropInPaths")
        output = b"Id=first\nDropInPaths=\n\nId=second\nDropInPaths=/file\n"
        def records(data, status=0):
            answer = subprocess.CompletedProcess([], status, stdout=data)
            with patch.object(rt.subprocess, "run", return_value=answer):
                return list(rt.unit_records(names, *fields))
        self.assertEqual(records(output), [("first", ""), ("second", "/file")])
        for raw in (output + b"Id=third\n", output.replace(b"Id=first\n", b""),
                    output.replace(b"\n\n", b"\n"), output.replace(b"Id=second", b"Other=second")):
            with self.assertRaises(p.Refused):
                records(raw)
        with self.assertRaises(p.Refused):
            records(output, 1)

    def test_conditions_cover_boot_companions(self):
        tree = {builder.UNIT + name: None for name in rt.CHECKED_UNITS}
        builder.install_conditions(tree)
        layout = tree[builder.RUN + "libexec/a22x-layout"].data
        self.assertIn(b"/usr/bin/systemctl show ", layout)
        self.assertNotIn(b"python", layout)
        self.assertNotIn(b"eval", layout)
        for name in rt.CONDITIONAL:
            condition = tree[builder.UNIT + name + ".d/" + rt.CONDITION]
            self.assertIn(b"ExecCondition=/bin/sh /run/a22x/libexec/a22x-layout %n", condition.data)
            self.assertIn(rt.expected_dropins(name).encode(), layout)
        del tree[builder.UNIT + "a22x-sram.service"]
        with self.assertRaises(p.Refused):
            builder.install_conditions(tree)


class Rollback(unittest.TestCase):
    def test_only_qualified_platform_changes(self):
        baseline = builder.Boot(bytes(2048), b"kernel", b"rd", b"dtb")
        header = bytearray(baseline.header)
        header[16:20], header[576:608] = b"size", b"p" * 32
        candidate = replace(baseline, header=bytes(header), ramdisk=b"updated")
        tree = {}
        for name in (rt.GUARD, rt.BINDING, rt.KERNEL_SET, *p.MEDIA, "conn/bt_addr",
                     "lib/a22x-modem/runtime.params", "lib/a22x-modem/c19_pair.so",
                     rt.GROUP + "/runtime.ko", rt.GROUP + "/runtime-good.ko", "extra/other.ko"):
            builder.add(tree, builder.RUN + name, b"synthetic " + name.encode())
        contract = dict(release=rt.COMPATIBLE, build=rt.BUILD, uapi=p.ABI)
        builder.add(tree, rt.PLATFORM, p.canonical(contract))
        pins = builder.rollback_inputs(tree)

        def verify(image=candidate):
            return builder.verify_rollback_abi(baseline, image, pins, tree)

        self.assertEqual(verify()["identical_modules"], 3)
        for key in pins:
            original = tree[key]
            builder.add(tree, key, b"changed")
            with self.assertRaises(p.Refused):
                verify()
            tree[key] = original
        header[40] = 9
        for img in (replace(candidate, header=bytes(header)), replace(candidate, kernel=b"foreign"),
                    replace(candidate, dtb=b"foreign")):
            with self.assertRaises(p.Refused):
                verify(img)
        builder.add(tree, rt.PLATFORM, p.canonical(dict(contract, uapi="foreign")))
        with self.assertRaisesRegex(p.Refused, "changed-rollback-abi"):
            verify()


if __name__ == "__main__":
    unittest.main()
