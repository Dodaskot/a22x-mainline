# SPDX-License-Identifier: GPL-2.0-or-later
"""Executable examples for a proposed selection, not a launcher or authorization API.

The only inputs are public files from this checkout, the contract and
generated values. No system paths, D-Bus or production runtime are accessed.
"""
import hashlib
import json
from pathlib import Path
import re
import unittest


PORTABLE = Path(__file__).resolve().parents[1]
DOC = (PORTABLE / "MM-NATIVE-CONTRACT.uk.md").read_text(encoding="utf-8")
COMPONENT, RECEIPT = [
    json.loads(text) for text in re.findall(r"~~~json\n(.*?)\n~~~", DOC, flags=re.DOTALL)
]
TARGET = "/run/a22x-selected/libexec/a22x-mm/a22x-modemd"
POLICY_SHA = "55584a2cb107c689d16b88a53c337d725855c4243c2f437ad4df127f11a95a49"
PREVIOUS_SHA = "00fc9247478c463aa13d73c60178ace35fe05887063b0a81ed9800e67c7b5cbf"
ORIGIN = {"boot": "/run/a22x", "package": "/usr/lib/a22x"}
DROPIN = "/run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf"
RAW = b"synthetic component only"
REFERENCE = PORTABLE.parent / "selector-native/src"
UNIT_EXAMPLE = "2c94f76cb85b6cff01702f6c805af5ec6ddaad7abe0f98077d4c10be56c92abf"
WRAPPER = b"ExecStart=/usr/bin/python3 -IB /run/a22x/libexec/a22x-runtime.py mm-exec"
VERSION = "0.0.0+synthetic"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def canonical(obj):
    return (json.dumps(obj, sort_keys=True, separators=(",", ":"), allow_nan=False)
            + "\n").encode("ascii")


def manifest():
    # Use one inert byte per file. These are JSON test vectors, never executable.
    names = (REFERENCE / "inventory-v2.txt").read_text(encoding="ascii").splitlines()
    requires = json.loads((REFERENCE / "requires-v2.json").read_bytes())
    return canonical({"schema": "a22x-userspace-v2", "version": VERSION, "requires": requires,
                      "files": {name: {"sha256": sha(b"x"), "size": 1} for name in names}})


MANIFEST = manifest()


def future_unit():
    old = (PORTABLE / "units/a22x-modemd.service").read_bytes()
    model = re.sub(rb"(?m)^ExecStart=.*$", WRAPPER, old)
    return model.replace(b"Restart=on-failure\n", b"Restart=no\n").replace(b"RestartSec=3\n", b"")


def descriptor():
    return canonical({
        **COMPONENT,
        "files": {"a22x-modemd": {"sha256": sha(RAW), "size": len(RAW)}},
        "source_commit": "a" * 40,
        "cargo_lock_sha256": sha(b"synthetic lock"),
    })


def receipt(source):
    return canonical({
        **RECEIPT,
        "manifest_sha256": sha(MANIFEST),
        "mm_native_sha256": sha(descriptor()),
        "source": source, "origin": ORIGIN[source], "reason": source + "-selected",
        "version": VERSION,
    })


def example(source="package"):
    body = receipt(source)
    return dict(source=source, receipt_bytes=body, lock=sha(body).encode("ascii"),
                marker=b"1\n", elf=RAW, desc=descriptor(), base=MANIFEST,
                selected=sha(descriptor()), restart="no", drops=(DROPIN,), pending=(),
                current="9007199254740993", other="9007199254740993", cli="9007199254740993")


def model(*, source, receipt_bytes, lock, marker, elf, desc, base, selected, restart,
          drops, pending, current, other, cli):
    """Pure synthetic decision. No file I/O, system services or command construction."""
    return (
        source in ORIGIN and receipt_bytes == receipt(source)
        and lock == sha(receipt_bytes).encode("ascii")
        and marker == b"1\n" and selected == sha(desc) and desc == descriptor()
        and sha(base) == sha(MANIFEST) and sha(elf) == sha(RAW)
        and restart == "no" and drops == (DROPIN,)
        and pending is not None and not any(name.startswith("pending.") for name in pending)
        and type(cli) is str and re.fullmatch(r"[1-9][0-9]{0,19}", cli) is not None
        and int(cli) < (1 << 64) - 1 and current == other == cli
    )


class NativeContract(unittest.TestCase):
    def test_existing_service_and_policy_unchanged(self):
        old = (PORTABLE / "units/a22x-modemd.service").read_bytes()
        self.assertEqual(sha(old), PREVIOUS_SHA)
        self.assertIn(b"\nType=dbus\nBusName=org.freedesktop.ModemManager1\n", old)
        self.assertIn(b"\nRestart=on-failure\n", old)
        self.assertEqual(sha((PORTABLE / "policy/a22x-modemd.conf").read_bytes()), POLICY_SHA)
        for text in PREVIOUS_SHA, POLICY_SHA, DROPIN:
            self.assertIn(text, DOC)

    def test_single_future_service_projection(self):
        projected = future_unit()
        self.assertEqual(sha(projected), UNIT_EXAMPLE)
        self.assertEqual(projected.count(b"BusName="), 1)
        self.assertIn(b"\nType=dbus\nBusName=org.freedesktop.ModemManager1\n", projected)
        self.assertIn(b"\nRestart=no\n", projected)
        self.assertIn(b"\nRestartPreventExitStatus=73\n", projected)
        self.assertNotIn(b"RestartSec=", projected)
        self.assertEqual(projected.count(b"ExecStart="), 1)
        self.assertIn(WRAPPER, projected)
        self.assertEqual(len(json.loads(MANIFEST)["files"]), 34)
        self.assertLessEqual(len(MANIFEST), 32768)

    def test_exact_keys_and_provenance(self):
        self.assertEqual(set(RECEIPT), {
            "entry", "manifest_sha256", "mm_component", "mm_native_sha256", "ofono", "origin",
            "reason", "root", "schema", "source", "state", "state_schema", "uapi",
            "userspace_schema", "version",
        })
        self.assertEqual(RECEIPT["entry"], TARGET)
        self.assertIs(RECEIPT["ofono"], False)
        self.assertEqual(RECEIPT["mm_component"], "a22x-mm-component-v1")
        self.assertEqual(COMPONENT["schema"], RECEIPT["mm_component"])
        self.assertEqual(COMPONENT["entry"], TARGET.rsplit("/", 1)[1])
        self.assertEqual(COMPONENT["component"], "a22x-modemd-native")
        self.assertIs(COMPONENT["automatic_activation"], False)
        self.assertEqual(COMPONENT["version"], "0.1.0")
        self.assertEqual(COMPONENT["requires"], {
            "explicit_selection": True, "only_provider": "org.freedesktop.ModemManager1",
            "run_ns": "u64-decimal", "selection": "a22x-selection-v2",
            "userspace": "a22x-userspace-v2",
        })
        for source in ORIGIN:
            values = example(source)
            self.assertTrue(model(**values))
            self.assertLessEqual(len(values["desc"]), 4096)
            self.assertLessEqual(len(values["receipt_bytes"]), 2048)
            self.assertEqual(len(values["lock"]), 64)

    def test_incomplete_or_conflicting_proofs(self):
        values = example()
        for key, changed in (
            ("elf", b""), ("selected", None), ("source", "boot"), ("source", "other"),
            ("desc", descriptor().rstrip()), ("marker", b""), ("marker", b"1"),
            ("marker", b"1\r\n"), ("marker", b"1\n\n"), ("base", b""),
            ("lock", values["lock"] + b"\n"), ("lock", sha(MANIFEST).encode()),
            ("restart", "on-failure"), ("drops", ()), ("drops", (DROPIN, "other")),
            ("pending", None), ("pending", ("pending.",)), ("pending", ("pending.empty",)),
        ):
            with self.subTest(key=key, changed=changed):
                self.assertFalse(model(**{**values, key: changed}))
        self.assertTrue(model(**{**values, "pending": ("done.1",)}))

    def test_rehashed_receipt_cannot_mix_providers_or_override_a_path(self):
        values = example()
        orig = values["receipt_bytes"]
        base = json.loads(orig)
        for obj in ({"ofono": True}, {"ofono_native_sha256": sha(b"o")},
                    {"entry": "/usr/lib/a22x/libexec/a22x-mm/a22x-modemd"},
                    {"origin": ORIGIN["boot"]}, {"schema": "a22x-selection-v1"},
                    {"mm_native_sha256": sha(RAW)}, {"run_ns": 10}):
            body = canonical({**base, **obj})
            self.assertFalse(model(**{**values, "receipt_bytes": body, "lock": sha(body).encode()}))
        for body in orig.rstrip(), b'{"ofono":false,' + orig[1:], b" " + orig:
            self.assertFalse(model(**{**values, "receipt_bytes": body, "lock": sha(body).encode()}))

    def test_generation_is_full_unsigned_decimal(self):
        for number in ("1", "9007199254740993", "18446744073709551614"):
            self.assertTrue(model(**{**example(), "current": number, "other": number, "cli": number}))
        for invalid in ("", "0", "00", "01", " 1", "1\n", "+1", "-1", "1.0", "1e9", "١",
                        "18446744073709551615", "18446744073709551616", "1" * 100, 1, None):
            self.assertFalse(model(**{**example(), "current": invalid, "other": invalid, "cli": invalid}))
        values = example()
        for delta in 1, (1 << 32) * 1_000_000:
            old = int(values["cli"])
            self.assertEqual((old // 1_000_000) % (1 << 32),
                             ((old + delta) // 1_000_000) % (1 << 32))
            for key in ("current", "other", "cli"):
                self.assertFalse(model(**{**values, key: str(old + delta)}))


if __name__ == "__main__":
    unittest.main()
