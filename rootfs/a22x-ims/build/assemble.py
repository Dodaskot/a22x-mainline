#!/usr/bin/env python3
"""Build a relocatable IMS service tree without contacting the phone or the network."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from make_profile import build, write_new

ROOT = Path(__file__).resolve().parents[1]
MODULES = ('a22x_ims', 'call_out', 'dialplan', 'ims', 'reg_event', 'reginfo', 'volte_in')


def assemble(target, profile):
    """Emit the user-space service files and a manifest for independent verification."""
    target = Path(target)
    target.mkdir(mode=0o700)
    built = []
    try:
        for name in MODULES:
            source = ROOT / 'src' / (name + '.py')
            code = source.read_bytes()
            compile(code, source.name, 'exec')
            write_new(target/source.name, code)
            built.append(target/source.name)
        write_new(target/'media-stock.json', profile)
        built.append(target/'media-stock.json')
        manifest = {f.name:sha256(f.read_bytes()).hexdigest() for f in sorted(built)}
        write_new(target/'SHA256SUMS', ''.join(digest+'  '+name+'\n' for name,digest in manifest.items()).encode())
        return manifest
    except BaseException:
        for path in built:
            path.unlink(missing_ok=True)
        try:
            target.rmdir()
        except OSError:
            pass
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--dexdump', default='dexdump')
    args = parser.parse_args()
    if args.output.exists() or args.output.is_symlink():
        parser.error('Output exists. Choose a new directory.')
    try:
        payload, channels, voices = build(args.apk, args.dexdump)
        manifest = assemble(args.output, payload)
    except (OSError, ValueError, KeyError) as err:
        parser.error('Build failed ('+type(err).__name__+'). Check input package, dexdump and output directory.')
    print(json.dumps(dict(files=len(manifest),media_networks=channels,voice_networks=voices,
                          profile=manifest['media-stock.json'])))


if __name__ == '__main__':
    main()
