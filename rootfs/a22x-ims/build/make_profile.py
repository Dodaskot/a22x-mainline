#!/usr/bin/env python3
"""Build a local profile from the handset owner's Samsung package without executing it."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from carrier_codes import APK_HASH, extract, require
from media import media
from rules import select
from ussi import eligible, parse_settings

VOICE_DIGEST = 'f03dc1859875693836a596b2d02174b17d63032735f35ecc4d3495a2733ec4a2'
EXPECTED = 'ff019c555c50edb67d4acf11715ba39aa03aea82f0d64c3f84e94095eb9a4102'


def read_input(path):
    with open(path, 'rb') as src:
        data = src.read(16 * 1024 * 1024 + 1)
    require(hashlib.sha256(data).hexdigest() == APK_HASH, 'Unsupported IMS resource package')
    return data


def build(path, dexdump='dexdump'):
    data = read_input(path)
    codes, _, needs_vops = extract(data, dexdump, with_policy=True)
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        def rows(resource, key):
            return json.loads(archive.read('res/raw/' + resource + '.json').decode('utf-8-sig'))[key]
        networks, profiles = rows('mnomap', 'mnomap'), rows('imsprofile', 'profile')
        settings = parse_settings(archive.read('res/raw/globalsettings.json').decode('utf-8-sig'))
        voices, _ = select(networks, profiles)
    voices = {key: value for key, value in voices.items() if key in codes}
    result = media()
    result.update(mno_by_plmn=codes, voice_by_plmn=voices)
    base = (json.dumps(result, indent=2, sort_keys=True) + '\n').encode()
    require(hashlib.sha256(base).hexdigest() == VOICE_DIGEST, 'Unexpected voice profile digest')
    result['ussi_by_plmn'], _ = eligible(voices, networks, profiles, settings, needs_vops)
    payload = (json.dumps(result, indent=2, sort_keys=True) + '\n').encode()
    require(hashlib.sha256(payload).hexdigest() == EXPECTED, 'Unexpected profile digest')
    return payload, len(codes), len(voices)


def write_new(path, data):
    """Publish verified bytes only, without replacing an existing file or link."""
    path = Path(path)
    with tempfile.TemporaryDirectory(dir=path.parent) as temp:
        partial = Path(temp) / 'profile'
        with partial.open('xb') as out:
            out.write(data)
            out.flush()
            os.fsync(out.fileno())
        os.link(partial, path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--dexdump', default='dexdump')
    args = parser.parse_args()
    try:
        payload, channels, voices = build(args.apk, args.dexdump)
        write_new(args.output, payload)
    except FileExistsError:
        parser.error('Output exists. Choose a new path.')
    except (OSError, ValueError, KeyError) as error:
        parser.error('Local build failed (' + type(error).__name__ + '). Check the input hash, dexdump and output directory.')
    print(json.dumps(dict(media_networks=channels, voice_networks=voices, sha256=EXPECTED)))


if __name__ == '__main__':
    main()
