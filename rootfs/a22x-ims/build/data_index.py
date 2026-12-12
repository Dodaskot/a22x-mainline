"""Merge only a validated data index from a separate local profile build."""
import json
import re

from carrier_codes import require


LIMIT = 4 << 20
FIELD = 'data_profiles_v1'
LABEL = re.compile('[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?')


def unique(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, 'Duplicate profile field')
        result[key] = value
    return result


def encode(obj):
    return json.dumps(obj, sort_keys=True, ensure_ascii=False, separators=(',', ':'), allow_nan=False)


def valid_apn(name):
    return (isinstance(name, str) and 1 <= len(name) <= 99 and
            all(LABEL.fullmatch(s) for s in name.split('.')))


def merge_index(payload, source):
    """Only import the data table. All voice and USSI settings come from the verified build."""
    with open(source, 'rb') as f:
        raw = f.read(LIMIT + 1)
    require(len(raw) <= LIMIT, 'Data profile too large')
    overlay = json.loads(raw, object_pairs_hook=unique)
    fresh = json.loads(payload, object_pairs_hook=unique)
    require(isinstance(overlay, dict) and isinstance(fresh, dict) and FIELD not in fresh
            and isinstance(fresh.get('ussi_by_plmn'), dict), 'Unexpected profile')
    rows = overlay.pop(FIELD, None)
    # Accept only the current base or its voice-only predecessor.
    allowed = (fresh, {k: v for k, v in fresh.items() if k != 'ussi_by_plmn'})
    require(any(encode(overlay) == encode(base) for base in allowed), 'Incompatible data profile')
    require(isinstance(rows, dict) and rows, 'Missing data index')
    for home, row in rows.items():
        require(re.fullmatch('[0-9]{5,6}', home), 'Invalid network code')
        require(row is None or (isinstance(row, list) and len(row) == 2 and
                row[0] in ('ip', 'ipv6', 'ipv4v6') and valid_apn(row[1])), 'Invalid data row')
    fresh[FIELD] = rows
    data = (encode(fresh) + '\n').encode()
    require(len(data) <= LIMIT, 'Merged profile too large')
    return data
