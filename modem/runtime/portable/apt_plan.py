#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Review successful LC_ALL=C apt-get -s output, Debian 13 ARM64 only.

Installer-side check. Never performs a transaction or accesses the system bus.
The caller still verifies the local archive, holds the installer lock and
reviews the listed dependency changes and any nonstandard provider.
"""
import argparse
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import debian_package as deb
import payload as p

SUMMARY = re.compile(
    r"(\d+) upgraded, (\d+) newly installed, 0 to remove and \d+ not upgraded\.")
ACTION = re.compile(
    r"(Inst|Conf) ([a-z0-9][a-z0-9+.-]*)(?::(arm64|all))?(?: \[([^\s\]]+)\])? "
    r"\(([^\s]+) ([^()\[\]]+) \[(all|arm64)\]\)")
STOCK = {"modemmanager", "ofono"}
RESTORE_TO = {deb.BUNDLE_VERSION: "0.2.1+rust.7", deb.BUNDLE9_VERSION: deb.BUNDLE_VERSION,
              deb.BUNDLE10_VERSION: deb.BUNDLE9_VERSION, deb.BUNDLE11_VERSION: deb.BUNDLE10_VERSION,
              deb.BUNDLE12_VERSION: deb.BUNDLE11_VERSION}
ROLLBACK_SUMMARY = re.compile(
    r"0 upgraded, 0 newly installed, 1 downgraded, 0 to remove and \d+ not upgraded\.")
EXTRA_ACTION = re.compile(r"\s*(?:(?:Inst|Conf|Remv|Purg)(?:\s|$)|E:|\d+ upgraded,)")


def review_restore(lines, runtime_version, previous):
    """Only one qualified rollback step and no collateral transactions."""
    p.need(RESTORE_TO.get(previous) == runtime_version, "wrong-rollback-pair")
    old = deb.version(previous, "debian13")
    new = deb.version(runtime_version, "debian13")
    p.need(len(lines) >= 5 and ROLLBACK_SUMMARY.fullmatch(lines[-3]), "unsupported-rollback-summary")
    p.need(lines[-5:-3] == ["The following packages will be DOWNGRADED:", "  " + deb.NAME],
           "wrong-rollback-scope")
    p.need(not any(EXTRA_ACTION.match(line) or line.lstrip().startswith("The following ")
                   for line in lines[:-5]),
           "unexpected-apt-output")
    p.need(lines[-2:] == [f"Inst {deb.NAME} [{old}] ({new} local-deb [arm64])",
                          f"Conf {deb.NAME} ({new} local-deb [arm64])"], "wrong-local-rollback")
    return {"package": deb.NAME, "version": new, "previous_versions": {deb.NAME: old},
            "packages": {deb.NAME: new}, "rollback_from": old}


def review(text, runtime_version, *, candidate_only=False, rollback_from=None):
    expected = deb.version(runtime_version, "debian13")
    lines = text.splitlines()
    if rollback_from is not None:
        return review_restore(lines, runtime_version, rollback_from)
    summaries = [(i, m) for i, line in enumerate(lines) if (m := SUMMARY.fullmatch(line))]
    p.need(len(summaries) == 1, "unsupported-apt-summary")
    start, summary = summaries[0]
    p.need(not any("DOWNGRADED:" in line or " downgraded," in line for line in lines[:start]),
           "explicit-rollback-required")
    p.need(not any(EXTRA_ACTION.match(line) for line in lines[:start]), "unexpected-apt-output")
    # Report visible provider changes first, even if an earlier unrelated
    # dependency has additional apt diagnostics after its action.
    for line in lines[start+1:]:
        fields = line.split()
        if len(fields) >= 2 and fields[0] in ("Inst", "Conf"):
            name = fields[1].partition(":")[0]
            p.need(name not in STOCK, "competing-" + name)
    planned, configured, upgrades = {}, {}, {}
    for line in lines[start+1:]:
        action = ACTION.fullmatch(line)
        p.need(action, "unsupported-apt-action")
        kind, name, suffix, previous, version, origin, architecture = action.groups()
        p.need(suffix is None or suffix == architecture, "inconsistent-architecture")
        table = planned if kind == "Inst" else configured
        p.need(name not in table, "duplicate-apt-action")
        if previous:
            p.need(kind == "Inst", "unexpected-configure")
            upgrades[name] = previous
        table[name] = (version, origin, architecture)
    p.need(planned == configured and (len(upgrades), len(planned)-len(upgrades)) ==
           tuple(map(int, summary.groups())), "incomplete-apt-plan")
    p.need(planned.get(deb.NAME) == (expected, "local-deb", "arm64"), "wrong-local-candidate")
    for source in RESTORE_TO:
        if upgrades.get(deb.NAME) == deb.version(source, "debian13"):
            p.need(RESTORE_TO.get(runtime_version) == source, "explicit-rollback-required")
    p.need(not candidate_only or len(planned) == 1, "other-package-changes")
    return {"package": deb.NAME, "version": expected, "previous_versions": upgrades,
            "packages": {name: fields[0] for name, fields in planned.items()}}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runtime_version")
    parser.add_argument("--candidate-only", action="store_true")
    parser.add_argument("--rollback-from", choices=tuple(RESTORE_TO),
                        help="Review a single local package rollback to the qualified predecessor")
    args = parser.parse_args()
    try:
        report = review(sys.stdin.read(), args.runtime_version, candidate_only=args.candidate_only,
                        rollback_from=args.rollback_from)
        sys.stdout.buffer.write(p.canonical(report))
    except p.Refused as exc:
        print(f"REFUSED {exc}", file=sys.stderr)
        raise SystemExit(1)
