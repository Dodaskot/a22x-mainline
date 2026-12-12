#!/usr/bin/env python3
"""Exercise the packaged IMS libraries in a temporary directory, using synthetic data only."""
import contextlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT / 'build'))
from assemble import assemble
from media import media


def main():
    if not sys.flags.isolated:
        os.execv(sys.executable, [sys.executable, '-IB', str(Path(__file__).resolve())])
    profile = media()
    profile.update(mno_by_plmn={}, voice_by_plmn={})
    with tempfile.TemporaryDirectory() as temp:
        target = Path(temp) / 'volte'
        manifest = assemble(target, json.dumps(profile).encode())
        sys.path.insert(0, str(target))
        os.environ.pop('D13_VOLTE_DIR', None)
        with contextlib.chdir(temp), contextlib.redirect_stdout(io.StringIO()):
            suite = unittest.defaultTestLoader.discover(str(ROOT / 'tests'))
            result = unittest.TextTestRunner().run(suite)
        for name in manifest:
            if name.endswith('.py'):
                mod = sys.modules.get(name[:-3])
                if mod and Path(mod.__file__).resolve() != target / name:
                    raise RuntimeError('Test imported code from an unexpected path')
        return int(not result.wasSuccessful() or not result.testsRun or bool(result.skipped))


if __name__ == '__main__':
    sys.exit(main())
