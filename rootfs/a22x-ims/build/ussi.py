"""Select USSI from one unambiguous home profile with an explicit packet-domain rule."""
from collections import Counter, defaultdict
import json
import re

from carrier_codes import QUALIFIERS, require


def parse_settings(raw):
    # The qualified global settings resource permits line and block comments.
    clean = re.sub(r'"(?:[^"\\]|\\.)*"|//[^\n]*|/\*.*?\*/',
                   lambda m: m[0] if m[0][0] == '"' else '', raw, flags=re.S)
    return json.loads(clean)


def eligible(voice_by_plmn, networks, profiles, settings, needs_vops):
    """Match the SIM home network only. No fallback to a serving or guessed carrier."""
    require(isinstance(needs_vops, str) and needs_vops, "Missing runtime policy")
    rows = defaultdict(list)
    ims = defaultdict(list)
    service = defaultdict(list)
    for row in networks:
        if row.get('mccmnc') in voice_by_plmn:
            rows[row['mccmnc']].append(row)
    for p in profiles[1:]:
        if p.get('pdn') == 'ims':
            ims[p['mnoname'].casefold()].append(p)
    for p in settings['globalsetting']:
        service[p['mnoname'].casefold()].append(p)
    info = {}
    stats = Counter()
    for network in voice_by_plmn:
        group = rows[network]
        names = {r['mnoname'].casefold() for r in group}
        if (not re.fullmatch('[0-9]{5,6}', network) or len(names) != 1
                or not any(all(r.get(k) == '' for k in QUALIFIERS) for r in group)):
            stats['ambiguous'] += 1
            continue
        name = names.pop().partition('@')[0]
        # UtServiceModule.checkSpecificPolicy also requires a live VoPS verdict
        # for this operator. A 3GPP PS RAT alone cannot establish that verdict.
        if name == needs_vops:
            stats['needs_vops'] += 1
            continue
        if len(ims[name]) != 1 or len(service[name]) != 1:
            stats['missing_or_multiple'] += 1
            continue
        profile = {**profiles[0], **ims[name][0]}
        policy = {**settings['defaultsetting'], **service[name][0]}
        if (profile.get('support_3gpp_ussi') is not True
                or profile.get('send_bye_for_ussi') is not False
                or policy.get('ussd_domain_setting') not in ('PS', 'PSCS')):
            stats['not_qualified'] += 1
            continue
        # Exemptions apply only to the initial request when packet data is off.
        flag = policy.get('ussi_exempt')
        mode = 'exempt' if type(flag) is int and flag == 1 else 'online'
        stats[mode] += 1
        info[network] = mode
    return info, dict(stats)
