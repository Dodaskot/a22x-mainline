# SPDX-License-Identifier: GPL-2.0-or-later
"""Build controls for pairing the optional Rust owner, no hardware or private inputs."""
from pathlib import Path
import stat
import sys
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE))
import bootformat as bf
import build_boot as b
import payload as p
import runtime as rt


class Pair(unittest.TestCase):
    def setUp(self):
        self.target = b.UNIT + rt.NATIVE_UNIT
        self.tree = {}
        self.python = b.UNIT + "a22x-ofono.service"
        b.add(self.tree, self.python, (HERE/"units/a22x-ofono.service").read_bytes())
        self.inputs = {p.NATIVE_BINARY: b"binary", p.NATIVE_MANIFEST: b"metadata"}

    def test_exact_unit_and_no_enable(self):
        b.install_pair(self.tree, self.inputs)
        self.assertEqual(len(self.tree), 6)
        self.assertEqual(self.tree[rt.NATIVE_READY].mode, stat.S_IFREG | 0o644)
        self.assertEqual(p.digest(self.tree[rt.NATIVE_READY].data), rt.NATIVE_READY_SHA256)
        self.assertIn(b"Type=exec\n", self.tree[self.target].data)
        self.assertNotIn(b"BusName=", self.tree[self.target].data)
        self.assertIn(b"BusName=org.ofono", self.tree[self.python].data)
        for k, v in self.inputs.items():
            f = self.tree[b.RUN + k]
            self.assertEqual(f.mode, stat.S_IFREG | p.mode(k))
            self.assertEqual(f.data, v)
        for name, pin in rt.NATIVE_UNITS.items():
            f = self.tree[b.UNIT + name]
            self.assertEqual(f.mode, stat.S_IFREG | 0o644)
            self.assertEqual(p.digest(f.data), pin)
        self.assertNotIn(b"[Install]", self.tree[self.target].data)
        self.assertFalse(any(stat.S_ISLNK(f.mode) for f in self.tree.values()))
        with self.assertRaisesRegex(p.Refused, "duplicate-component"):
            b.install_pair(self.tree, self.inputs)

    def test_cannot_inject_or_forget_component(self):
        for bad in ({}, {p.NATIVE_BINARY: b"b"}, {**self.inputs, "bin/extra": b"x"}):
            with self.assertRaisesRegex(p.Refused, "incomplete-component"):
                b.install_pair(self.tree, bad)

    def test_refuse_duplicate_readiness_path_or_unpinned_program(self):
        b.add(self.tree, rt.NATIVE_READY, b"extra")
        with self.assertRaisesRegex(p.Refused, "duplicate-component"):
            b.install_pair(self.tree, self.inputs)
        del self.tree[rt.NATIVE_READY]
        native = (HERE / "units" / (rt.NATIVE_UNIT + ".in")).read_bytes()
        with patch.object(p, "read", side_effect=[native, b"different"]):
            with self.assertRaisesRegex(p.Refused, "wrong-ofono-ready"):
                b.install_pair(self.tree, self.inputs)

    def test_duplicate_bus_name_refused_even_with_a_new_digest(self):
        native = (HERE / "units" / (rt.NATIVE_UNIT + ".in")).read_bytes()
        native = native.replace(b"Type=exec", b"Type=dbus\nBusName=org.ofono")
        with (patch.dict(rt.NATIVE_UNITS, {rt.NATIVE_UNIT: p.digest(native)}),
              patch.object(p, "read", return_value=native),
              self.assertRaisesRegex(p.Refused, "duplicate-bus-owner")):
            b.install_pair(self.tree, self.inputs)

    def test_refuse_activation_links_and_dropins(self):
        for name, item in (
                (self.target+".d/override.conf", bf.Entry(stat.S_IFREG|0o644)),
                (b.UNIT+"other.service", bf.Entry(stat.S_IFLNK|0o777, rt.NATIVE_UNIT.encode())),
                (b.UNIT+"multi-user.target.wants/"+rt.NATIVE_UNIT,
                 bf.Entry(stat.S_IFLNK|0o777, b"../"+rt.NATIVE_UNIT.encode()))):
            with self.subTest(name=name), self.assertRaisesRegex(p.Refused, "autostart-component"):
                b.install_pair({**self.tree, name: item}, self.inputs)

    def test_refuse_changed_owner_conditions(self):
        with patch.object(p, "read", return_value=b"[Unit]\n"):
            with self.assertRaisesRegex(p.Refused, "unqualified-owner-unit"):
                b.install_pair(self.tree.copy(), self.inputs)
        b.add(self.tree, self.python, b"[Unit]\n")
        with self.assertRaisesRegex(p.Refused, "unqualified-owner-unit"):
            b.install_pair(self.tree, self.inputs)

    def test_unknown_pair_or_component_refused(self):
        for version in (next(iter(b.PAIRS)), "unknown"):
            f = p.Payload(version, b"manifest", {})
            with (patch.object(p, "verify", return_value=f),
                  patch.object(b.common, "validate_runtime", return_value=f),
                  patch.object(p, "native_ofono", return_value=self.inputs),
                  self.assertRaisesRegex(p.Refused, "unknown-runtime-pair")):
                b.paired_payload(Path("/synthetic"), "0"*64, b.OFONO_011)

    def test_invalid_selection_rejected_before_composition(self):
        for enabled, pair in ((True, None), (False, (Path("/synthetic"), "x", "y"))):
            with self.assertRaisesRegex(p.Refused, "invalid-native-default"):
                b.compose({}, b.DEFAULT_SRC, enabled, pair=pair, native_default=True)
        with self.assertRaisesRegex(p.Refused, "mixed-sources"):
            b.compose({}, Path("/other"), True, pair=("x", "y", "z"))


if __name__ == "__main__":
    unittest.main()
