#!/usr/bin/env python3
"""Build a local data_profiles_v1 overlay for the A22x IMS assembler."""
import argparse
from collections import Counter, defaultdict
from dataclasses import dataclass
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import stat
import sys
import tempfile
import xml.etree.ElementTree as ET

LIMIT = 4 << 20
FIELD = 'data_profiles_v1'
HOME = re.compile(r'[0-9]{5,6}')
LABEL = re.compile(r'[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?')
PDP = {'ip': 'ip', 'ipv4': 'ip', 'ipv6': 'ipv6', 'ipv4v6': 'ipv4v6'}
MEDIA = {'call_info', 'codec', 'codec_nb', 'dtmf', 'media_end', 'media_reset',
         'media_tail', 'rtcp', 'rtcp_mt'}
MAPS = {'mno_by_plmn', 'voice_by_plmn', 'ussi_by_plmn'}
# Only known attributes may be ignored. A new constraint needs explicit review.
ATTRIBUTES = frozenset('''
    apn carrier mcc mnc type protocol roaming_protocol carrier_enabled user password
    auth authtype mvno_type mvno_match_data proxy port roaming databearer bearer
    bearer_bitmask network_type_bitmask profile_id carrier_id apn_set_id
    mmsc mmscport mmscproxy mmsport mmsproxy max_conns max_conns_time
    modem_cognitive mtu mtusize server user_editable user_visible wait_time preset_flag
'''.split())


def require(ok):
    if not ok:
        raise ValueError('incompatible local data input')


def unique(items):
    result = {}
    for key, value in items:
        require(key not in result)
        result[key] = value
    return result


def nonfinite(_value):
    raise ValueError('non-finite number')


def parse_object(raw):
    require(type(raw) is bytes and 0 < len(raw) <= LIMIT)
    result = json.loads(raw.decode('utf-8'), object_pairs_hook=unique, parse_constant=nonfinite)
    require(type(result) is dict)
    return result


def valid_apn(name):
    return (type(name) is str and 1 <= len(name) <= 99
            and all(LABEL.fullmatch(label) for label in name.split('.')))


@dataclass(frozen=True)
class Row:
    apn: str
    protocol: str
    usable: bool
    authenticated: bool
    inferred: bool


def data_row(attrs):
    """Keep ambiguous data records in the decision, including unusable ones."""
    flags = {s.strip().lower() for s in (attrs.get('type') or '*').split(',')}
    enabled = attrs.get('carrier_enabled', 'true').lower()
    if not flags.intersection(('default', '*')) or enabled in ('0', 'false'):
        return None
    name = attrs.get('apn', '')
    protocol = PDP.get((attrs.get('protocol') or 'ipv4v6').lower(), '')
    roaming = PDP.get((attrs.get('roaming_protocol') or protocol).lower(), '')
    auth = bool(attrs.get('user') or attrs.get('password') or attrs.get('auth') or
                attrs.get('authtype', '') not in ('', '-1', '0'))
    eligible = (attrs.keys() <= ATTRIBUTES and enabled in ('true', '1') and valid_apn(name)
                and bool(protocol) and roaming == protocol
                and not any(attrs.get(k) for k in ('mvno_type', 'mvno_match_data', 'proxy',
                                                  'port', 'roaming', 'databearer'))
                and all(attrs.get(k, '') in ('', '0') for k in
                        ('bearer', 'bearer_bitmask', 'network_type_bitmask', 'profile_id'))
                and all(attrs.get(k, '') in ('', '-1') for k in ('carrier_id', 'apn_set_id')))
    return Row(name.lower() if eligible else '', protocol, eligible, auth, not attrs.get('protocol'))


def catalogue(raw):
    require(type(raw) is bytes and 0 < len(raw) <= LIMIT)
    text = raw.decode('utf-8-sig')
    require('\x00' not in text and not re.search(r'<!DOCTYPE|<!ENTITY', text, re.I))
    root = ET.fromstring(text)
    require(root.tag == 'apns' and not (root.text or '').strip())
    by_home = defaultdict(set)
    ignored = 0
    for node in root:
        require(node.tag == 'apn' and not len(node) and not (node.text or '').strip()
                and not (node.tail or '').strip())
        mcc, mnc = node.get('mcc', ''), node.get('mnc', '')
        if not (re.fullmatch('[0-9]{3}', mcc) and re.fullmatch('[0-9]{2,3}', mnc)):
            ignored += 1
            continue
        row = data_row(node.attrib)
        if row is not None:
            by_home[mcc + mnc].add(row)
    require(by_home)
    return dict(by_home), ignored


def automatic(rows):
    if not rows or any(not row.usable or row.authenticated for row in rows):
        return None
    pairs = {(row.protocol, row.apn) for row in rows}
    return next(iter(pairs)) if len(pairs) == 1 else None


def owner_choices(raw):
    choices = parse_object(raw)
    require(choices)
    for home, pair in choices.items():
        require(HOME.fullmatch(home) and type(pair) is list and len(pair) == 2)
        protocol, apn = pair
        require(protocol in ('ip', 'ipv6', 'ipv4v6') and valid_apn(apn))
        yield home, (protocol, apn.lower())


def corroborate(pair, provider_rows, previous_rows):
    """The owner nominates a pair. The two catalogues must corroborate it."""
    protocol, name = pair
    left = {r.apn for r in provider_rows if r.usable}
    right = {r.apn for r in previous_rows if r.usable}
    require(left & right == {name})
    matching = [r for r in provider_rows | previous_rows if r.usable and r.apn == name]
    require(any(not r.authenticated and r.protocol == protocol for r in matching))
    require(all(r.protocol == protocol or r.inferred for r in matching))


def provider_internet(providers, services):
    """Verify the Android projection before using service roles lost in the export."""
    require(type(services) is bytes and 0 < len(services) <= LIMIT)
    text = services.decode('utf-8-sig').replace('<!DOCTYPE serviceproviders SYSTEM "serviceproviders.2.dtd">', '', 1)
    require('\x00' not in text and not re.search(r'<!DOCTYPE|<!ENTITY', text, re.I))
    root = ET.fromstring(text)
    require(root.tag == 'serviceproviders' and root.get('format') == '2.0')
    types = {None: 'default', 'wap': 'default', 'internet': 'default,supl', 'mms': 'default,mms',
             'mms-internet-hipri': 'default,mms,supl,hipri',
             'mms-internet-hipri-fota': 'default,mms,supl,hipri,fota'}
    projection = Counter()
    supported = defaultdict(set)
    all_plans = frozenset(('prepaid', 'postpaid'))
    groups = ((provider, group) for provider in root.findall('country/provider')
              for group in provider.findall('gsm'))
    for provider, gsm in groups:
        primary = provider.get('primary', 'true')
        require(primary in ('true', 'false'))
        general = primary == 'true' and gsm.find('gid1') is None
        # The Android export uses only the first network ID of each GSM group.
        network = gsm.find('network-id')
        mcc, mnc = (network.get('mcc', ''), network.get('mnc', '')) if network is not None else ('', '')
        for node in gsm.findall('apn'):
            usages = node.findall('usage')
            usage = usages[0].get('type') if usages else None
            require(len(usages) <= 1 and usage in types and (not usages or usage))
            name = node.get('value', '')
            projection[mcc, mnc, name, types[usage], bool(node.findtext('username')),
                       bool(node.findtext('password'))] += 1
            plans = {entry.get('type') for entry in node.findall('plan')}
            require(plans <= all_plans)
            # The automatic selector only knows the home network. Neither the
            # subscription plan nor a group identifier is an input to it.
            if (general and usage and 'internet' in usage.split('-')
                    and node.find('authentication') is None
                    and not node.findtext('username') and not node.findtext('password')):
                supported[mcc, mnc, name.lower()].update(plans or all_plans)
    exported = Counter((a.get('mcc', ''), a.get('mnc', ''), a.get('apn', ''), a.get('type', ''),
                        bool(a.get('user')), bool(a.get('password')))
                       for a in ET.fromstring(providers.decode('utf-8-sig')))
    require(projection and projection == exported)
    return {key for key, plans in supported.items() if plans == all_plans}


def build_index(providers, current, *, selection=None, previous=None, provider_services=None):
    require((selection is None) == (previous is None))
    require(providers != current)
    first, ignored_first = catalogue(providers)
    second, ignored_second = catalogue(current)
    supported = provider_internet(providers, provider_services) if provider_services is not None else None
    withheld = {}
    counts = Counter(automatic=0, automatic_both=0, automatic_providers=0, automatic_current=0,
                     inferred_automatic=0, resolved_by_owner=0, owner_differs_from_current=0,
                     ignored_invalid_network_rows=ignored_first + ignored_second)
    index = {}
    for home in sorted(first.keys() | second.keys()):
        left = first.get(home, set())
        right = second.get(home, set())
        pair = automatic(left | right)
        if pair and supported is not None and not right and (home[:3], home[3:], pair[1]) not in supported:
            # Keep the key blocked. Dropping it would reactivate the controller's local XML fallback.
            withheld[home] = pair
            counts['provider_usage_withheld'] += 1
            pair = None
        index[home] = list(pair) if pair else None
        if pair:
            counts['automatic'] += 1
            counts['automatic_both' if left and right else
                   ('automatic_providers' if left else 'automatic_current')] += 1
            counts['inferred_automatic'] += int(all(r.inferred for r in left | right))

    if selection is not None:
        require(previous not in (providers, current))
        older, ignored_previous = catalogue(previous)
        counts['ignored_invalid_network_rows'] += ignored_previous
        for home, pair in owner_choices(selection):
            require(home in index and index[home] in (None, list(pair)))
            require(home not in withheld or withheld[home] == pair)
            corroborate(pair, first.get(home, set()), older.get(home, set()))
            counts['resolved_by_owner'] += int(index[home] is None)
            counts['owner_differs_from_current'] += int(automatic(second.get(home, set())) != pair)
            index[home] = list(pair)

    counts['known'] = len(index)
    counts['selected'] = sum(record is not None for record in index.values())
    counts['blocked'] = len(index) - counts['selected']
    return index, dict(counts)


def enrich(base, providers, current, *, selection=None, previous=None, provider_services=None):
    profile = parse_object(base)
    require({'mno_by_plmn', 'voice_by_plmn'} <= profile.keys() <= (MEDIA | MAPS))
    require(all(type(profile[k]) is dict for k in profile.keys() & MAPS))
    require(all(type(profile[k]) is str for k in profile.keys() & MEDIA))
    profile[FIELD], report = build_index(providers, current, selection=selection, previous=previous,
                                         provider_services=provider_services)
    payload = (json.dumps(profile, ensure_ascii=False, sort_keys=True, separators=(',', ':'),
                          allow_nan=False) + '\n').encode('utf-8')
    require(len(payload) <= LIMIT)
    return payload, report


def read_limited(path):
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK
    with os.fdopen(os.open(path, flags), 'rb') as f:
        before = os.fstat(f.fileno())
        require(stat.S_ISREG(before.st_mode) and 0 < before.st_size <= LIMIT)
        raw = f.read(LIMIT + 1)
        after = os.fstat(f.fileno())
        require(before.st_size == len(raw) == after.st_size and before.st_ctime_ns == after.st_ctime_ns)
    return raw


def publish_new(path, data):
    """Only add a previously absent file. A failed write cannot replace another build."""
    path = Path(path)
    require(path.name and not path.parent.is_symlink())
    with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
        partial = Path(tmp) / 'candidate'
        fd = os.open(partial, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        with os.fdopen(fd, 'wb') as out:
            out.write(data)
            out.flush()
            os.fsync(out.fileno())
        os.link(partial, path)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    for role in ('base', 'providers', 'current', 'output'):
        parser.add_argument(role, type=Path)
    parser.add_argument('--selection', type=Path, help='Explicit owner decisions in a local JSON file')
    parser.add_argument('--previous', type=Path, help='Independent previous catalogue for those decisions')
    parser.add_argument('--provider-services', type=Path,
                        help='Check provider-only automatic choices against the matching serviceproviders.xml')
    args = parser.parse_args()
    if (args.selection is None) != (args.previous is None):
        parser.error('Supply both --selection and --previous or omit both.')
    try:
        require(not os.path.lexists(args.output))
        data, report = enrich(read_limited(args.base), read_limited(args.providers),
                              read_limited(args.current),
                              selection=read_limited(args.selection) if args.selection else None,
                              previous=read_limited(args.previous) if args.previous else None,
                              provider_services=read_limited(args.provider_services) if args.provider_services else None)
        publish_new(args.output, data)
    except (OSError, ValueError, TypeError, RecursionError, OverflowError, LookupError, ET.ParseError):
        print('Build refused. Check the local inputs and choose an unused output path.', file=sys.stderr)
        return 2
    print(json.dumps(dict(report, output_sha256=sha256(data).hexdigest()), sort_keys=True))
    return 0


if __name__ == '__main__':
    sys.exit(main())
