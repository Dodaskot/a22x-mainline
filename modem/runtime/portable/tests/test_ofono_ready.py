# SPDX-License-Identifier: GPL-2.0-or-later
"""Boot service declarations and process-bound readiness. No live bus."""
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import ofono_ready as helper
from test_integrated_deb import OWNER, p, providers, rt


class Readiness(unittest.TestCase):
    def test_exact_unit_pair(self):
        def service(name):
            lines = (HERE.parent / "units" / name).read_text().splitlines()
            start = lines.index("[Service]") + 1
            return [x for x in lines[start:] if x and not x.startswith("#")]
        python = service("a22x-ofono.service")
        native = service("a22x-ofono-native.service.in")
        self.assertEqual([x for x in python if x.startswith("Type=")], ["Type=dbus"])
        self.assertEqual([x for x in native if x.startswith("Type=")], ["Type=exec"])
        self.assertEqual([x for x in python if x.startswith("BusName=")], ["BusName=org.ofono"])
        self.assertFalse(any(x.startswith("BusName=") for x in native))
        self.assertEqual([x for x in native if x.startswith("ExecStartPost=")], [
            "ExecStartPost=/usr/bin/python3 -IB /" + rt.NATIVE_READY + " ${MAINPID}"])
        self.assertIn("Restart=no", native)
        self.assertNotIn("[Install]", native)

    def test_ready_file_integrity(self):
        with providers() as (root, _, _, _):
            self.assertTrue(rt.native_layout(root, OWNER))
            ready = root / rt.NATIVE_READY
            ready.write_bytes(b"unexpected helper")
            with self.assertRaisesRegex(p.Refused, "wrong-ofono-ready"):
                rt.native_layout(root, OWNER)
            ready.unlink()
            with self.assertRaises(p.Refused):
                rt.native_layout(root, OWNER)

    def test_bad_pid_or_missing_activation_marker_is_rejected_before_connection(self):
        with patch.object(helper, "bus_query", side_effect=AssertionError), \
             patch.object(helper, "regular", return_value=False), patch.object(helper.os, "geteuid", return_value=0):
            for args in ([], ["0"], ["1"], ["-1"], ["12", "13"], ["02"], ["99999999999"], ["12"]):
                with self.subTest(argv=args):
                    self.assertFalse(helper.main(args))

    def test_name_and_credentials(self):
        for error in (None, "no-owner", "changed", "different-pid", "different-uid", "uncommitted"):
            calls = []
            def query(method, name):
                calls.append((method, name))
                if method in ("NameHasOwner", "GetNameOwner"):
                    self.assertEqual(name, "org.ofono")
                else:
                    self.assertEqual(name, ":1.19")
                return {"NameHasOwner": error != "no-owner",
                        "GetNameOwner": ":1.20" if error == "changed" and len(calls) > 2 else ":1.19",
                        "GetConnectionUnixProcessID": 23 if error == "different-pid" else 24,
                        "GetConnectionUnixUser": 23456 if error == "different-uid" else 0}[method]
            with self.subTest(failure=error), patch.object(helper, "committed", return_value=error != "uncommitted"):
                self.assertEqual(helper.ready(24, query, timeout=0), error is None)
                if error is None:
                    self.assertEqual([x[0] for x in calls], [
                        "NameHasOwner", "GetNameOwner", "GetConnectionUnixProcessID",
                        "GetConnectionUnixUser", "GetNameOwner"])

    def test_only_initial_absence_permits_bounded_wait(self):
        replies = iter([False, True, ":1.19", 24, 0, ":1.19"])
        with patch.object(helper, "committed", return_value=True), patch.object(helper.time, "sleep") as pause:
            self.assertTrue(helper.ready(24, lambda *_: next(replies)))
            pause.assert_called_once_with(0.15)


if __name__ == "__main__":
    unittest.main()
