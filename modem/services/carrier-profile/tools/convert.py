#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Make a carrier table from the IMS settings of a stock firmware.

  convert.py DEFAULTS PROFILES OPERATORS SETTINGS GATEWAYS OUTPUT [HELD ...]

DEFAULTS is `carrier-table defaults`; the other inputs are imsprofile.json,
mnomap.json, globalsettings.json and epdg_apns_conf.xml of the owner's own
phone. A profile named
as HELD is only compared, because its card already works with other settings. The output is
derived from the vendor's data: it is for that phone, not for publication.
A setting which is not understood stops the conversion.
"""
import hashlib
import json
import re
import sys
import xml.etree.ElementTree as ElementTree
from collections import Counter

DIGITS = "0123456789abcdefghijklmnopqrstuvwxyz"
CODECS = {
    "EVS": "evs", "AMR-WB": "amrwb-oa", "AMRBE-WB": "amrwb", "AMR": "amr-oa",
    "AMRBE": "amr", "DTMFWB": "dtmf-wb", "DTMF": "dtmf",
}
# Not carried over: a second EVS form and AMR without a payload header.
UNUSED_CODECS = {"EVS_A2", "AMROPEN"}


class Bad(Exception):
    pass


def load(path):
    """JSON with // comments and trailing commas."""
    with open(path, encoding="utf-8-sig") as f:
        text = f.read()
    token = re.compile(r'"(?:\\.|[^"\\])*"|//[^\n]*')
    text = token.sub(lambda m: m[0] if m[0][0] == '"' else "", text)
    text = re.sub(r'("(?:\\.|[^"\\])*")|,(\s*[}\]])', lambda m: m[1] or m[2], text)
    return json.loads(text)


def number(low, high):
    def convert(value):
        value = int(value)
        if not low <= value <= high:
            raise Bad(f"{value} is not in {low}..{high}")
        return str(value)
    return convert


def flag(value):
    text = str(value).lower()
    if text not in ("true", "false"):
        raise Bad(f"{value!r} is no flag")
    return "on" if text == "true" else "off"


def one(**names):
    table = {k.replace("_", "-"): v for k, v in names.items()}

    def convert(value):
        text = str(value).lower().replace("_", "-")
        if text not in table:
            raise Bad(f"{value!r} is unknown")
        return table[text]
    return convert


def many(names):
    def convert(value):
        return ",".join(names[word.strip()] for word in value.split(","))
    return convert


def limit(value):
    """Seconds; a negative number is a timer which never runs out."""
    return "0" if int(value) < 0 else number(0, 3600)(value)


def modes(value):
    words = sorted({int(w) for w in str(value).split(",") if w.strip()})
    if any(not 0 <= w <= 8 for w in words):
        raise Bad(f"{value!r} is no mode set")
    return ",".join(map(str, words)) or "all"


def domain(value):
    value = value.lower()
    return "home" if value in ("", "ims.mncxxx.mccxxx.3gppnetwork.org") else value


def factory(profile):
    value = profile["conference_uri"]
    # 0 and 1: the network of the profile, 2 and 3: that of the card, both
    # first with an MNC of three digits and then as it is.
    kind = int(profile["conference_uri_mccmnc_type"])
    scheme, _, rest = value.partition(":")
    scheme = scheme.lower()
    user, at, host = rest.rpartition("@")
    value = f"{scheme}:{user}{at}{host.lower()}"
    code = profile.get("representative_plmn", "")
    mcc, mnc = code[:3], code[3:]
    home = [f"ims.mnc{mnc:0>3}.mcc{mcc}.3gppnetwork.org", f"ims.mnc{mnc}.mcc{mcc}.3gppnetwork.org",
            "{home}", "{short}"][kind]
    value = value.replace("ims.mncxxx.mccxxx.3gppnetwork.org", home)
    if "xxx" in value.lower() or (home in value and not code.isdigit() and kind < 2):
        raise Bad(f"conference_uri {value!r}")
    return "home" if value == "sip:mmtel@conf-factory.{home}" else value


def codecs(profile, dropped):
    words = profile["audio_codec"].split(",")
    dropped.update(w for w in words if w in UNUSED_CODECS)
    words = [CODECS[w] for w in words if w not in UNUSED_CODECS]
    mode = str(profile["audio_codec_mode"])
    if mode in "01":  # one packing only
        words = [w for w in words if not w.startswith("amr") or w.endswith("-oa") == (mode == "1")]
    elif mode in "23":  # a preferred packing within each band
        for band in ("amrwb", "amr"):
            at = [i for i, w in enumerate(words) if w in (band, band + "-oa")]
            order = sorted((words[i] for i in at), key=lambda w: w.endswith("-oa") != (mode == "3"))
            for i, word in zip(at, order):
                words[i] = word
    elif mode != "4":
        raise Bad(f"audio_codec_mode {mode}")
    return ",".join(words)


def codes(values, dropped):
    """SIP answers from numbers and patterns such as ^(?!(486|487))4xx."""
    out = set()
    for value in values:
        text = str(value)
        if m := re.fullmatch(r"(?:\^\(\?!\(([\d|]+)\)\))?([3-6])xx", text):
            first = int(m[2]) * 100
            out |= set(range(first, first + 100)) - {int(w) for w in (m[1] or "0").split("|")}
        elif text.isdigit() and 300 <= int(text) <= 699:
            out.add(int(text))
        elif text.isdigit() and int(text) >= 1000:
            dropped[text] += 1  # the vendor's own error numbers, not SIP
        else:
            raise Bad(f"{value!r} is no answer code")
    runs = []
    for code in sorted(out):
        if runs and runs[-1][1] == code - 1:
            runs[-1][1] = code
        else:
            runs.append([code, code])
    return ",".join(str(a) if a == b else f"{a}-{b}" for a, b in runs) or "none"


def timers(text):
    value = dict(part.split(":") for part in text.split(","))
    short, long = number(500, 64000), number(2000, 256000)
    return {"t1": number(100, 10000)(value["1"]), "t2": short(value["2"]), "t4": short(value["4"]),
            "timer_b": long(value["B"]), "timer_f": long(value["F"])}


FIELDS = {
    "precondition": ("use_precondition", flag),
    "session_expires": ("session_expires", number(0, 600000)),
    "min_se": ("min_se", number(90, 1800)),
    "refresher": ("session_refresher", one(none="none", uac="uac", uas="uas")),
    "refresh_method": ("session_refresh_method", {"0": "invite", "1": "update"}.__getitem__),
    "prack_always": ("use_provisional_response_100rel", flag),
    "early_media": ("use_pem_header", flag),
    "early_dialog_end": ("support_199_provisional_response", flag),
    "history_info": ("add_histinfo", flag),
    "gruu": ("enable_gruu", flag),
    "ringing": ("ringing_timer", limit),
    "ringback": ("ringback_timer", limit),
    "rtp_timeout": ("rtp_timeout", limit),
    "rtcp_timeout": ("rtcp_timeout", limit),
    "rtcp_hold_exempt": ("ignore_rtcp_timeout_on_hold_call", flag),
    "amr_modes": ("amrnb_mode", modes),
    "amrwb_modes": ("amrwb_mode", modes),
    "ptime": ("ptime", number(20, 200)),
    "maxptime": ("maxptime", number(20, 240)),
    "bandwidth_as": ("audio_as", number(0, 256)),
    "bandwidth_rs": ("audio_rs", number(0, 10000)),
    "bandwidth_rr": ("audio_rr", number(0, 10000)),
    "ip": ("ipver", {"": "any", "ipv4": "4", "ipv6": "6", "ipv4v6": "46"}.__getitem__),
    "ipsec": ("support_ipsec", flag),
    "integrity": ("auth_algo", many({"hmac-md5-96": "md5", "hmac-sha-1-96": "sha1"})),
    "cipher": ("enc_algo", many({"null": "null", "aes-cbc": "aes", "des-ede3-cbc": "3des"})),
    "aka": ("regi_algo", {"AKAv1-MD5": "akav1", "AKAv2-MD5": "akav2", "MD5": "md5",
                          "none": "none"}.__getitem__),
    "domain": ("domain", domain),
    "expires": ("reg_expires", number(60, 600000)),
    "subscription": ("subscriber_timer", number(60, 600000)),
    "retry_base": ("reg_retry_base_time", number(1, 3600)),
    "retry_max": ("reg_retry_max_time", number(30, 86400)),
    "forbidden": ("reg_retry_pcscf_policy_on_403",
                  one(perm_stop="stop", next_pcscf="next", same_pcscf="same")),
    "client_port": ("secure_client_port", number(1024, 65525)),
    "server_port": ("secure_server_port", number(1024, 65535)),
    "transport": ("transport", one(udp_preferred="auto", udp="udp", tcp="tcp")),
    "sip_mtu": ("mss_size", number(576, 10000)),
    "ussi": ("support_3gpp_ussi", flag),
    "transfer": ("support_ect", flag),
    "conference_refer": ("conference_referuri_type", one(siponly="sip", siptel="sip-tel",
                                                         both="sip-tel")),
}


def identity(profile):
    """The stock service asks for the operator by name before its settings."""
    name = profile["mnoname"].split(":")[0]
    if name == "ATT_US" or flag(profile["sip_uri_only"]) == "on":
        return "sip"
    return "tel" if name.endswith("_KR") or name == "RJIL_IN" else "first"


def convert(profile, settings, dropped):
    out = {}
    for name, (key, function) in FIELDS.items():
        try:
            out[name] = function(str(profile[key]) if key in
                                 ("session_refresh_method", "ipver", "regi_algo") else profile[key])
        except (KeyError, ValueError, Bad) as error:
            raise Bad(f"{key}: {error}") from error
    out["conference"] = factory(profile)
    out["identity"] = identity(profile)
    out["codecs"] = codecs(profile, dropped["codecs"])
    out["circuit_voice"] = codes(settings["voice_csfb_error_code_list"], dropped["codes"])
    out["circuit_any"] = codes(settings["all_csfb_error_code_list"], dropped["codes"])
    out.update(timers(profile["timer"]))
    out["conference_events"] = ("never" if profile["conference_subscribe"] == "not_use" else
                                {"0": "inside", "1": "outside"}[str(profile["conference_dialog_type"])])
    return out


def gateways(path):
    """Per operator what is set for the ePDG. A missing attribute has the
    value of the element around, as the vendor's own reader does it."""
    root = ElementTree.parse(path).getroot()

    def rows(outer, inner):
        table = root.find(outer)
        return ({**table.attrib, **row.attrib} for row in table.iter(inner))
    hosts = {row["mnoname"]: row for row in rows("epdgsettings", "settings")}
    out = {}
    for row in rows("iwlansettings", "apn"):
        if row["connname"] == "imsApn" and row["mnoname"] in hosts:
            out.setdefault(row["mnoname"], (hosts[row["mnoname"]], row))
    return out


def over_wifi(gateway, homes, dropped):
    server, row = gateway
    host = server["epdgserverip"].lower()
    standard = {f"epdg.epc.mnc{h[3:]:0>3}.mcc{h[:3]}.pub.3gppnetwork.org" for h in homes}
    if standard == {host}:
        host = "home"
    elif re.fullmatch(r"[\d.]+", host) or "." not in host:
        dropped[host] += 1  # no certificate can prove an address
        host = "home"
    # The vendor's client asks for a proof by EAP alone, except for these two,
    # and checks a certificate only where it is told which one.
    checked = server["is_using_certi"] == "1" or row["mnoname"] in ("DIGI_HU", "Telecom_IT")
    known = {"MODP_1024": "2", "MODP_1536": "5", "MODP_2048": "14", "MODP_3072": "15",
             "MODP_4096": "16"}
    groups = [w.strip().removeprefix("IKE_GROUP_") for w in row["ikegroup"].split(",")]
    named = [known[g] for g in groups if g in known]
    if not named and groups != ["ANY"]:
        dropped["/".join(groups)] += 1  # too short for this service, or a curve
    return {
        "wifi_gateway": host,
        "wifi_proof": "certificate" if checked else "eap",
        "wifi_groups": ",".join(named) or "14,15,16",
        "wifi_pcscf": f"{server['pcscfv4vendorattr']}/{server['pcscfv6vendorattr']}",
        "wifi_apn": row["remoteidentity"],
        "wifi_apn_type": {"FQDN": "fqdn", "KEY_ID": "keyid"}[row["remoteuritype"].upper()],
        "wifi_ip": {"IPV4": "4", "IPV6": "6", "IPV4V6": "46"}[row["subnettype"].upper()],
    }


def base36(value):
    out = DIGITS[value % 36]
    while value := value // 36:
        out = DIGITS[value % 36] + out
    return out


def write(output, head, chosen, rows):
    """Profiles as sets of "field=value" and rows of code, GID1, GID2, IMSI, name, profile."""
    def key(value):
        name, _, text = value.partition("=")
        return name, text
    values = sorted(set().union(*chosen.values()), key=key)
    number_of = {value: i for i, value in enumerate(values)}
    names = sorted(chosen)
    lines = ["a22x-carrier-profiles 1", head]
    lines += [f"v {value}" for value in values]
    for name in names:
        lines.append(f"p {name} " + (",".join(base36(i) for i in sorted(number_of[v] for v in chosen[name])) or "-"))
    for home, gid1, gid2, imsi, spn, source in sorted(rows, key=lambda r: r[:5]):
        index = base36(names.index(source)) if source else "-"
        lines.append(" ".join(["r", home, index, gid1 or "-", gid2 or "-", imsi or "-", spn or "-"]))
    body = "".join(line + "\n" for line in lines).encode("ascii")
    with open(output, "wb") as f:
        f.write(body + b"end " + hashlib.sha256(body).hexdigest().encode() + b"\n")
    return names, values, len(body)


def main(defaults, profiles, operators, settings, wifi, output, *held):
    with open(defaults, encoding="ascii") as f:
        head, *rest = f.read().splitlines()
    default = dict(line.split("=", 1) for line in rest)
    assert head.startswith("base ")

    profiles = load(profiles)["profile"]
    common = profiles[0]
    ims = {}
    for profile in profiles[1:]:
        if profile.get("pdn") == "ims" and ims.setdefault(profile["mnoname"], profile) is not profile:
            raise Bad(f"two IMS profiles of {profile['mnoname']}")
    settings = load(settings)
    shared = settings["defaultsetting"]
    settings = {s["mnoname"]: s for s in settings["globalsetting"]}

    def owner(name, table):
        """A brand without settings of its own has those of its operator."""
        return next((n for n in (name, name.split(":")[0]) if n in table), None)

    wifi = gateways(wifi)
    dropped = {"codecs": Counter(), "codes": Counter(), "gateways": Counter(), "rows": []}
    chosen, rows, homes = {}, [], {}
    networks = load(operators)["mnomap"]
    for row in networks:
        name = owner(row["mnoname"].split("@")[0], ims)
        homes.setdefault(name, set()).add(row["mccmnc"].split("@")[0].split(":")[0])
    for row in networks:
        if not re.fullmatch(r"\d{5,6}", row["mccmnc"]):
            dropped["rows"].append(row["mccmnc"])
            continue
        name = row["mnoname"].split("@")[0]
        source = owner(name, ims)
        if source and source not in chosen:
            own = settings.get(owner(source, settings), {})
            try:
                full = {k: v for k, v in default.items() if k.startswith("wifi_")}
                full |= convert({**common, **ims[source]}, {**shared, **own}, dropped)
                if name_there := owner(source, wifi):
                    full |= over_wifi(wifi[name_there], homes[source], dropped["gateways"])
            except Bad as error:
                raise Bad(f"{source}: {error}") from error
            full["held"] = "on" if source in held else "off"
            if full.keys() != default.keys():
                raise Bad(f"fields: {full.keys() ^ default.keys()}")
            chosen[source] = {f"{k}={v}" for k, v in full.items() if v != default[k]}
        rows.append((row["mccmnc"], row["gid1"].lower(), row["gid2"].lower(),
                     row["subset"].lower(), row["spname"], source))

    if unknown := set(held) - set(chosen):
        raise Bad(f"held, but not in the table: {unknown}")
    names, values, size = write(output, head, chosen, rows)
    print(f"{len(names)} profiles, {len(values)} values, {len(rows)} rows, "
          f"{len({r[0] for r in rows})} networks, {size + 69} bytes")
    print("left out:", {k: dict(v) if isinstance(v, Counter) else v for k, v in dropped.items()})


if __name__ == "__main__":
    if len(sys.argv) < 7:
        sys.exit(__doc__)
    try:
        main(*sys.argv[1:])
    except Bad as error:
        sys.exit(f"convert.py: {error}")
