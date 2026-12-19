# SPDX-License-Identifier: GPL-2.0-or-later
"""Synthetic, disposable roots only. Never load a target process or a bus."""
from importlib.util import module_from_spec, spec_from_file_location
import os
from pathlib import Path
import shutil
import stat
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE))
import bootformat as bf
import build_boot
import payload as p
import runtime as rt
import enrollment
from test_installed import install_image


def bridge():
    return b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + struct.pack("<HHIQ", 3, 183, 1, 987) + bytes(32)


def write(name, data, mode=0o644):
    name.parent.mkdir(parents=True, exist_ok=True)
    name.write_bytes(data)
    name.chmod(mode)


def image(root, version):
    for name in p.FILES:
        write(root/name, bridge() if name == p.BRIDGE else ("# " + name + " " + version).encode())
    data = p.assemble(root, version, owner=os.geteuid(), lint=True)
    write(root/p.MANIFEST, data.manifest)
    return p.digest(data.manifest)


def profile():
    return p.canonical({
        "call_info": "00<local>", "codec": "00"*35, "codec_nb": "00"*35,
        "dtmf": "00", "media_end": "00"*45+"<mno>", "media_reset": "00"*45+"<mno>",
        "media_tail": "00<mno>", "rtcp": "00", "rtcp_mt": "00",
        "data_profiles_v1": {}, "mno_by_plmn": {}, "ussi_by_plmn": {}, "voice_by_plmn": {}
    })


class Runtime(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.owner = os.geteuid()
        self.boot = self.root / rt.BOOT
        self.pkg = self.root / rt.PACKAGE
        self.active = self.root / rt.SELECTED
        self.boot_pin = image(self.boot, "1.0")
        self.pkg_pin = image(self.pkg, "1.1")
        self.media = dict.fromkeys(p.MEDIA, profile())
        self.choice = rt.Choice("package", False, self.pkg_pin)
        self.boot_choice = rt.Choice("boot", False)
        write(self.root / rt.DEFAULT, b'{"mode":"standalone","source":"boot","ofono":false}')
        for name in ("a22x-modemd.conf","a22x-ofono.conf"):
            write(self.boot/"share/dbus-1/system.d"/name, (HERE/"policy"/name).read_bytes())
        write(self.root / rt.ATTEMPTS, b"0", 0o600)
        write(self.root / "etc/a22x/data-sim", b"2\n", 0o600)
        write(self.root / "var/lib/a22x-sms/inbox/synthetic.sim2.hex", b"fixture", 0o600)
        self.saved = self.state()

    def state(self):
        return {name: (self.root/name).read_bytes() for name in (
            rt.ATTEMPTS, "etc/a22x/data-sim", "var/lib/a22x-sms/inbox/synthetic.sim2.hex")}

    def activate(self, options=None):
        return rt.snapshot(self.root, self.owner, self.boot_pin, self.media, options or self.choice)

    def test_explicit_choice(self):
        self.assertEqual(rt.choice(self.root,self.owner), self.boot_choice)
        write(self.root/rt.PREFERENCE, p.canonical({"mode":"standalone","source":"package",
            "ofono":False, "manifest_sha256":self.pkg_pin, "fallback":"refuse"}))
        self.assertEqual(rt.choice(self.root,self.owner), self.choice)
        for obj in (b"{}", b'{"mode":"standalone","source":"boot","ofono":1}',
                    b'{"mode":"standalone","source":"boot","ofono":false,"path":"/tmp"}',
                    b'{"mode":"standalone","source":"package","ofono":false}',
                    b'{"mode":"standalone","mode":"disabled"}', b'{"ofono":NaN}'):
            with self.subTest(obj=obj):
                write(self.root/rt.PREFERENCE,obj)
                with self.assertRaises(p.Refused):
                    rt.choice(self.root,self.owner)
        (self.root/rt.PREFERENCE).unlink()
        (self.root/rt.PREFERENCE).symlink_to(self.root/rt.DEFAULT)
        with self.assertRaises(p.Refused):
            rt.choice(self.root,self.owner)

    def test_absent_choice_stays_inactive(self):
        (self.root/rt.DEFAULT).unlink()
        with self.assertRaises(p.Refused):
            rt.choice(self.root,self.owner)
        self.assertFalse(self.active.exists())

    def test_atomic_snapshot_and_reboot_rollback(self):
        report = self.activate()
        self.assertEqual((report["source"], report["version"]), ("package", "1.1"))
        self.assertFalse((self.active/"ofono.enabled").exists())
        self.assertEqual((self.active/p.ENTRY).read_bytes(), (self.pkg/p.DAEMON).read_bytes())
        for media in p.MEDIA:
            self.assertEqual(stat.S_IMODE((self.active/media).stat().st_mode), 0o600)
        # Replace the package on disk mid-boot. The accepted snapshot must be unchanged.
        image(self.pkg, "1.2")
        self.assertEqual(rt.verify_snapshot(self.active,self.owner,self.media), report)
        with self.assertRaisesRegex(p.Refused, "already-selected"):
            self.activate(self.boot_choice)
        self.assertEqual(self.state(), self.saved)
        self.active.rename(self.root/"previous-volatile-snapshot")
        report = self.activate(rt.Choice("boot", True))
        self.assertEqual(report["source"], "boot")
        self.assertEqual(report["version"], "1.0")
        self.assertTrue((self.active/"ofono.enabled").exists())
        self.assertEqual(self.state(), self.saved)

    def test_missing_and_incomplete_package(self):
        (self.pkg/p.BRIDGE).unlink()
        with self.assertRaisesRegex(p.Refused,"missing-file"):
            self.activate()
        self.assertFalse(self.active.exists())
        report = self.activate(rt.Choice("package",False,self.pkg_pin,True))
        self.assertEqual(report["reason"],"package-refused-missing-file")
        self.assertEqual(report["source"], "boot")
        self.assertEqual(self.saved,self.state())

    def test_bad_boot_cannot_be_hidden_by_good_package(self):
        (self.boot/p.DAEMON).write_text("changed")
        with self.assertRaisesRegex(p.Refused,"payload-mismatch"):
            self.activate()

    def test_no_in_tree_release_or_profile_overlay(self):
        write(self.pkg/"lib/a22x-modem/kernel-16609/runtime.ko",b"bad-module")
        write(self.pkg/"lib/a22x-volte/media-stock.json",b"bad-profile")
        write(self.pkg/"lib/a22x-modem/hidden.py",b"hidden")
        self.activate()
        self.assertFalse((self.active/"lib/a22x-modem/kernel-16609/runtime.ko").exists())
        self.assertFalse((self.active/"lib/a22x-modem/hidden.py").exists())
        self.assertEqual((self.active/p.MEDIA[0]).read_bytes(),profile())

    def test_pin_and_abi(self):
        for name in ("uapi","state","board","arch"):
            obj = p.decode((self.boot/p.MANIFEST).read_bytes())
            obj["requires"][name] = "unknown"
            raw = p.canonical(obj)
            write(self.pkg/p.MANIFEST,raw)
            with self.assertRaisesRegex(p.Refused,"incompatible-runtime"):
                self.activate(rt.Choice("package", False, p.digest(raw)))
        with self.assertRaisesRegex(p.Refused,"manifest-digest"):
            self.activate()

    def test_elf_guard(self):
        for data in (b"", b"bad", bridge()[:18]+struct.pack("<H",62)+bridge()[20:]):
            with self.assertRaisesRegex(p.Refused, "wrong-bridge-elf"):
                p.check_bridge(data)

    def test_unsafe_input_nodes(self):
        helper=self.pkg/p.BRIDGE
        helper.unlink()
        helper.symlink_to(self.boot/p.BRIDGE)
        with self.assertRaises(p.Refused):
            self.activate()
        helper.unlink()
        helper.hardlink_to(self.boot/p.BRIDGE)
        with self.assertRaisesRegex(p.Refused,"aliased-file"):
            self.activate()
        helper.unlink()
        os.mkfifo(helper)
        with self.assertRaisesRegex(p.Refused,"untrusted-file"):
            self.activate()
        helper.unlink()
        write(helper,bridge(),0o666)
        with self.assertRaisesRegex(p.Refused,"untrusted-file"):
            self.activate()
        helper.chmod(0o644)
        helper.parent.chmod(0o777)
        with self.assertRaisesRegex(p.Refused,"untrusted-directory"):
            self.activate()
        for name in ("../escape", "/absolute", "a//b", "b/./c"):
            with self.assertRaises(p.Refused):
                p.read(self.pkg,name,owner=self.owner)

    def test_failure_does_not_publish(self):
        with patch.object(rt, "verify_snapshot", side_effect=p.Refused("interrupted")):
            with self.assertRaisesRegex(p.Refused,"interrupted"):
                self.activate()
        self.assertFalse(self.active.exists())
        self.assertFalse(list((self.root/"run").glob(".a22x-stage-*")))
        self.assertEqual(self.state(),self.saved)

    def test_snapshot_tampering(self):
        self.activate()
        (self.active/p.ENTRY).write_text("# changed")
        with self.assertRaisesRegex(p.Refused,"snapshot-mismatch"):
            rt.verify_snapshot(self.active,self.owner,self.media)

    def test_receipt_and_tree_tampering(self):
        self.activate()
        receipt = self.active / "selection.json"
        original = receipt.read_bytes()
        write(receipt, original.replace(b'"source":"package"', b'"source":"boot"'))
        with self.assertRaisesRegex(p.Refused, "selection-receipt"):
            rt.verify_snapshot(self.active, self.owner, self.media)
        write(receipt, original)
        write(self.active / "ofono.enabled", b"1\n")
        with self.assertRaisesRegex(p.Refused, "snapshot-extra"):
            rt.verify_snapshot(self.active, self.owner, self.media)
        (self.active / "ofono.enabled").unlink()
        (self.active / p.BRIDGE).chmod(0o644)
        with self.assertRaisesRegex(p.Refused, "snapshot-mismatch"):
            rt.verify_snapshot(self.active, self.owner, self.media)

    def test_parent_alias(self):
        real = self.root / "usr"
        dest = self.root / "relocated"
        real.rename(dest)
        real.symlink_to(dest)
        with self.assertRaisesRegex(p.Refused, "untrusted-directory"):
            self.activate()

    def test_offline_preference_update_and_rollback(self):
        shutil.rmtree(self.root / "run")
        (self.root / "run").mkdir()
        fd = os.open(self.root, enrollment.DIRECTORY)
        self.addCleanup(os.close, fd)
        def change(raw, old=None):
            return enrollment.set_next_boot(fd, raw, owner=self.owner, previous_sha256=old)
        request = p.canonical({"mode":"standalone","source":"package", "ofono":False,
                               "manifest_sha256":self.pkg_pin, "fallback":"refuse"})
        fallback = p.canonical({"mode":"standalone","source":"boot", "ofono":False})
        with self.assertRaisesRegex(p.Refused, "existing-device-state"):
            enrollment.seed_new_image(fd, owner=self.owner)
        with self.assertRaisesRegex(p.Refused, "manifest-digest"):
            change(request.replace(self.pkg_pin.encode(), b"0"*64))
        pin, old = change(request)
        self.assertIsNone(old)
        self.assertEqual(rt.choice(self.root,self.owner), self.choice)
        with self.assertRaisesRegex(p.Refused, "stale-choice"):
            change(fallback)
        with patch.object(os, "replace", side_effect=OSError("interrupted")):
            with self.assertRaises(OSError):
                change(fallback, pin)
        self.assertEqual(rt.choice(self.root,self.owner), self.choice)
        self.assertEqual(change(fallback, pin), (p.digest(fallback), request))
        self.assertEqual(rt.choice(self.root,self.owner), self.boot_choice)
        self.assertEqual(self.state(), self.saved)

    def test_seed_only_uninitialized_image(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            for name in ("etc", "run", "var/lib"):
                (root / name).mkdir(parents=True)
            fd = os.open(root, enrollment.DIRECTORY)
            self.addCleanup(os.close, fd)
            call = lambda: enrollment.seed_new_image(fd, owner=self.owner)
            write(root/"etc/machine-id", b"fixture")
            with self.assertRaisesRegex(p.Refused, "initialized-root"):
                call()
            write(root/"etc/machine-id", b"")
            (root/"run/systemd").mkdir()
            with self.assertRaisesRegex(p.Refused, "live-state"):
                call()
            (root/"run/systemd").rmdir()
            call()
            self.assertEqual(p.read(root, rt.ATTEMPTS, private=True, owner=self.owner), b"0")
            counter = root / rt.ATTEMPTS
            write(counter, b"3", 0o600)
            with self.assertRaisesRegex(p.Refused, "existing-device-state"):
                call()
            self.assertEqual(counter.read_bytes(), b"3")
            counter.unlink()
            with self.assertRaisesRegex(p.Refused, "existing-device-state"):
                call()
            self.assertFalse(counter.exists())

    def test_loaded_module(self):
        d = self.root/rt.MODULE_PATH
        write(d/"initstate",b"live\n")
        write(d/"notes/.note.gnu.build-id",rt.MODULE_NOTE)
        rt.check_module(self.root)
        for b in (rt.MODULE_NOTE[16:],rt.MODULE_NOTE+bytes(1),rt.MODULE_NOTE[:-1]+bytes(1)):
            write(d/"notes/.note.gnu.build-id",b)
            with self.assertRaisesRegex(p.Refused,"wrong-loaded-module"):
                rt.check_module(self.root)

    def test_providers(self):
        for name in rt.PROVIDERS:
            rt.check_provider(name, "not-found", "inactive", False, False, False)
            rt.check_provider(name, "masked", "inactive", False, True, True)
            for args in (("masked","inactive",True,False,False),
                         ("loaded","inactive",False,False,False),
                         ("masked","active",False,False,False),
                         ("masked","inactive",False,True,False),
                         ("not-found","inactive",False,True,True)):
                with self.assertRaises(p.Refused):
                    rt.check_provider(name,*args)

    def test_guarded_provision(self):
        service = self.root/"usr/lib/systemd/system/ModemManager.service"
        write(service,b"[Service]")
        with self.assertRaisesRegex(p.Refused,"stock-unit"):
            rt.prepare(self.root,self.owner,self.choice)
        self.assertEqual(service.read_bytes(), b"[Service]")
        self.assertFalse((self.root/"etc/dbus-1").exists())
        service.unlink()
        rt.prepare(self.root,self.owner,self.choice)
        rt.prepare(self.root,self.owner,self.choice)
        self.assertTrue((self.root/"etc/dbus-1/system.d/a22x-modemd.conf").is_file())
        self.assertFalse((self.root/"etc/dbus-1/system.d/a22x-ofono.conf").exists())
        self.assertEqual(self.saved,self.state())
        # Preserve a host policy with different rules.
        f = self.root/"etc/dbus-1/system.d/a22x-ofono.conf"
        write(f,b"local-preexisting")
        with self.assertRaisesRegex(p.Refused,"different-bus-policy"):
            rt.prepare(self.root,self.owner,rt.Choice("boot",True))
        self.assertEqual(f.read_bytes(),b"local-preexisting")

    def test_counter_not_inferred(self):
        f = self.root/rt.ATTEMPTS
        for bad in (b"3",b"4",b"",b"01",b"00\n"):
            write(f,bad)
            with self.assertRaises(p.Refused):
                rt.prepare(self.root,self.owner,self.choice)
            self.assertEqual(f.read_bytes(),bad)
        f.unlink()
        with self.assertRaises(p.Refused):
            rt.prepare(self.root,self.owner,self.choice)
        self.assertFalse(f.exists())

    def test_private_platform(self):
        # No device reads and no real binding. Exercise all the other checks
        # on a synthetic test-only guard with its own immutable hash.
        table = p.canonical({"version":rt.BUILD,"release":rt.COMPATIBLE,
            "sha256":{"runtime.ko":rt.PRIMARY,"runtime-good.ko":rt.RESERVE}})
        local = {rt.GUARD:b"fixture-guard",rt.BINDING:b"fixture-local",rt.KERNEL_SET:table,**self.media}
        for name,b in local.items():
            write(self.boot/name,b,0o600)
        contract = p.canonical({"schema":"a22x-bound-platform-v1","release":rt.COMPATIBLE,
            "build":rt.BUILD,"uapi":p.ABI,"manifest_sha256":self.boot_pin,
            "local":{name:p.digest(b) for name,b in local.items()}})
        write(self.root/rt.PLATFORM,contract,0o600)
        kernel=(rt.COMPATIBLE,rt.BUILD)
        with self.assertRaisesRegex(p.Refused,"wrong-local-inventory"):
            rt.platform(self.root,self.owner,kernel)
        with patch.object(rt,"CHECK",p.digest(local[rt.GUARD])):
            self.assertEqual(rt.platform(self.root,self.owner,kernel),(self.boot_pin,self.media))
            with self.assertRaisesRegex(p.Refused,"unsupported-platform"):
                rt.platform(self.root,self.owner,(rt.COMPATIBLE,"#other"))
            write(self.boot/rt.BINDING,b"not-this-owner",0o600)
            with self.assertRaisesRegex(p.Refused,"local-integrity"):
                rt.platform(self.root,self.owner,kernel)


class BootCodec(unittest.TestCase):
    def test_deterministic_newc_and_path_validation(self):
        entries={"run":bf.Entry(0o40755), "run/app":bf.Entry(0o100755,b"abc")}
        raw=bf.pack_newc(entries)
        self.assertEqual(bf.unpack_newc(raw),entries)
        self.assertEqual(raw,bf.pack_newc(dict(reversed(list(entries.items())))))
        for b in (raw[:110],raw+b"x",raw.replace(b"run/app",b"../file")):
            with self.assertRaises(p.Refused):
                bf.unpack_newc(b)

    def test_unsupported_image(self):
        with self.assertRaisesRegex(p.Refused,"wrong-proto5"):
            build_boot.parse_proto(bytes(2048))

    def test_systemd_ownership(self):
        units=HERE/"units"
        template = rt.NATIVE_UNIT + ".in"
        self.assertEqual(set(rt.UNITS) | {template}, {f.name for f in units.iterdir()})
        self.assertNotIn(rt.NATIVE_UNIT, rt.UNITS)
        self.assertEqual(p.digest((units/template).read_bytes()), rt.NATIVE_UNITS[rt.NATIVE_UNIT])
        self.assertNotIn("[Install]", (units/template).read_text())
        for name in (*rt.UNITS, template):
            text=(units/name).read_text()
            self.assertNotIn("Conflicts=",text)
            self.assertNotIn("/usr/lib/a22x/",text)
            self.assertNotIn("/usr/local/",text)
        for name in ("a22x-modemd.service","a22x-ofono.service"):
            text=(units/name).read_text()
            self.assertIn("RestartPreventExitStatus=73",text)
            self.assertIn("Type=dbus",text)
            self.assertIn("A22X_RUNTIME=/run/a22x-selected",text)
        self.assertIn(rt.GUARD,(units/"a22x-binding.service").read_text())


class Watchdog(unittest.TestCase):
    def test_busy_or_unavailable(self):
        spec = spec_from_file_location("kick",build_boot.DEFAULT_SRC/"lib/a22x-modem/a22x-sim2-kick.py")
        mod=module_from_spec(spec)
        spec.loader.exec_module(mod)
        def get(obj,iface,key):
            if iface == ".Sms":
                return 3
            return {"State":1,"Calls":[],"Messages":["/synthetic"],"AccessTechnologies":0}[key]
        self.assertTrue(mod.idle(get))
        for kind,bad in (("Calls",["/call"]),("AccessTechnologies",1<<14),
                         ("Messages",["/"]*33),("State",2),("State",3)):
            with self.subTest(kind=kind,bad=bad):
                self.assertFalse(mod.idle(lambda o,i,k: bad if k==kind and i!=".Sms" else get(o,i,k)))
        for bad in (0,2,4,99):
            self.assertFalse(mod.idle(lambda o,i,k: bad if i==".Sms" else get(o,i,k)))
        with tempfile.TemporaryDirectory() as work:
            with patch.object(mod,"STAMP",Path(work)/"once"),patch.object(mod,"probe",return_value=True),                  patch.object(mod.subprocess,"run",side_effect=TimeoutError) as dispatch:
                with self.assertRaises(TimeoutError):
                    mod.main()
                mod.main()
                self.assertEqual(dispatch.call_count,1)


if __name__ == "__main__":
    unittest.main()
