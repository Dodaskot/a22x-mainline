#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Make src/backend/emergency_table.rs from two files of AOSP.

usage: emergency_table.py eccdata.txt MccTable.java > emergency_table.rs

eccdata.txt:   packages/services/Telephony, ecc/input/eccdata.txt
MccTable.java: frameworks/opt/telephony, com/android/internal/telephony

A number without a named service (help lines, "TYPE_UNSPECIFIED") is left
out: an ordinary call must not lose its hold. 110, 112 and 911 are left out
because they count in every country anyway.
"""
import re
import sys

ALWAYS = {"110", "112", "911"}
SERVICES = {"POLICE", "AMBULANCE", "FIRE", "MARINE_GUARD", "MOUNTAIN_RESCUE"}


def countries(text):
    out = {}
    for block in re.split(r"^countries \{", text, flags=re.M)[1:]:
        iso = re.search(r'iso_code: "([A-Z]{2})"', block)[1]
        numbers = []
        for ecc in re.findall(r"^  eccs \{\n(.*?)^  \}", block, re.S | re.M):
            number = re.search(r'phone_number: "([^"]+)"', ecc)[1]
            if not number.isascii() or not number.isdigit():
                raise SystemExit(f"{iso}: not a number")
            if set(re.findall(r"types: (\w+)", ecc)) & SERVICES and number not in ALWAYS:
                numbers.append(number)
        if iso in out:
            raise SystemExit(f"{iso}: twice")
        out[iso] = sorted(set(numbers), key=lambda n: (len(n), n))
    return out


def main(ecc, mcc):
    known = countries(open(ecc, encoding="utf-8").read())
    codes = re.findall(r'new MccEntry\((\d{3}), "([a-z]{2})"', open(mcc, encoding="utf-8").read())
    if len(known) < 200 or len(codes) < 200 or len({c for c, _ in codes}) != len(codes):
        raise SystemExit("unexpected input")
    print("// SPDX-License-Identifier: Apache-2.0")
    print("// Copyright (C) The Android Open Source Project")
    print("// Made by tools/emergency_table.py from eccdata.txt and MccTable.java. Do not edit.")
    print("/// Mobile country code and the emergency numbers there besides 110, 112, 911.")
    print("#[rustfmt::skip]")
    print("pub(super) const COUNTRIES: &[(u16, &str)] = &[")
    for code, iso in sorted(codes):
        numbers = known.get(iso.upper())
        if numbers:
            print(f'    ({int(code)}, "{" ".join(numbers)}"), // {iso}')
    print("];")


main(*sys.argv[1:])
