"""Assemble a private, deterministic userspace archive. No installation or hardware access."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import struct
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parent.parent
MODEM = 'usr/local/lib/a22x-modem/'
VOLTE = 'usr/local/lib/a22x-volte/'
HFP = 'usr/local/libexec/a22x-hfp/'
SIM = 'usr/local/bin/a22x-sim'
SYSTEM = 'etc/systemd/system/'
AUDIO = 'usr/share/dbus-1/services/org.mobian_project.CallAudio.service'
EXECUTABLE = {MODEM+'a22x-voice', HFP+'a22x-hfp-bridge'}
PROFILE = 'media-stock.json'
VOICE = 'ff019c555c50edb67d4acf11715ba39aa03aea82f0d64c3f84e94095eb9a4102'
IMS = {'a22x_ims.py', 'ims.py', 'volte_in.py', 'call_out.py', 'dialplan.py', 'reginfo.py', 'reg_event.py'}
LIMIT = 4 << 20


def require(ok, why):
    if not ok:
        raise ValueError(why)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and 0 < info.st_size <= LIMIT, 'input type or size')
    fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC)
    with os.fdopen(fd, 'rb') as src:
        body = src.read(LIMIT+1)
        end = os.fstat(fd)
    require(os.path.samestat(info, end) and len(body) == info.st_size == end.st_size
            and info.st_mtime_ns == end.st_mtime_ns and info.st_ctime_ns == end.st_ctime_ns,
            'input changed')
    return body


def unique(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, 'duplicate profile key')
        result[key] = value
    return result


def profile(data):
    doc = json.loads(data, object_pairs_hook=unique)
    require(type(doc) is dict, 'profile type')
    index = doc.pop('data_profiles_v1', None)
    canonical = (json.dumps(doc, indent=2, sort_keys=True, allow_nan=False)+'\n').encode()
    require(digest(canonical) == VOICE, 'base voice profile')
    require(type(index) is dict and index, 'missing local data index')
    label = re.compile('[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?')
    for key, row in index.items():
        require(re.fullmatch('[0-9]{5,6}', key), 'network key')
        if row is not None:
            require(type(row) is list and len(row) == 2 and row[0] in ('ip', 'ipv6', 'ipv4v6')
                    and type(row[1]) is str and 0 < len(row[1]) <= 99
                    and all(label.fullmatch(s) for s in row[1].split('.')), 'access point row')


def paths():
    sources = {
        HFP+'d16_select.py': 'a22x-audio/hfp/d16_select.py',
        SIM: 'a22x-sim/a22x-sim',
        VOLTE+'ims-up.sh': 'a22x-controller/ims-up.sh',
        SYSTEM+'a22x-sim.service': 'a22x-sim/a22x-sim.service',
        AUDIO: 'a22x-controller/'+Path(AUDIO).name,
    }
    for n in ('a22x-modem.service', 'a22x-modemd.service'):
        sources[SYSTEM+n] = 'a22x-controller/'+n
    for folder, names in [
        ('a22x-controller', ('a22x-modem', 'a22x-modemd.py', 'firewall.sh')),
        ('a22x-audio', ('a22x-voice', 'd16_route.py', 'a22x-callaudio')),
        ('a22x-messaging', ('a22x-notify.py', 'a22x_mms.py', 'a22x_sms.py')),
    ]:
        for name in names:
            sources[MODEM+name] = folder+'/'+name
    return sources


def collect(ims, ims_sha256, bridge, bridge_sha256):
    require(not ims.is_symlink() and {p.name for p in ims.iterdir()} == IMS | {PROFILE, 'SHA256SUMS'},
            'unexpected IMS directory')
    parts = {n: read(ims/n) for n in IMS | {PROFILE}}
    sums = ''.join(digest(parts[n])+'  '+n+'\n' for n in sorted(parts)).encode()
    require(read(ims/'SHA256SUMS') == sums and digest(sums) == ims_sha256, 'IMS build identity')
    for n in IMS:
        require(parts[n] == read(ROOT/'a22x-ims/src'/n), 'IMS sources differ')
    profile(parts[PROFILE])
    elf = read(bridge)
    require(digest(elf) == bridge_sha256 and len(elf) >= 64 and elf[:7] == b'\x7fELF\x02\x01\x01'
            and struct.unpack_from('<HHI', elf, 16) == (3, 183, 1)
            and b'/lib/ld-linux-aarch64.so.1\x00' in elf, 'ARM64 bridge identity')
    files = {path: read(ROOT/name) for path, name in paths().items()}
    files.update({VOLTE+k: v for k, v in parts.items()})
    files[HFP+'a22x-hfp-bridge'] = elf
    require(len(files) == 25, 'incomplete layout')
    for path, data in files.items():
        if not path.endswith(('.service', '.sh', '.json', '/a22x-hfp-bridge')):
            compile(data, path, 'exec')
    return files


def archive(files):
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode='w:', format=tarfile.USTAR_FORMAT) as tar:
        for path, body in sorted(files.items()):
            item = tarfile.TarInfo(path)
            item.size = len(body)
            item.mode = 0o755 if path in EXECUTABLE else 0o644
            item.mtime = 0
            tar.addfile(item, io.BytesIO(body))
    result = out.getvalue()
    validate(result, files)
    return result


def validate(data, expected):
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:') as tar:
        found = set()
        for item in tar:
            name = item.name
            require(name in expected and name not in found and item.type == tarfile.REGTYPE
                    and not item.linkname and item.size == len(expected[name]) and item.uid == item.gid == 0
                    and item.mode == (0o755 if name in EXECUTABLE else 0o644), 'archive metadata')
            require(tar.extractfile(item).read() == expected[name], 'archive bytes')
            found.add(name)
        require(found == set(expected), 'archive contents')


def write_new(output, data):
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        draft = Path(temp)/'candidate'
        with draft.open('xb') as out:
            out.write(data)
            out.flush()
            os.fsync(out.fileno())
        require(draft.read_bytes() == data, 'archive readback')
        os.link(draft, output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--ims', type=Path, required=True)
    parser.add_argument('--ims-sha256', required=True, help='approved digest of IMS SHA256SUMS')
    parser.add_argument('--bridge', type=Path, required=True)
    parser.add_argument('--bridge-sha256', required=True)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    try:
        require(not os.path.lexists(args.output), 'output exists')
        require(not args.output.resolve().is_relative_to(ROOT.parent), 'output in source tree')
        files = collect(args.ims, args.ims_sha256, args.bridge, args.bridge_sha256)
        data = archive(files)
        write_new(args.output, data)
    except (OSError, ValueError, RecursionError, SyntaxError, tarfile.TarError) as err:
        parser.error('Could not package this build ('+type(err).__name__+'). Check inputs and destination.')
    print(json.dumps(dict(program_files=21, service_files=4, sha256=digest(data))))


if __name__ == '__main__':
    main()
