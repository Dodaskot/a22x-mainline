#!/usr/bin/env python3
"""Read-only, offline checks for the A22x controller and its audio dependencies."""
import argparse
from collections import deque
from contextlib import contextmanager, ExitStack
from hashlib import sha256
import json
import os
import re
import stat
import struct

REVISION = '8b28bd2c5f0eb90b2b44b31456fe24291d89931a'
IMAGES = {'debian-13': 'debian', 'ubuntu-26.04': 'ubuntu', 'ubuntu-24.04': 'ubuntu', 'fedora-45': 'fedora', 'archlinuxarm': 'arch', 'manjaro-minimal': 'manjaro', 'manjaro-phosh': 'manjaro', 'manjaro-plasma': 'manjaro', 'mobian-phosh': 'mobian', 'mobian-plasma': 'mobian'}
KERNEL = ('7.2.0-a22x+', '#166 SMP PREEMPT Tue Dec  1 12:00:00 UTC 2026')
PROVIDER_HASHES = ('666ab5c7db1b097527b5f645b61a81f4df112e3b2f447362e05c6f42c3f882c4', 'c4cc11d40b619900e54ed272d116c9cc4a55a17034ee3bb239c8679423b03ad1', '49b4507a51e7b46e724710c34a68769a62c5b2ebd1bf5867cea2a213fc3a16a0')
STANDARD = {
    '/etc/systemd/system/a22x-modem.service': 'f18a5742e70974a82d8ed8f3760b6fa7df8f4e07864b2d3fe36428be1931a67e',
    '/etc/systemd/system/a22x-modemd.service': '20f9a83755f2801ddbd73bc33874fe8c8901833ea77de8ecaa7f9b77805f82a4',
    '/etc/systemd/system/a22x-sim.service': '7468dd155250af838a2860cf0c018d9de13cc6b54355feae85a10082dd57d9ce',
    '/usr/local/bin/a22x-sim': '77c68cc476a5afee1cdd2cf88813108d8fa484c1518b05ff60e4642bb559c42d',
    '/usr/local/lib/a22x-modem/a22x-callaudio': '1a36f70c3daac2b25bd8f4df989f6e8c8ab71388d7d9a5bd29638d7725cee1ae',
    '/usr/local/lib/a22x-modem/a22x-modem': '8b86699302a0a321f5e428573773caf93e66fd84bc206e8719ce33dd257b36ce',
    '/usr/local/lib/a22x-modem/a22x-modemd.py': 'ee70280b6ecdc09b88324fca91e4f40124f81b07f3c5602c4bbbbc9432cb51c6',
    '/usr/local/lib/a22x-modem/a22x-notify.py': 'd59ac12d1c151c76dc020f745e11d12f9e4b14d965ddb4bb1112555dc7c0e6d7',
    '/usr/local/lib/a22x-modem/a22x-voice': 'ae5f43dcfe94538c6c80ef01f026d21269aaf03b10737e70d7a03adc5319aab1',
    '/usr/local/lib/a22x-modem/a22x_mms.py': '5de30b17bf2f858da83ae8ae73b860ace01f5f14efdd64ce6fde9f986903e0ba',
    '/usr/local/lib/a22x-modem/a22x_sms.py': '9cc32f59d6ef4a2e0277a90393bbe6e63cc8a965b08bf6098ee70c12fa35999f',
    '/usr/local/lib/a22x-modem/d16_route.py': '4c6d944bd78bd1e9393dd443245a35e04270cf7eabf004f998e44e946067ebe0',
    '/usr/local/lib/a22x-modem/firewall.sh': '399b309837743c64d453eaf96f28b12de316346dc31a8148e28ccbda77c5fa87',
    '/usr/local/lib/a22x-volte/a22x_ims.py': 'a504f5bacc7fc516d49aeb6ff3cd8ba59bad76da33eadb6e4a97dd08e1ca1200',
    '/usr/local/lib/a22x-volte/call_out.py': '2cd14c521b981477852f480be353d1252ac3c529aab4a5fcb525862e74e1aa6f',
    '/usr/local/lib/a22x-volte/dialplan.py': '8b2636b3638effce90fcc7d2f84acd1300116b481d1de3bbe335054405a03cad',
    '/usr/local/lib/a22x-volte/ims-up.sh': 'e36f12ee5fc8e860fabb914e5a628bbf2df35c130bec3061955bc336bb8478c6',
    '/usr/local/lib/a22x-volte/ims.py': '4dffe2cadb7600f65f07886772d9a4abc930d252a3979d03e335ab7b4ad5f249',
    '/usr/local/lib/a22x-volte/reg_event.py': '4dcb89e7a31dbfeb5fa2cbb9a104064e922dfc267de428bd34a0a8ba7af7deeb',
    '/usr/local/lib/a22x-volte/reginfo.py': '05a132e8e406f8835e9172d4e5963f4d686eacc832d295dd8c770d02247071c9',
    '/usr/local/lib/a22x-volte/volte_in.py': '259bdaf287839ca650c70a5d7d266be3eeb88415a690cb55f3ce3dc23355108b',
    '/usr/local/libexec/a22x-hfp/d16_select.py': 'c04c1bf813295a3cc5446b0abdedcc423fd8c97dc55208b4efc3aa34dfebe1d8',
    '/usr/share/dbus-1/services/org.mobian_project.CallAudio.service': '8caafda84cd8a254b699a01413810007a263d47fe2e5a35c6554a1612e1c8879',
}
INBOX = {
    '/etc/systemd/system/a22x-sms-store.service': '83dc8387d608907123bdae49f4409adb918e7318db6f8617ebdf362ecdfdaac7',
    '/usr/local/lib/a22x-modem/sms_events.py': '3fb31b141a061b673f7160d8038335631981666717708967b4ee95fa06259a9b',
    '/usr/local/lib/a22x-modem/sms_store.py': '31f97caa28bd194dca43bfa2ca2e3bbf27002f6200ce2935e34692c36222803c',
}

MODEM = '/usr/local/lib/a22x-modem/'
IMS = '/usr/local/lib/a22x-volte/'
BRIDGE = '/usr/local/libexec/a22x-hfp/a22x-hfp-bridge'
PROVIDER = '/usr/lib/aarch64-linux-gnu/calls/plugins/provider/mm/libmm.so'
SYSTEM = '/etc/systemd/system/'
UNIT_DIRS = (SYSTEM, '/usr/local/lib/systemd/system/', '/usr/lib/systemd/system/')
UCM = '/usr/share/alsa/ucm2/'
CARD = UCM+'MediaTek/mt6833/mt6359-sia8109/'
CARD_NAME = 'mt6833-mt6359.conf'
CARD_ALIAS = UCM+'conf.d/mt6833_mt6359/'+CARD_NAME
LOADER = '/lib/ld-linux-aarch64.so.1'
NEEDED = frozenset({'libpipewire-0.3.so.0', 'libasound.so.2', 'libsamplerate.so.0',
                    'libm.so.6', 'libc.so.6', 'ld-linux-aarch64.so.1'})
PATHS = ('/usr/sbin/', '/usr/bin/', '/sbin/', '/bin/')
COMMANDS = ('systemctl', 'systemd-inhibit', 'sleep', 'insmod', 'rmmod', 'ip', 'nmcli',
            'NetworkManager', 'iptables', 'ip6tables', 'sysctl', 'grep', 'cat',
            'aplay', 'arecord', 'amixer', 'sh', 'python3')
FIXED = ('/usr/bin/python3', '/usr/bin/env', '/bin/sh', '/usr/bin/amixer',
         '/usr/bin/pw-dump', '/usr/lib/systemd/systemd')
DISTROS = {'debian': ('debian',), 'ubuntu': ('ubuntu',), 'mobian': ('debian','mobian'),
           'fedora': ('fedora',), 'arch': ('arch','archarm','archlinuxarm'),
           'manjaro': ('manjaro','manjaro-arm')}
VERSIONS = {'debian-13':'13','ubuntu-24.04':'24.04','ubuntu-26.04':'26.04',
            'fedora-45':'45','mobian-phosh':'13','mobian-plasma':'13'}
SONAME = re.compile(r'(?:lib|ld-)[A-Za-z0-9._+-]{1,120}\.so(?:\.[0-9]+)*')
ELF_COMMAND = re.compile(r'/(?:usr/)?s?bin/[a-zA-Z0-9._+-]+')
LIVE = ('actual_boot_identity','module_and_data_provenance','user_and_bus_policy',
        'sms_owner','python_imports_and_unshare','loader_cache_and_symbol_relocations',
        'network_and_ims','session_audio_and_calls','service_start_and_power')


class Blocked(Exception):
    pass


def need(condition, reason):
    if not condition:
        raise Blocked(reason)


def parts(path):
    return [word for word in path.split('/') if word and word != '.']


class Tree:
    """Resolve paths component by component under one stable offline directory."""
    FLAGS = os.O_PATH | os.O_CLOEXEC | os.O_NOFOLLOW

    def __init__(self, path):
        target = os.fspath(path)
        need(type(target) is str and target.startswith('/') and parts(target)
             and '..' not in parts(target), 'inactive-root')
        fd = os.open('/', self.FLAGS | os.O_DIRECTORY)
        try:
            host = os.fstat(fd)
            for word in parts(target):
                child = os.open(word, self.FLAGS | os.O_DIRECTORY, dir_fd=fd)
                os.close(fd)
                fd = child
            self.stat = os.fstat(fd)
            need(not os.path.samestat(host, self.stat), 'inactive-root')
        except BaseException:
            os.close(fd)
            raise
        self.fd = fd
        self.budget = 64 << 20

    def close(self):
        os.close(self.fd)

    @contextmanager
    def entry(self, path, *, links=True):
        need(path.startswith('/'), 'slot-path')
        names, stack, todo = [], [self.fd], deque(parts(path))
        hops = 0
        with ExitStack() as opened:
            while todo:
                name = todo.popleft()
                if name == '..':
                    need(names, 'slot-escape')
                    names.pop()
                    stack.pop()
                    continue
                need(names or name in ('usr','etc','bin','sbin','lib','lib64'), 'slot-outside')
                need(len(names) < 32 and len(todo) < 128, 'slot-depth')
                fd = os.open(name, self.FLAGS, dir_fd=stack[-1])
                opened.callback(os.close, fd)
                info = os.fstat(fd)
                need(info.st_dev == self.stat.st_dev, 'slot-mount')
                if stat.S_ISLNK(info.st_mode):
                    hops += 1
                    need(links and hops <= 32, 'slot-link')
                    target = os.readlink('', dir_fd=fd)
                    if target.startswith('/'):
                        stack, names = [self.fd], []
                    todo.extendleft(reversed(parts(target)))
                    continue
                need(not todo or stat.S_ISDIR(info.st_mode), 'slot-component')
                stack.append(fd)
                names.append(name)
            need(names, 'slot-empty')
            yield stack, os.fstat(stack[-1]), '/' + '/'.join(names)

    def exists(self, path, *, links=True, directory=False):
        try:
            with self.entry(path, links=links) as (_, info, _):
                return (stat.S_ISDIR(info.st_mode) if directory else
                        stat.S_ISREG(info.st_mode) and info.st_size > 0 and info.st_nlink == 1)
        except FileNotFoundError:
            return False

    def names(self, path):
        with self.entry(path, links=False) as (stack, info, _):
            need(stat.S_ISDIR(info.st_mode), 'package-directory')
            fd = os.open('.', os.O_CLOEXEC | os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW,
                         dir_fd=stack[-1])
            try:
                with os.scandir(fd) as entries:
                    result = []
                    for item in entries:
                        need(len(result) < 256, 'package-directory')
                        result.append(item.name)
                    return result
            finally:
                os.close(fd)

    @contextmanager
    def file(self, path, *, allowed=None, execute=False, session=False):
        with self.entry(path, links=allowed is not None) as (stack, info, canonical):
            need((canonical == path if allowed is None else allowed(canonical)), 'slot-destination')
            need(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and
                 0 < info.st_size <= 256 << 20, 'slot-file')
            need(not execute or info.st_mode & 0o111, 'not-executable')
            if session:
                need(info.st_mode & 0o004 and (not execute or info.st_mode & 0o001)
                     and all(os.fstat(fd).st_mode & 0o001 for fd in stack[1:-1]), 'session-mode')
            fd = os.open(canonical.rsplit('/',1)[1],
                         os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC,
                         dir_fd=stack[-2])
            try:
                need(os.path.samestat(info, os.fstat(fd)), 'slot-race')
                def read(offset, size):
                    need(0 <= offset <= info.st_size and 0 <= size <= info.st_size-offset
                         and size <= 4 << 20 and size <= self.budget, 'read-limit')
                    self.budget -= size
                    data = os.pread(fd, size, offset)
                    need(len(data) == size, 'slot-short')
                    return data
                yield read, info, canonical
                now = os.fstat(fd)
                need((info.st_size,info.st_ctime_ns) == (now.st_size,now.st_ctime_ns), 'slot-race')
            finally:
                os.close(fd)

    def digest(self, path, **options):
        with self.file(path, **options) as (read, info, _):
            return sha256(read(0, info.st_size)).hexdigest()


def version_hash(label):
    value = 0
    for octet in label.encode('ascii'):
        value = (value << 4) + octet
        high = value & 0xf0000000
        value = (value ^ (high >> 24)) & 0x0fffffff
    return value


def elf(read, size, *, executable=False, dynamic=False):
    """Read ELF headers and dynamic names only. Never invoke a target loader."""
    head = struct.unpack('<16sHHIQQQIHHHHHH', read(0,64))
    ident, kind, machine, version, entry, offset = head[:6]
    need(ident[:7] == b'\x7fELF\x02\x01\x01' and machine == 183 and version == 1
         and kind in ((2,3) if executable else (3,)), 'elf-architecture')
    ehsize, phsize, count = head[8:11]
    need(ehsize == 64 and phsize == 56 and 1 <= count <= 512 and offset >= 64, 'elf-layout')
    headers = list(struct.iter_unpack('<IIQQQQQQ',read(offset, count * phsize)))
    loads = []
    interp = None
    data = None
    for ptype, flags, begin, addr, _, length, memory, align in headers:
        need(begin <= size and length <= size-begin, 'elf-segment')
        if ptype == 1:
            need(length <= memory, 'elf-load')
            loads.append((begin,addr,length,flags))
        if ptype == 3:
            need(interp is None and 1 < length <= 256, 'elf-interpreter')
            interp = read(begin, length)
            need(interp == LOADER.encode('ascii') + b'\0', 'elf-interpreter')
        if ptype == 2:
            need(data is None and 0 < length <= 65536 and length % 16 == 0, 'elf-dynamic')
            data = (begin,length)
    need(loads and any(flags & 1 for _,_,_,flags in loads), 'elf-load')
    if executable:
        need(any(flags & 1 and addr <= entry < addr + length for _,addr,length,flags in loads),
             'elf-entry')
        need((data is None and kind == 2) or (data is not None and interp is not None),
             'elf-interpreter')
    if not dynamic:
        return None
    need(data is not None and (not executable or kind == 3), 'elf-dynamic')
    begin,length = data
    need(any(start <= begin and begin+length <= start+n for start,_,n,_ in loads), 'elf-dynamic')
    tags = {}
    for key, value in struct.iter_unpack('<qQ',read(begin,length)):
        if key == 0:
            break
        need(key not in (15,29,0x7ffffffd,0x7fffffff,0x6ffffefa,0x6ffffefb,0x6ffffefc)
             and not (key == 0x6ffffffb and value & 0x800), 'elf-search-policy')
        if key in (1,5,10,14,0x6ffffffe,0x6fffffff,0x6ffffffc,0x6ffffffd):
            tags.setdefault(key,[]).append(value)
    else:
        raise Blocked('elf-termination')
    need(len(tags.get(5,())) == len(tags.get(10,())) == 1 and len(tags.get(14,())) <= 1,
         'elf-string-table')
    start, length = tags[5][0], tags[10][0]
    need(0 < length <= 4 << 20, 'elf-string-table')
    def mapped(address, count):
        matches = [begin + address-addr for begin,addr,n,_ in loads
                   if addr <= address and address+count <= addr+n]
        need(len(matches) == 1, 'elf-mapping')
        return read(matches[0],count)
    strings = mapped(start,length)
    def string(at):
        end = strings.find(b'\0',at,at+161) if at < len(strings) else -1
        need(end > at, 'elf-name')
        text = strings[at:end].decode('ascii')
        need(re.fullmatch(r'[A-Za-z0-9._+-]{1,159}',text), 'elf-token')
        return text
    def name(at):
        text = string(at)
        need(SONAME.fullmatch(text) and '..' not in text, 'elf-name')
        return text
    required = tuple(name(value) for value in tags.get(1,()))
    need(len(set(required)) == len(required) <= 128, 'elf-dependencies')
    identity = name(tags[14][0]) if 14 in tags else None
    requested, provided = set(), set()
    remaining = 4096
    # Elf64_Verneed and Elf64_Verdef use virtual addresses and relative links.
    for key, definition in ((0x6ffffffe,False),(0x6ffffffc,True)):
        if key not in tags and key+1 not in tags:
            continue
        need(len(tags.get(key,())) == len(tags.get(key+1,())) == 1, 'elf-version-table')
        at, count = tags[key][0], tags[key+1][0]
        need(0 < count <= 512, 'elf-version-table')
        for index in range(count):
            if definition:
                revision,_,_,number,checksum,aux,step = struct.unpack('<HHHHIII',mapped(at,20))
                width, element = 20, 8
            else:
                revision,number,filename,aux,step = struct.unpack('<HHIII',mapped(at,16))
                owner = name(filename)
                need(owner in required, 'elf-version-owner')
                width, element = 16, 16
            need(revision == 1 and aux >= width and 0 < number <= remaining, 'elf-version-table')
            remaining -= number
            here = at+aux
            for i in range(number):
                if definition:
                    label,delta = struct.unpack('<II',mapped(here,element))
                    if i == 0:
                        version_name = string(label)
                        need(version_hash(version_name) == checksum, 'elf-version-hash')
                        provided.add(version_name)
                else:
                    checksum,_,_,label,delta = struct.unpack('<IHHII',mapped(here,element))
                    version_name = string(label)
                    need(version_hash(version_name) == checksum, 'elf-version-hash')
                    requested.add((owner,version_name))
                need((delta == 0 if i+1 == number else delta >= element), 'elf-version-chain')
                here += delta
            need((step == 0 if index+1 == count else step >= width), 'elf-version-chain')
            at += step
    return required, identity, requested, provided


def library_path(family):
    if family in ('ubuntu','debian','mobian'):
        return '/usr/lib/aarch64-linux-gnu/'
    return '/usr/lib64/' if family == 'fedora' else '/usr/lib/'


def audio_dependencies(tree, directory, installed):
    """Resolve the reviewed HFP dependencies and all transitive DT_NEEDED edges."""
    def library(path):
        base, _, leaf = path.rpartition('/')
        return (base+'/' == directory or
                path == '/usr/lib/ld-linux-aarch64.so.1') and SONAME.fullmatch(leaf)
    with tree.file(LOADER, allowed=library, execute=True, session=True) as (read, st, _):
        loader = st
        elf(read, st.st_size, dynamic=True)
    direct = sorted(NEEDED)
    expected, available = set(), set()
    if installed:
        with tree.file(BRIDGE, execute=True, session=True) as (read, st, _):
            direct, _, versions, _ = elf(read, st.st_size, executable=True, dynamic=True)
            expected.update(versions)
            need(set(direct) == NEEDED, 'bridge-direct-set')
    queue = deque(direct)
    seen = set()
    edges = len(direct)
    while queue:
        name = queue.popleft()
        if name in seen:
            continue
        need(len(seen) < 128, 'elf-closure')
        seen.add(name)
        filename = directory + name
        if name == LOADER.rsplit('/',1)[1] and not tree.exists(filename):
            filename = LOADER
        try:
            with tree.file(filename, allowed=library, session=True) as (read, st, _):
                requires, soname, versions, defined = elf(read, st.st_size, dynamic=True)
                need(soname is None or soname == name, 'elf-soname')
                expected.update(versions)
                available.update((name,v) for v in defined)
                if name == LOADER.rsplit('/',1)[1]:
                    need(os.path.samestat(loader, st), 'loader-mismatch')
                queue.extend(requires)
                edges += len(requires)
        except FileNotFoundError:
            raise Blocked('library-missing' if name in NEEDED else 'transitive-missing') from None
    need(expected <= available, 'elf-unsatisfied-version')
    return dict(direct=len(direct), objects=len(seen), edges=edges, version_pairs=len(expected))


def platform(tree, image):
    path = '/etc/os-release' if tree.exists('/etc/os-release') else '/usr/lib/os-release'
    with tree.file(path, allowed=lambda p:p in ('/etc/os-release','/usr/lib/os-release')) as (read,st,_):
        need(st.st_size <= 65536, 'os-metadata')
        entries = {}
        for line in read(0,st.st_size).decode('utf-8').splitlines():
            key, eq, value = line.partition('=')
            if key in ('ID','VERSION_ID'):
                need(eq and key not in entries, 'os-metadata')
                value = value.strip()
                if len(value) >= 2 and value[0] in ('"',"'") and value[-1] == value[0]:
                    value = value[1:-1]
                need(re.fullmatch(r'[a-z0-9._-]{1,64}',value), 'os-metadata')
                entries[key] = value
    need(entries.get('ID') in DISTROS[IMAGES[image]], 'os-family')
    if image in VERSIONS:
        need(entries.get('VERSION_ID') == VERSIONS[image], 'os-release')
    need(os.readlink('lib',dir_fd=tree.fd) == 'usr/lib', 'lib-layout')
    with tree.entry('/sbin/init') as (_,_,target):
        need(target == '/usr/lib/systemd/systemd', 'systemd-init')


def power_broker(tree):
    """Check the foreground launcher used by the A22x sleep profile."""
    for folder in UNIT_DIRS:
        try:
            with tree.file(folder+'t2-powerd.service') as (read,info,_):
                need(info.st_size <= 65536, 'unit-size')
                unit = read(0,info.st_size)
            break
        except FileNotFoundError:
            continue
    else:
        raise Blocked('unit-t2-powerd')
    # This profile has a single, direct ExecStart. Do not interpret shell,
    # specifiers, systemd continuations, environment files or drop-ins.
    section = None
    starts = []
    for raw in unit.split(b'\n'):
        line = raw.strip()
        if not line or line.startswith((b'#',b';')):
            continue
        need(not line.endswith(b'\\') and b'\0' not in line, 'launcher')
        if line.startswith(b'['):
            section = line
            continue
        key, separator, value = line.partition(b'=')
        if section == b'[Service]' and separator and key.strip() == b'ExecStart':
            starts.append(value.split())
    need(len(starts) == 1 and len(starts[0]) == 2 and starts[0][1] == b'-f' and
         starts[0][0] in (b'/usr/local/bin/t2-powerd', b'/usr/bin/t2-powerd'), 'launcher')
    executable = starts[0][0].decode('ascii')
    try:
        with tree.file(executable, execute=True) as (read,info,_):
            elf(read, info.st_size, executable=True)
    except FileNotFoundError:
        raise Blocked('binary') from None
    need(tree.exists('/etc/t2-powerd.conf', links=False), 'config')


def platform_assets(tree):
    for tool in ('dbus-broker','dbus-daemon'):
        if any(tree.exists(folder+tool) for folder in PATHS):
            lookup(tree,tool)
            break
    else:
        raise Blocked('bus-command')
    for unit in ('dbus','NetworkManager','systemd-logind'):
        for folder in UNIT_DIRS:
            path = folder+unit+'.service'
            try:
                with tree.entry(path) as (_,info,canonical):
                    need(re.fullmatch(r'/(?:etc|usr/(?:local/)?lib)/systemd/system/[A-Za-z0-9._@+-]+[.]service',
                                      canonical) and stat.S_ISREG(info.st_mode) and info.st_size,
                         'unit-'+unit)
                    break
            except FileNotFoundError:
                continue
        else:
            raise Blocked('unit-'+unit)
    for name in ('serviceproviders.xml','apns-conf.xml'):
        need(tree.exists('/usr/share/mobile-broadband-provider-info/'+name,links=False), 'providers-'+name)
    need(tree.exists(UCM+'ucm.conf',links=False), 'alsa-profile')
    for include in ('lib/card-init.conf','lib/ctl-remap.conf'):
        need(tree.exists(UCM+include,links=False), 'alsa-'+include.split('/')[-1])
    for name in (CARD_NAME,'HiFi.conf','init.conf'):
        need(tree.exists(CARD+name,links=False), 'alsa-'+name)
    try:
        with tree.entry(CARD_ALIAS) as (_,_,target):
            need(target == CARD+CARD_NAME, 'alsa-lookup')
    except FileNotFoundError:
        raise Blocked('alsa-lookup') from None


def command(tree, path):
    def allowed(p):
        return ELF_COMMAND.fullmatch(p) or p == '/usr/lib/systemd/systemd'
    with tree.file(path, allowed=allowed, execute=True, session=path in
                   ('/usr/bin/python3','/usr/bin/pw-dump')) as (read,st,target):
        elf(read, st.st_size, executable=True)
        return target


def lookup(tree, name):
    for directory in PATHS:
        if tree.exists(directory+name):
            return command(tree, directory+name)
    raise Blocked('missing')


def python_support(tree, directory, minor):
    need(minor >= 12, 'unshare-unconfirmed')
    packages = ['/usr/lib/python3/dist-packages', directory+'python3.'+str(minor)+'/site-packages',
                '/usr/lib/python3.'+str(minor)+'/site-packages']
    found = False
    for base in dict.fromkeys(packages):
        folder = base+'/gi'
        if not tree.exists(folder+'/__init__.py', links=False):
            continue
        compatible = [name for name in tree.names(folder)
                      if re.fullmatch(r'_gi(?:\.cpython-3'+str(minor)+r'-(?:aarch64|arm64)[a-zA-Z0-9_-]*|\.abi3)?\.so',name)]
        need(len(compatible) == 1, 'gi-abi')
        with tree.file(folder+'/'+compatible[0], session=True) as (read,st,_):
            elf(read, st.st_size)
        found = True
        break
    need(found, 'gi-module')
    for typename in ('Gio','GLib','GObject'):
        need(tree.exists(directory+'girepository-1.0/'+typename+'-2.0.typelib', links=False),
             'gi-'+typename)


def verify_payload(tree, layout):
    pins = STANDARD | (INBOX if layout == 'inbox' else {})
    for path, digest in pins.items():
        session = path.endswith(('/a22x-callaudio','/d16_select.py','CallAudio.service'))
        try:
            actual = tree.digest(path, execute=path == MODEM+'a22x-voice', session=session)
        except FileNotFoundError:
            raise Blocked('missing.'+path.rsplit('/',1)[1]) from None
        need(actual == digest, 'changed.'+path.rsplit('/',1)[1])
        if path.startswith(SYSTEM):
            unit = path.rsplit('/',1)[1]
            link = SYSTEM+'multi-user.target.wants/'+unit
            try:
                with tree.entry(link) as (_,_,resolved):
                    need(resolved == path, 'enablement.'+unit)
            except FileNotFoundError:
                raise Blocked('enablement.'+unit) from None
    # Metadata alone cannot validate a locally generated data profile.
    need(tree.exists(IMS+'media-stock.json', links=False), 'profile-metadata')
    need(not tree.exists(MODEM+'volte', directory=True, links=False), 'shadow-ims')
    return len(pins)


def provider_state(tree):
    try:
        # The controller checks this one exact path and refuses a final link.
        result = tree.digest(PROVIDER)
        return 'approved-digest' if result in PROVIDER_HASHES else 'unapproved-digest'
    except FileNotFoundError:
        return 'missing-exact-path'
    except (OSError, Blocked):
        return 'unverified-path'


def check(root, image, *, kernel, layout='standard', phase='installed', cs_multi=False):
    """Report scoped static checks. Every path except root is relative to that tree."""
    report = dict(schema=1, revision=REVISION, status='BLOCKED', hardware='NOT_RUN',
                  issues=[], pending=list(LIVE))
    problems = report['issues']
    if (type(image) is not str or image not in IMAGES or layout not in ('standard','inbox')
            or phase not in ('prerequisites','installed') or type(cs_multi) is not bool):
        problems.append('unknown-selection')
        return report
    report.update(image=image, layout=layout, phase=phase)
    if type(kernel) is not tuple or kernel != KERNEL:
        problems.append('launcher.kernel-contract')
    try:
        tree = Tree(root)
    except (Blocked,OSError,ValueError,TypeError):
        problems.append('inactive-root')
        return report

    def inspect(component, function, *args):
        try:
            return function(*args)
        except FileNotFoundError:
            problems.append(component+'.missing')
        except Blocked as error:
            problems.append(component+'.'+str(error))
        except (OSError, ValueError, UnicodeError, struct.error):
            problems.append(component+'.unreadable')
        return None

    try:
        directory = library_path(IMAGES[image])
        inspect('platform',platform,tree,image)
        inspect('prerequisite',platform_assets,tree)
        inspect('power',power_broker,tree)
        tools = {}
        for path in FIXED:
            tools[path] = inspect('absolute.'+path.rsplit('/',1)[1],command,tree,path)
        for name in COMMANDS:
            target = inspect('tool.'+name,lookup,tree,name)
            if name in ('python3','amixer','sh'):
                declared = '/bin/sh' if name == 'sh' else '/usr/bin/'+name
                if target and tools[declared] and target != tools[declared]:
                    problems.append('tool.'+name+'.shadow')
        python = tools['/usr/bin/python3']
        if python:
            version = re.fullmatch(r'/usr/bin/python3\.([0-9]{1,2})',python)
            if not version:
                problems.append('python.version-unknown')
            else:
                inspect('python',python_support,tree,directory,int(version[1]))
        report['hfp'] = inspect('hfp',audio_dependencies,tree,directory,phase=='installed')
        if phase == 'installed':
            report['verified_public_files'] = inspect('payload',verify_payload,tree,layout)
        report['cs_provider'] = provider_state(tree)
        if cs_multi and report['cs_provider'] != 'approved-digest':
            problems.append('desktop.cs-provider')
    finally:
        tree.close()
    if not problems:
        report['status'] = 'OFFLINE_PASS'
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__,allow_abbrev=False)
    parser.add_argument('--root',required=True,help='absolute path to an isolated inactive copy')
    parser.add_argument('--inactive',required=True,action='store_true')
    parser.add_argument('--image',choices=sorted(IMAGES),required=True)
    parser.add_argument('--kernel-release',required=True)
    parser.add_argument('--kernel-version',required=True)
    parser.add_argument('--phase',choices=('prerequisites','installed'),default='installed')
    parser.add_argument('--layout',choices=('standard','inbox'),default='standard')
    parser.add_argument('--cs-multi',action='store_true')
    args = parser.parse_args()
    report = check(args.root,args.image,kernel=(args.kernel_release,args.kernel_version),
                   phase=args.phase,layout=args.layout,cs_multi=args.cs_multi)
    print(json.dumps(report,indent=2,sort_keys=True))
    return int(report['status'] != 'OFFLINE_PASS')


if __name__ == '__main__':
    raise SystemExit(main())
