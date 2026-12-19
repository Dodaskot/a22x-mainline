# SPDX-License-Identifier: GPL-2.0-or-later
"""English apt-get simulation fixtures. No package manager, bus or device."""
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import apt_plan as plan
import debian_package as deb
import payload as p

VERSION = "0.2.0+fd128e7.1"
TARGET = deb.version(VERSION, "debian13")


def fixture(*, extra=None, old=None):
    rows = ["NOTE: This is only a simulation!", "Recommended packages:", "  modemmanager",
            f"{int(bool(old))} upgraded, {int(not old)+int(bool(extra))} newly installed, "
            "0 to remove and 0 not upgraded."]
    previous = f" [{old}]" if old else ""
    for action in ("Inst", "Conf"):
        if extra:
            rows.append(f"{action} {extra} (2.16-5 Debian:13.8/stable [arm64])")
        rows.append(f"{action} {deb.NAME}{previous if action == 'Inst' else ''} "
                    f"({TARGET} local-deb [arm64])")
    return "\n".join(rows) + "\n"


class Plans(unittest.TestCase):
    def test_adjacent_bundles_only(self):
        older, newer = deb.BUNDLE_VERSION, deb.BUNDLE9_VERSION
        old, new = (deb.version(v, "debian13") for v in (older, newer))
        upgrade = fixture(old=old).replace(TARGET, new)
        report = plan.review(upgrade, newer, candidate_only=True)
        self.assertEqual(report["previous_versions"], {deb.NAME: old})
        self.assertEqual(report["packages"], {deb.NAME: new})
        for wrong in (upgrade.replace(old, new), upgrade.replace(new, old),
                      upgrade.replace("local-deb", "Debian")):
            with self.subTest(wrong=wrong), self.assertRaises(p.Refused):
                plan.review(wrong, newer)
        rollback = ("The following packages will be DOWNGRADED:\n  a22x-modem-userspace\n"
                    "0 upgraded, 0 newly installed, 1 downgraded, 0 to remove and 0 not upgraded.\n"
                    f"Inst {deb.NAME} [{new}] ({old} local-deb [arm64])\n"
                    f"Conf {deb.NAME} ({old} local-deb [arm64])\n")
        restored = plan.review(rollback, older, rollback_from=newer, candidate_only=True)
        self.assertEqual(restored["packages"], {deb.NAME: old})
        self.assertEqual(restored["rollback_from"], new)
        with self.assertRaises(p.Refused):
            plan.review(rollback, older, candidate_only=True)
        for src, dst in ((newer, newer), (newer, "0.2.1+rust.7"), (older, newer)):
            with self.subTest(src=src, dst=dst), self.assertRaisesRegex(p.Refused, "wrong-rollback-pair"):
                plan.review(rollback, dst, rollback_from=src)

    def test_explicit_single_package_rollback(self):
        source, target = "0.2.1+rust.8", "0.2.1+rust.7"
        previous, destination = (deb.version(v, "debian13") for v in (source, target))
        valid = ("Reading package lists...\nBuilding dependency tree...\n"
                 "The following packages will be DOWNGRADED:\n  a22x-modem-userspace\n"
                 "0 upgraded, 0 newly installed, 1 downgraded, 0 to remove and 0 not upgraded.\n"
                 f"Inst {deb.NAME} [{previous}] ({destination} local-deb [arm64])\n"
                 f"Conf {deb.NAME} ({destination} local-deb [arm64])\n")
        for only in (False, True):
            report = plan.review(valid, target, rollback_from=source, candidate_only=only)
            self.assertEqual(report["packages"], {deb.NAME: destination})
            self.assertEqual(report["rollback_from"], previous)
        with self.assertRaises(p.Refused):
            plan.review(valid, target)
        misleading = valid.replace("DOWNGRADED", "upgraded").replace(
            "0 upgraded, 0 newly installed, 1 downgraded,", "1 upgraded, 0 newly installed,")
        with self.assertRaisesRegex(p.Refused, "explicit-rollback-required"):
            plan.review(misleading, target)
        for start, end in ((target, source), (source, "0.2.1+rust.6"), ("0.2.1+rust.9", target)):
            with self.assertRaisesRegex(p.Refused, "wrong-rollback-pair"):
                plan.review(valid, end, rollback_from=start)
        for bad in (valid + valid, valid.replace("1 downgraded", "2 downgraded"),
                    valid.replace("0 to remove", "1 to remove"), valid.replace("local-deb", "Debian"),
                    valid.replace(previous, "0.2.1+rust.8-3~debian13"),
                    valid.replace("arm64", "amd64"), valid.replace(destination, previous),
                    valid.replace("  a22x-modem-userspace", "  modemmanager"),
                    "Inst ofono (1 local-deb [arm64])\n" + valid, "  Remv ofono\n" + valid,
                    "  Purg\ta22x-modemd-native\n" + valid, "E: interrupted\n" + valid,
                    valid + "Purg ofono\n", valid.rstrip().rsplit("\n", 1)[0], fixture()):
            with self.subTest(plan=bad), self.assertRaises(p.Refused):
                plan.review(bad, target, rollback_from=source)

    def test_candidate_only_allows_fresh_or_upgrade(self):
        for old in (None, "0.2.0-3~debian13"):
            result = plan.review(fixture(old=old), VERSION, candidate_only=True)
            self.assertEqual(result["packages"], {deb.NAME: TARGET})
            self.assertEqual(result["previous_versions"], {deb.NAME: old} if old else {})

    def test_distro_dependencies_need_separate_review(self):
        raw = fixture(extra="python3-phonenumbers")
        self.assertIn("python3-phonenumbers", plan.review(raw, VERSION)["packages"])
        with self.assertRaisesRegex(p.Refused, "other-package-changes"):
            plan.review(raw, VERSION, candidate_only=True)

    def test_explicit_and_implicit_providers(self):
        for provider in ("modemmanager", "modemmanager:arm64", "ofono", "ofono:arm64"):
            with self.subTest(provider=provider), self.assertRaisesRegex(p.Refused, "competing-"):
                plan.review(fixture(extra=provider), VERSION)

    def test_malformed_wrong_source_or_removal(self):
        sample = fixture()
        for index, bad in enumerate((
                "", sample + sample, sample + "Remv modemmanager\n", sample + "Purg ofono\n",
                "E: failure\n" + sample, sample.replace("0 to remove", "1 to remove"),
                sample.replace("1 newly", "3 newly"), sample.replace("Conf", "Inst"),
                sample.replace("arm64", "amd64"), sample.replace("arm64", "all"),
                sample.replace("local-deb", "Debian:13.8/stable"),
                sample.replace(TARGET, "1:0.2.9"), sample.replace(deb.NAME, "other"),
                sample.rsplit("\nConf", 1)[0], sample.replace("Inst ", "Broken "),
                sample.replace("Inst ", "Inst other:arm64 (1 repo [all])\nInst "),
                sample.replace("Conf ", "Conf other [1] (2 repo [arm64])\nConf "))):
            with self.subTest(index=index), self.assertRaises(p.Refused):
                plan.review(bad, VERSION)


if __name__ == "__main__":
    unittest.main(verbosity=2)
