# SPDX-License-Identifier: GPL-2.0-or-later
"""Check the passive D18/KICK contract without starting the resolver or the watchdog."""
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import userspace_rust12 as release
from userspace_rust12 import p


def source(digest):
    return f"""
raise AssertionError("the packager must not execute D18")
def _notification_command(entry, root, owner=0, *, modes=False):
    if modes:
        if record["sha256"] != "{digest}":
            return ()
        return command + ("--preferred-modes",)
""".encode()


class Binding(unittest.TestCase):
    def test_match_exact_bytes(self):
        image = b"synthetic immutable KICK"
        daemon = source(p.digest(image))
        release.verify_planner(daemon, image)
        with self.assertRaisesRegex(p.Refused, "wrong-planner-binding"):
            release.verify_planner(daemon, image + b"!")

    def test_comment_cannot_hide_a_stale_guard(self):
        image = b"synthetic next KICK"
        current = p.digest(image).encode()
        stale = source(release.previous.WATCHDOG)
        self.assertNotEqual(release.previous.WATCHDOG, release.WATCHDOG)
        for decoy in (b"# " + current, b"copy = '" + current + b"'"):
            with self.assertRaisesRegex(p.Refused, "wrong-planner-binding"):
                release.verify_planner(stale + decoy, image)

    def test_missing_duplicate_or_ineffective_guard(self):
        image = b"synthetic KICK"
        good = source(p.digest(image))
        for bad in (b"", b"not python!", good + good, good.replace(b"!=", b"=="),
                    good.replace(b"return ()", b"pass"), good.replace(b"if modes:", b"if enabled:"),
                    good.replace(b"--preferred-modes", b"--unsupported")):
            with self.subTest(case=bad[:12]), self.assertRaises(p.Refused):
                release.verify_planner(bad, image)


if __name__ == "__main__":
    unittest.main()
