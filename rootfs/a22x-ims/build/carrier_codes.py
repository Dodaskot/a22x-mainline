#!/usr/bin/env python3
"""Build a local A22x media profile map from the owner's stock Samsung IMS package.

No subscriber data, network access, package execution or APK installation is needed.
The accepted format is bound to the firmware whose call frames were qualified.
"""
from collections import Counter, defaultdict
from hashlib import sha256
import io
import json
from pathlib import Path
import re
import subprocess
import tempfile
from zipfile import ZipFile

APK_HASH = '52f5f4b2bc28b624319d46b8ef59da2486b0e9a179a824b3586beaa8d87c98b7'
CONSTANTS = 'com.sec.internal.constants.Mno'
TRANSLATOR = 'com.sec.internal.ims.core.handler.secims.StackRequestBuilderUtil'
POLICY = 'com.sec.internal.ims.servicemodules.ss.UtServiceModule.checkSpecificPolicy'
POLICY_DIGEST = '138dbbfd7a4c8a1e93e577935371b7f96d599fea63531a342ce175a71b3373a4'
MNO = 'L' + CONSTANTS.replace('.', '/') + ';'
UTIL = 'L' + TRANSLATOR.replace('.', '/') + ';'
QUALIFIERS = ('subset', 'gid1', 'gid2', 'spname')


def require(condition, detail):
    if not condition:
        raise ValueError(detail)


def read_methods(data, dexdump):
    """Read the carrier tables, missing-mapping rule and supplementary-service guard."""
    names = {CONSTANTS + '.<clinit>', TRANSLATOR + '.<clinit>', TRANSLATOR + '.translateMno', POLICY}
    methods = {}
    selected = None
    with tempfile.TemporaryDirectory() as work:
        source = Path(work) / 'imsservice.apk'
        source.write_bytes(data)
        with subprocess.Popen([dexdump, '-n', '-d', str(source)], stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as cmd:
            for raw in cmd.stdout:
                if b'|' not in raw:
                    continue
                op = raw.partition(b'|')[2].strip()
                if op.startswith(b'['):
                    method = op.partition(b'] ')[2].partition(b':')[0].decode('ascii', 'ignore')
                    selected = methods.setdefault(method, []) if method in names else None
                elif selected is not None and re.match(rb'^[a-f0-9]+: ', op):
                    selected.append(op.partition(b': ')[2].partition(b' //')[0].decode('utf-8'))
            require(cmd.wait() == 0, 'Unable to decode the stock carrier tables')
    require(set(methods) == names, 'Unexpected stock class layout')
    return methods


def carrier_names(ops):
    # All DZC3 Mno entries are constructed with a string in the first
    # argument register and stored in a static field immediately afterwards.
    strings = {}
    fields = {}
    for i, op in enumerate(ops):
        if string := re.fullmatch(r'const-string (v\d+), "(.*)"', op):
            strings[string[1]] = string[2]
        elif op.startswith(('new-instance ', 'sget-object ')):
            strings.pop(op.split(' ')[1].rstrip(','), None)
        elif MNO + '.<init>:' in op:
            call = re.match(r'invoke-direct \{(v\d+), (v\d+)[,}]', op)
            require(call and call[2] in strings and i + 1 < len(ops), 'Unexpected operator constructor')
            store = re.fullmatch(r'sput-object ' + call[1] + ', ' + re.escape(MNO) + r'\.(\w+):'
                                 + re.escape(MNO), ops[i + 1])
            require(store and store[1] not in fields, 'Unexpected operator field')
            fields[store[1]] = strings[call[2]].casefold()
    require(len(fields) == len(set(fields.values())) == 469, 'Incomplete carrier names')
    return fields


def media_numbers(ops, fallback):
    # translateMno() returns UNDEFINED (zero) if there is no entry in its map.
    require(fallback[0].endswith(UTIL + '.translateMnoMap:Ljava/util/Map;')
            and 'if-nez v1, 0016' in fallback and fallback[-6] == 'const/4 v1, #int 0'
            and fallback[-1] == 'return v1', 'Unverified unknown carrier rule')
    put = 'invoke-interface {v0, v1, v2}, Ljava/util/Map;.put:(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;'
    get = re.compile('sget-object v1, ' + re.escape(MNO) + r'\.(\w+):' + re.escape(MNO))
    mapping = {}
    for index, op in enumerate(ops):
        if op != put:
            continue
        block = ops[index - 5:index]
        require(len(block) == 5 and block[0].endswith(UTIL + '.translateMnoMap:Ljava/util/Map;')
                and block[0].startswith(('sget-object v0, ', 'sput-object v0, '))
                and block[3] == 'invoke-static {v2}, Ljava/lang/Integer;.valueOf:(I)Ljava/lang/Integer;'
                and block[4] == 'move-result-object v2', 'Unexpected carrier map insertion')
        name = get.fullmatch(block[1])
        number = re.fullmatch(r'const/(?:4|16) v2, #int (\d+)', block[2])
        require(name and number and name[1] not in mapping, 'Invalid carrier mapping')
        mapping[name[1]] = int(number[1])
    require(len(mapping) == len(set(mapping.values())) == 276 and
            all(0 < n <= 65535 for n in mapping.values()), 'Incomplete carrier numbers')
    return mapping


def by_network(rows, by_name):
    """Do not guess a subtype when a SIM qualifier could select a different profile."""
    groups = defaultdict(list)
    for row in rows:
        key = row['mccmnc']
        require(re.fullmatch(r'[0-9]{5,6}', key), 'Invalid home network')
        require(all(isinstance(row[k], str) for k in (*QUALIFIERS, 'mnoname')), 'Invalid carrier selector')
        name = row['mnoname'].partition('@')[0].casefold()
        default = not any(row[k] for k in QUALIFIERS)
        groups[key].append((by_name.get(name, 0), default))
    selected, counts = {}, Counter()
    for network, variants in groups.items():
        numbers = {n for n, _ in variants}
        if not any(default for _, default in variants):
            counts['qualified_only'] += 1
        elif len(numbers) != 1:
            counts['ambiguous'] += 1
        elif not next(iter(numbers)):
            counts['undefined'] += 1
        else:
            selected[network] = numbers.pop()
            counts['selected'] += 1
    return selected, dict(counts)


def runtime_policy(ops, names):
    """Find the one profile requiring an extra live VoPS verdict in this stock release."""
    require(len(ops) == 51 and sha256('\n'.join(ops).encode()).hexdigest() == POLICY_DIGEST,
            'Unverified supplementary-service policy')
    field = re.fullmatch(r'sget-object v1, ' + re.escape(MNO) + r'\.(\w+):' + re.escape(MNO), ops[27])
    require(field and field[1] in names and '.getVopsIndication:' in ops[42]
            and '.NOT_SUPPORTED:' in ops[44], 'Unknown supplementary-service policy')
    return names[field[1]]


def extract(data, dexdump='dexdump', *, with_policy=False):
    require(sha256(data).hexdigest() == APK_HASH, 'Unsupported IMS package revision')
    methods = read_methods(data, dexdump)
    names = carrier_names(methods[CONSTANTS + '.<clinit>'])
    codes = media_numbers(methods[TRANSLATOR + '.<clinit>'], methods[TRANSLATOR + '.translateMno'])
    require(codes.keys() <= names.keys(), 'Unknown carrier enum')
    with ZipFile(io.BytesIO(data)) as archive:
        rows = json.loads(archive.read('res/raw/mnomap.json'))['mnomap']
    # Stock also includes a laboratory-only identifier with a trailing nibble.
    # It must never become a decimal home PLMN by truncation.
    skipped = [r for r in rows if not re.fullmatch(r'[0-9]{5,6}', r['mccmnc'])]
    require(len(skipped) == 1 and skipped[0]['mnoname'].partition('@')[0] == 'LABSIM'
            and re.fullmatch('[0-9]{5}f', skipped[0]['mccmnc']), 'Unexpected non-network rows')
    result, totals = by_network([r for r in rows if r not in skipped],
                                {names[k]: code for k, code in codes.items()})
    require(sum(totals.values()) == 859 and len(result) == 509, 'Carrier mapping count mismatch')
    stats = dict(rows=len(rows), excluded=len(skipped), carrier_names=len(names),
                 carrier_numbers=len(codes), **totals)
    if with_policy:
        return result, stats, runtime_policy(methods[POLICY], names)
    return result, stats
