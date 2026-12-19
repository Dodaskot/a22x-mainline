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
