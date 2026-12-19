"""Verify snapshot isolation with a private temporary directory."""
import argparse
import tempfile
from pathlib import Path
from unittest.mock import patch

from reference import RELATIVE, SOURCES, Source, options, selection


def expect_failure(source):
    with patch("reference._execute", side_effect=AssertionError("unverified source executed")):
        try:
            source.modules()
        except RuntimeError as error:
            if "unqualified source" not in str(error):
                raise
            return
    raise AssertionError("an invalid package passed the fixture gate")


def main():
    source = selection(options(argparse.ArgumentParser()).parse_args())
    data = {rel: source.read(rel,digest) for rel,digest in source.files().values()}
    with tempfile.TemporaryDirectory(prefix="a22x-reference-") as directory:
        root = Path(directory)
        test = Source(source.name, root)
        for rel, contents in data.items():
            dest = root/RELATIVE/rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(contents)
        test.modules()
        for rel, contents in data.items():
            dest = root/RELATIVE/rel
            dest.write_bytes(contents + b"\n# modified\n")
            expect_failure(test)
            dest.write_bytes(contents)
        for other in set(SOURCES)-{source.name}:
            expect_failure(Source(other,root))
    print(source.name, "OFFLINE_PASS", len(data), "pinned source files")


if __name__ == "__main__":
    main()
