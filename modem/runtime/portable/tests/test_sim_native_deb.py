# SPDX-License-Identifier: GPL-2.0-or-later
"""SIM archive tests on public or synthetic inputs. Never invoke the collector."""
from pathlib import Path
import shutil
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import integrated_deb as integrated
import sim_native_deb as sim
from test_debian_update import OWNER, deb, p, put, record

ARCHIVES = None
RETIRED = "24af808d776f167396ae29c5e11e89e12ede66236944c0707a57992daee65c35"
TRUSTED = "f42c38edad608c39d0194b9ead057320102a426dcd49629a830a3ee3ac8c6ff1"
RUNTIME = "dabf4ce86853c87858b31a3360b9018b4804da9324ca4e7f1175ab24d232e9b6"
OFONO = "3bb2e91529293ab9f676761c3241803c5d4335a289fecc8fa3b5926346ab3540"


class PublicContract(unittest.TestCase):
    def test_pins_and_passive_paths(self):
        self.assertEqual(sim.PINS[sim.BINARY], TRUSTED)
        self.assertNotEqual(sim.PINS[sim.BINARY], RETIRED)
        self.assertEqual(sim.VERSION, "0.1.1")
        self.assertEqual(sim.RELEASE, "0.1.1-1~debian13")
        self.assertFalse(sim.ROOT.is_relative_to(deb.PREFIX))
        self.assertEqual(sim.ROOT / sim.BINARY,
                         Path("usr/lib/a22x-sim-native/0.1.1/a22x-sim"))
        self.assertEqual(sim.DEPENDS, ("libc6 (>= 2.34)", "libgcc-s1 (>= 4.2)"))
        self.assertTrue(set(sim.DEPENDS) <= set(deb.NATIVE_DEPENDENCIES))

    def test_unknown_elf_is_rejected(self):
        with self.assertRaisesRegex(p.Refused, "wrong-sim-digest"):
            sim.check_binary(b"not the approved ARM64 executable")
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            for name in sim.PINS:
                put(root / "inputs" / name, b"wrong")
            with self.assertRaisesRegex(p.Refused, "wrong-sim-input"):
                sim.package(root / "inputs", root / "new", owner=OWNER, create=True)
            self.assertFalse((root / "new").exists())


class ReviewedArtifacts(unittest.TestCase):
    def setUp(self):
        if ARCHIVES is None:
            self.skipTest("pass --archives SIM_INPUTS SIM_EXTRACT BASE PRIOR CURRENT")
        self.inputs, self.component, self.base, self.prior, self.current = ARCHIVES

    def test_portable_component(self):
        result = sim.package(self.inputs, self.component, owner=OWNER)
        self.assertFalse(result["automatic_activation"])
        self.assertEqual(result["files"], 4)
        manifest = p.decode((self.component / sim.MANIFEST).read_bytes())
        self.assertEqual(manifest["files"][sim.BINARY]["sha256"], TRUSTED)
        self.assertIsNone(manifest["physical_card_confirmation"])
        self.assertEqual(manifest["payload_path"], p.SIM)
        self.assertFalse(manifest["automatic_activation"])
        self.assertEqual(manifest["source_commit"], sim.SOURCE)
        self.assertEqual(manifest["version"], "0.1.1")

    def test_integrated_inventory(self):
        name = deb.check(self.current, RUNTIME, "debian13", owner=OWNER,
                         ofono_native_sha256=OFONO)
        self.assertEqual(name, "a22x-modem-userspace_0.2.1+rust.2-4~debian13_arm64.deb")
        base = p.verify(self.base / deb.PREFIX, integrated.BASE, owner=OWNER)
        current = p.verify(self.current / deb.PREFIX, RUNTIME, owner=OWNER)
        self.assertEqual(len(current.files), 35)
        self.assertEqual({k for k in current.files if current.files[k] != base.files[k]}, {p.SIM})
        self.assertEqual(current.files[p.SIM], (self.component / sim.ROOT / sim.BINARY).read_bytes())
        changes = {name for name in deb.data_modes(deb.NATIVE_DOCUMENTS, native=True)
                   if (self.current / name).read_bytes() != (self.prior / name).read_bytes()}
        self.assertEqual(changes, {deb.PREFIX / p.SIM, deb.PREFIX / p.MANIFEST})

    def test_previous_binary_not_reintroduced(self):
        old = self.prior / deb.PREFIX / p.SIM
        self.assertEqual(p.digest(old.read_bytes()), RETIRED)
        with tempfile.TemporaryDirectory() as work:
            output = Path(work) / "new"
            with self.assertRaisesRegex(p.Refused, "wrong-sim-digest"):
                integrated.stage(self.base, old, RETIRED, self.inputs, output, owner=OWNER)
            self.assertFalse(output.exists())

    def test_modified_control_and_package_hooks_are_refused(self):
        for path in ("DEBIAN/postinst", "DEBIAN/control", "usr/bin/a22x-sim",
                     "usr/lib/systemd/system/a22x-sim.service", sim.MANIFEST, sim.ROOT / sim.BINARY):
            with self.subTest(path=path), tempfile.TemporaryDirectory() as work:
                target = Path(work) / "review"
                shutil.copytree(self.component, target)
                put(target / path, b"changed")
                with self.assertRaises(p.Refused):
                    sim.package(self.inputs, target, owner=OWNER)

    def test_inputs_and_overwrite(self):
        for path in sim.PINS:
            with self.subTest(path=path), tempfile.TemporaryDirectory() as work:
                inputs = Path(work) / "input"
                shutil.copytree(self.inputs, inputs)
                put(inputs / path, b"changed")
                with self.assertRaisesRegex(p.Refused, "wrong-sim-input"):
                    sim.package(inputs, self.component, owner=OWNER)
        with tempfile.TemporaryDirectory() as work:
            target = Path(work) / "stage"
            sim.package(self.inputs, target, owner=OWNER, create=True)
            before = record(target)
            with self.assertRaises(FileExistsError):
                sim.package(self.inputs, target, owner=OWNER, create=True)
            self.assertEqual(before, record(target))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--archives"]:
        if len(sys.argv) != 7:
            raise SystemExit("--archives SIM_INPUTS SIM_EXTRACT BASE PRIOR CURRENT")
        ARCHIVES = tuple(Path(value) for value in sys.argv[2:])
        del sys.argv[1:]
    unittest.main()
