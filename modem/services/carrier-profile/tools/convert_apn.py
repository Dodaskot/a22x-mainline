#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Make a table of access points from the open lists of Android.

  convert_apn.py APNS CARRIERS OUTPUT

APNS is device/sample/etc/apns-full-conf.xml, CARRIERS is
packages/providers/TelephonyProvider/assets/latest_carrier_id/
carrier_list.textpb of the Android Open Source Project, both under the
Apache License 2.0. The output keeps that licence. A user or password is
never copied, only the fact that there is one.
"""
import hashlib
import itertools
import re
import sys
import xml.etree.ElementTree as ElementTree
from collections import Counter, defaultdict

DIGITS = "0123456789abcdefghijklmnopqrstuvwxyz"
FAMILY = {"IP": "4", "IPV4": "4", "IPV6": "6", "IPV4V6": "46"}
LTE, NR = 13, 20
NONE = ("", "", "", "")
dropped = Counter()


def base36(value):
    out = DIGITS[value % 36]
    while value := value // 36:
        out = DIGITS[value % 36] + out
    return out


def carriers(path):
    """canonical_id: the lists of its conditions, one dictionary for each."""
    out, current = {}, None
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if line.startswith("carrier_attribute"):
                out[current].append(defaultdict(list))
            elif m := re.fullmatch(r"canonical_id: (-?\d+)", line):
                current = m[1]
                out[current] = []
            elif (m := re.fullmatch(r'(\w+): "(.*)"', line)) and current and out[current]:
                out[current][-1][m[1]].append(m[2])
    return out


def condition(home, kind, value):
    """(gid1, gid2, imsi, spn) of one condition; None if a row cannot say it."""
    value = value.strip()
    if kind == "gid" and re.fullmatch(r"[0-9a-fA-F]{1,40}", value):
        return (value.lower(), "", "", "")
    if kind == "spn" and re.fullmatch(r"[ -~]{1,40}", value) and value != "-":
        return ("", "", "", value)
    if kind == "imsi":
        value = value.lower()
        rest = value[len(home):].rstrip("x")
        if value.startswith(home) and re.fullmatch(r"[0-9x]{0,5}", rest):
            return ("", "", rest, "")
        # The service keeps only the first digits after the network code.
    dropped[f"condition {kind}"] += 1
    return None


def usable(row):
    if row.get("carrier_enabled", "true").lower() in ("false", "0"):
        return False
    mask = row.get("network_type_bitmask", "").strip()
    known = {int(n) for n in mask.split("|") if n.strip()}
    return not known or 0 in known or bool(known & {LTE, NR})


def name(row):
    text = row.get("apn", "").strip().lower()
    label = r"[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?"
    if len(text) <= 99 and re.fullmatch(rf"{label}(\.{label})*", text):
        return text
    dropped["name" if text else "no name"] += 1
    return None


def families(row):
    # Android takes a missing protocol for IPv4. The service asks for both,
    # as it does for the public list of the distribution, which has none.
    home = FAMILY[row.get("protocol", "").strip().upper() or "IPV4V6"]
    return home, FAMILY.get(row.get("roaming_protocol", "").strip().upper(), home)


def internet(row):
    kinds = {t.strip().lower() for t in row.get("type", "").split(",") if t.strip()} or {"*"}
    if not kinds & {"default", "*"} or not (text := name(row)):
        return None
    mtu = row.get("mtu", "").strip()
    mtu = mtu if mtu.isdigit() and 1280 <= int(mtu) <= 1500 else "-"
    login = "yes" if row.get("user", "").strip() or row.get("password", "").strip() else "no"
    return " ".join((*families(row), mtu, login, text))


def messages(row):
    kinds = {t.strip().lower() for t in row.get("type", "").split(",") if t.strip()} or {"*"}
    server = row.get("mmsc", "").strip()
    if not kinds & {"mms", "*"} or not server or not (text := name(row)):
        return None
    plain = r"[A-Za-z0-9\-._~:/?=&%]{1,200}"
    proxy = row.get("mmsproxy", "").strip()
    if proxy and (port := row.get("mmsport", "").strip()):
        proxy += f":{port}"
    if not re.fullmatch(plain, server) or not server.startswith("http") or \
            (proxy and not re.fullmatch(plain, proxy)):
        dropped["message server"] += 1
        return None
    return " ".join((families(row)[0], server, proxy or "-", text))


def main(apns, carrier_list, output):
    names = carriers(carrier_list)
    found = defaultdict(lambda: ([], []))
    spelling = {}
    for row in (r.attrib for r in ElementTree.parse(apns).getroot().iter("apn")):
        if not usable(row):
            dropped["not for LTE"] += 1
            continue
        entries = internet(row), messages(row)
        if entries == (None, None):
            continue
        places = []
        if "mcc" in row:
            home = row["mcc"].strip() + row["mnc"].strip()
            if row.get("mvno_type", "").strip():
                rule = condition(home, row["mvno_type"].strip().lower(), row["mvno_match_data"])
                places = [(home, rule)] if rule else []
            else:
                places = [(home, NONE)]
        else:
            for attribute in names.get(row["carrier_id"], []):
                fields = {"gid1": "gid", "gid2": "gid", "imsi_prefix_xpattern": "imsi", "spn": "spn"}
                if set(attribute) - set(fields) - {"mccmnc_tuple", "preferred_apn"}:
                    dropped["condition other"] += 1
                    continue
                for home in attribute["mccmnc_tuple"]:
                    choices = []
                    for field, kind in fields.items():
                        if field in attribute:
                            rules = [condition(home, kind, v) for v in attribute[field]]
                            if field == "gid2":
                                rules = [("", r[0], "", "") if r else None for r in rules]
                            choices.append([r for r in rules if r])
                    for parts in itertools.product(*choices):
                        places.append((home, tuple("".join(p) for p in zip(*parts)) if parts else NONE))
        for home, rule in places:
            # The name on a card is compared without regard to case.
            spelled = spelling.setdefault((home, rule[:3], rule[3].lower()), rule[3])
            rule = (*rule[:3], spelled)
            if not re.fullmatch(r"\d{5,6}", home):
                dropped["network code"] += 1
                continue
            for new, old in zip(entries, found[home, rule]):
                if new and new not in old:
                    old.append(new)
    # Android tries the entries in the order of the list; so the first one.
    several = sum(len(net) > 1 for net, _ in found.values())
    chosen = {}
    for (home, rule), (net, mms) in found.items():
        plain = found.get((home, NONE), ([], []))
        # A brand without an entry of its own has that of its network.
        chosen[home, rule] = (net or plain[0] or [None])[0], (mms or plain[1] or [None])[0]
    for key in [k for k in chosen if k[1] != NONE and chosen.get((k[0], NONE)) == chosen[k]]:
        dropped["same as its network"] += 1
        del chosen[key]
    lines = ["a22x-access-points 1"]
    lists = []
    for kind, i in (("i", 0), ("m", 1)):
        values = sorted({c[i] for c in chosen.values() if c[i]})
        lists.append({v: base36(n) for n, v in enumerate(values)} | {None: "-"})
        lines += [f"{kind} {v}" for v in values]
    sets = sorted({(lists[0][a], lists[1][b]) for a, b in chosen.values()})
    number = {s: base36(n) for n, s in enumerate(sets)}
    lines += [f"p {a} {b}" for a, b in sets]
    for (home, rule), (a, b) in sorted(chosen.items()):
        target = number[lists[0][a], lists[1][b]]
        lines.append(" ".join(["r", home, target, *(part or "-" for part in rule)]))
    body = "".join(line + "\n" for line in lines).encode("ascii")
    with open(output, "wb") as f:
        f.write(body + b"end " + hashlib.sha256(body).hexdigest().encode() + b"\n")
    homes = {home for home, _ in chosen}
    print(f"{len(homes)} networks, {len(chosen)} rows, {len(sets)} sets, {len(body) + 69} bytes; "
          f"{several} with a choice of several; left out: {dict(dropped)}")


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    main(*sys.argv[1:])
