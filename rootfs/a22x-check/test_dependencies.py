"""Synthetic AArch64 metadata fixtures. Nothing under a fixture is run."""
from contextlib import contextmanager
from hashlib import sha256
import os
from pathlib import Path
import runpy
import stat
import struct
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
api = runpy.run_path(str(HERE/'check_dependencies.py'))
LOADER = api['LOADER']
DIRECT = sorted(api['NEEDED'])
IMAGES = api['IMAGES']
KERNEL = api['KERNEL']
BRIDGE = api['BRIDGE']
EXTRA = 'libexample.so.1'
BASE = 0x10000


def fixture_hash(text):
    result = 0
    for letter in text:
        result = result * 16 + ord(letter)
        result ^= (result >> 28) << 4
        result %= 1 << 28
    return result


def binary(*, libs=(), name=None, executable=False, machine=183, interp=LOADER, more=(),
           request=None, provide=None):
    """Minimal ELF metadata in a nonfunctional file. No executable instructions."""
    strings = bytearray(b'\0')
    tags = []
    for key,text in [(1,x) for x in libs]+([(14,name)] if name else []):
        tags.append((key,len(strings)))
        strings.extend(text.encode('ascii')+b'\0')
    def offset(text):
        at = len(strings)
        strings.extend(text.encode('ascii')+b'\0')
        return at
    if request:
        owner,label = request
        needs = struct.pack('<HHIII',1,1,offset(owner),16,0)
        needs += struct.pack('<IHHII',fixture_hash(label),0,2,offset(label),0)
        tags.extend(((0x6ffffffe,BASE+832),(0x6fffffff,1)))
    if provide:
        definitions = struct.pack('<HHHHIII',1,0,2,1,fixture_hash(provide),20,0)
        definitions += struct.pack('<II',offset(provide),0)
        tags.extend(((0x6ffffffc,BASE+928),(0x6ffffffd,1)))
    tags.extend(((5,BASE+1024),(10,len(strings)),*more,(0,0)))
    dynamic = b''.join(struct.pack('<qQ',k,v) for k,v in tags)
    result = bytearray(1024+len(strings))
    if request:
        result[832:832+len(needs)] = needs
    if provide:
        result[928:928+len(definitions)] = definitions
    result[1024:] = strings
    result[512:512+len(dynamic)] = dynamic
    segments = [(1,5,0,BASE,0,len(result),len(result),4096),
                (2,4,512,BASE+512,0,len(dynamic),len(dynamic),8)]
    if executable and interp:
        loader = interp.encode('ascii') + b'\0'
        result[320:320+len(loader)] = loader
        segments.append((3,4,320,BASE+320,0,len(loader),len(loader),1))
    struct.pack_into('<16sHHIQQQIHHHHHH',result,0,b'\x7fELF\x02\x01\x01',3,machine,1,
                     BASE+304 if executable else 0,64,0,0,64,56,len(segments),0,0,0)
    for i,header in enumerate(segments):
        struct.pack_into('<IIQQQQQQ',result,64+i*56,*header)
    return bytes(result)


def put(root, path, value=b'fixture', *, executable=False):
    target = root/path.lstrip('/')
    target.parent.mkdir(parents=True,exist_ok=True)
    fd = os.open(target,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o755 if executable else 0o644)
    with os.fdopen(fd,'wb') as out:
        out.write(value)
    return target


def link(root, path, text):
    item = root/path.lstrip('/')
    item.parent.mkdir(parents=True,exist_ok=True)
    item.symlink_to(text)
    return item


def snapshot(root):
    seen = {}
    folders = [root]
    while folders:
        folder = folders.pop()
        for item in os.listdir(folder):
            path = folder/item
            st = path.lstat()
            if stat.S_ISDIR(st.st_mode):
                folders.append(path)
            data = None
            if stat.S_ISREG(st.st_mode):
                data = sha256(path.read_bytes()).digest()
            elif stat.S_ISLNK(st.st_mode):
                data = os.readlink(path)
            seen[str(path.relative_to(root))] = (st.st_mode,st.st_ino,st.st_mtime_ns,data)
    return seen


def make(root, image, *, minor=13, extra=True):
    family = IMAGES[image]
    lib = api['library_path'](family)
    distro = {'mobian':'debian','arch':'archarm','manjaro':'manjaro-arm'}.get(family,family)
    version = api['VERSIONS'].get(image)
    text = 'ID='+distro+'\n'+('VERSION_ID="'+version+'"\n' if version else '')
    put(root,'usr/lib/os-release',text.encode('ascii'))
    link(root,'etc/os-release','../usr/lib/os-release')
    link(root,'lib','usr/lib')
    link(root,'bin','usr/bin')
    link(root,'sbin','usr/sbin')
    link(root,'usr/sbin/init','../lib/systemd/systemd')
    exe = binary(executable=True,libs=['libc.so.6'])
    put(root,'usr/lib/systemd/systemd',exe,executable=True)
    for name in set(api['COMMANDS']) | {'env','pw-dump','dbus-broker'}:
        if name != 'python3':
            put(root,'usr/bin/'+name,exe,executable=True)
    link(root,'usr/bin/python3','python3.'+str(minor))
    put(root,'usr/bin/python3.'+str(minor),exe,executable=True)
    site = ('/usr/lib/python3/dist-packages/' if family in ('debian','ubuntu','mobian')
            else lib+'python3.'+str(minor)+'/site-packages/')
    put(root,site+'gi/__init__.py',b'raise AssertionError()\n')
    put(root,site+'gi/_gi.cpython-3'+str(minor)+'-aarch64-linux-gnu.so',binary())
    for name in ('Gio','GLib','GObject'):
        put(root,lib+'girepository-1.0/'+name+'-2.0.typelib')
    for service in ('dbus','NetworkManager','systemd-logind'):
        put(root,'usr/lib/systemd/system/'+service+'.service',b'[Service]\nExecStart=/bin/false\n')
    put(root,'usr/lib/systemd/system/t2-powerd.service',
        b'[Service]\nExecStart=/usr/local/bin/t2-powerd -f\n')
    put(root,'usr/local/bin/t2-powerd',exe,executable=True)
    put(root,'etc/t2-powerd.conf',b'fixture\n')
    for name in ('serviceproviders.xml','apns-conf.xml'):
        put(root,'usr/share/mobile-broadband-provider-info/'+name,b'<fixture/>')
    put(root,'usr/share/alsa/ucm2/ucm.conf')
    for name in ('card-init.conf','ctl-remap.conf'):
        put(root,'usr/share/alsa/ucm2/lib/'+name)
    for name in ('mt6833-mt6359.conf','HiFi.conf','init.conf'):
        put(root,'usr/share/alsa/ucm2/MediaTek/mt6833/mt6359-sia8109/'+name)
    link(root,'usr/share/alsa/ucm2/conf.d/mt6833_mt6359/mt6833-mt6359.conf',
         '../../MediaTek/mt6833/mt6359-sia8109/mt6833-mt6359.conf')
    loader = LOADER.rsplit('/',1)[1]
    if lib != '/usr/lib/':
        link(root,'usr/lib/'+loader,lib+loader)
    for name in DIRECT:
        dependencies = [] if name == loader else [loader]
        if name == 'libpipewire-0.3.so.0' and extra:
            dependencies.append(EXTRA)
        provided = {'libc.so.6':'DEMO_1','libsamplerate.so.0':'AUDIO_1'}.get(name)
        put(root,lib+name,binary(name=name,libs=dependencies,provide=provided),executable=name==loader)
    if extra:
        put(root,lib+EXTRA,binary(name=EXTRA,libs=['libc.so.6'],request=('libc.so.6','DEMO_1')))
    return root/lib.lstrip('/')


def inspect(root, image='debian-13', **changes):
    defaults = dict(kernel=KERNEL,phase='prerequisites')
    return api['check'](root,image,**(defaults | changes))


@contextmanager
def fixture(image='debian-13', **options):
    with tempfile.TemporaryDirectory(dir=HERE) as directory:
        root = Path(directory)
        lib = make(root,image,**options)
        yield root,lib


class Dependencies(unittest.TestCase):
    def blocked(self, root, issue, **changes):
        result = inspect(root,**changes)
        self.assertEqual(result['status'],'BLOCKED')
        self.assertIn(issue,result['issues'])
        self.assertEqual(result['hardware'],'NOT_RUN')

    def test_ten_catalogue_entries(self):
        for image in IMAGES:
            with self.subTest(image=image), fixture(image) as (root,lib):
                before = snapshot(root)
                result = inspect(root,image)
                self.assertEqual(result['status'],'OFFLINE_PASS',result)
                self.assertEqual(result['hfp'],dict(direct=6,objects=7,edges=13,version_pairs=1))
                self.assertEqual(result['hardware'],'NOT_RUN')
                self.assertEqual(snapshot(root),before)

    def test_kernel_build_not_release_only(self):
        with fixture() as (root,lib):
            for bad in (None,(KERNEL[0],'different'),('different',KERNEL[1]),tuple(reversed(KERNEL))):
                self.blocked(root,'launcher.kernel-contract',kernel=bad)

    def test_absolute_tools_cannot_be_substituted_on_search_path(self):
        for name in ('pw-dump','amixer'):
            with self.subTest(tool=name), fixture() as (root,lib):
                (root/'usr/bin'/name).rename(root/'usr/sbin'/name)
                self.blocked(root,'absolute.'+name+'.missing')

    def test_loader_missing(self):
        with fixture() as (root,lib):
            (root/'usr/lib'/LOADER.rsplit('/',1)[1]).unlink()
            self.blocked(root,'hfp.missing')

    def test_direct_and_transitive_missing(self):
        for name,code in (('libsamplerate.so.0','library-missing'), (EXTRA,'transitive-missing')):
            with fixture() as (root,lib):
                (lib/name).unlink()
                self.blocked(root,'hfp.'+code)

    def test_wrong_abi_soname_and_unsupported_search(self):
        for value,reason in (
            (binary(name=EXTRA,machine=62),'elf-architecture'),
            (binary(name='libwrong.so.1'),'elf-soname'),
            (binary(name=EXTRA,more=[(29,1)]),'elf-search-policy'),
            (binary(name=EXTRA,libs=['../libexample.so.1']),'elf-token'),
            (binary(name=EXTRA,libs=['libc.so.6']*2),'elf-dependencies'),
            (binary(name=EXTRA,more=[(5,1)]),'elf-string-table')):
            with self.subTest(reason=reason), fixture() as (root,lib):
                (lib/EXTRA).write_bytes(value)
                self.blocked(root,'hfp.'+reason)

    def test_matching_name_with_an_incompatible_version(self):
        with fixture() as (root,lib):
            (lib/'libc.so.6').write_bytes(binary(name='libc.so.6',provide='DEMO_2'))
            self.blocked(root,'hfp.elf-unsatisfied-version')
        with fixture() as (root,lib):
            (lib/EXTRA).write_bytes(binary(name=EXTRA,request=('libc.so.6','DEMO_1')))
            self.blocked(root,'hfp.elf-version-owner')
        with fixture() as (root,lib):
            (lib/EXTRA).write_bytes(binary(name=EXTRA,more=[(0x6ffffffe,BASE+832)]))
            self.blocked(root,'hfp.elf-version-table')

    def test_installed_bridge_version_closure(self):
        with fixture() as (root,lib):
            bridge = binary(executable=True,libs=DIRECT,request=('libsamplerate.so.0','AUDIO_1'))
            put(root,BRIDGE,bridge,executable=True)
            tree = api['Tree'](root)
            try:
                self.assertEqual(api['audio_dependencies'](tree,api['library_path']('debian'),True),
                                 dict(direct=6,objects=7,edges=13,version_pairs=2))
            finally:
                tree.close()
            target = lib/'libsamplerate.so.0'
            target.write_bytes(target.read_bytes().replace(b'AUDIO_1', b'AUDIO_2'))
            self.blocked(root,'hfp.elf-version-hash',phase='installed')
            target.write_bytes(binary(name=target.name,provide='AUDIO_2'))
            self.blocked(root,'hfp.elf-unsatisfied-version',phase='installed')

    def test_services_and_catalogue_metadata(self):
        for path,reason in (('usr/lib/systemd/system/NetworkManager.service','unit-NetworkManager'),
                            ('usr/share/mobile-broadband-provider-info/apns-conf.xml','providers-apns-conf.xml'),
                            ('usr/share/alsa/ucm2/ucm.conf','alsa-profile')):
            with fixture() as (root,lib):
                (root/path).unlink()
                self.blocked(root,'prerequisite.'+reason)

    def test_sleep_broker_files(self):
        for path,reason in (('usr/lib/systemd/system/t2-powerd.service','unit-t2-powerd'),
                            ('usr/local/bin/t2-powerd','binary'),('etc/t2-powerd.conf','config')):
            with self.subTest(path=path), fixture() as (root,lib):
                (root/path).unlink()
                self.blocked(root,'power.'+reason)
        with fixture() as (root,lib):
            path = root/'usr/local/bin/t2-powerd'
            previous = path.read_bytes()
            path.write_bytes(previous[:18]+b'\x3e\x00'+previous[20:])
            self.blocked(root,'power.elf-architecture')
            path.unlink()
            put(root,'usr/local/bin/t2-powerd',previous)
            self.blocked(root,'power.not-executable')
            path.unlink()
            path.symlink_to('/usr/bin/env')
            self.blocked(root,'power.slot-link')

    def test_sleep_service_override(self):
        unit = 'etc/systemd/system/t2-powerd.service'
        start = b'ExecStart=/usr/local/bin/t2-powerd -f\n'
        for body in (b'[Service]\nExecStart=/bin/false\n',b'[Unit]\n'+start,
                     b'[Service]\n'+start+start,b'[Service]\n#ignored\nExecStart=\n',
                     b'[Service]\nExecStart=/usr/local/bin/t2-powerd -f -c other\n',
                     b'[Service]\nExecStart=\\\n'+start):
            with self.subTest(body=body), fixture() as (root,lib):
                put(root,unit,body)
                self.blocked(root,'power.launcher')
        with fixture() as (root,lib):
            put(root,unit,b'[Unit]\n# comment\n[Service]\nExecStart = /usr/bin/t2-powerd  -f\n')
            self.blocked(root,'power.binary')
            (root/'usr/local/bin/t2-powerd').rename(root/'usr/bin/t2-powerd')
            self.assertEqual(inspect(root)['status'],'OFFLINE_PASS')

    def test_ucm_includes_and_card_lookup(self):
        paths = ('lib/card-init.conf','lib/ctl-remap.conf')
        paths += tuple('MediaTek/mt6833/mt6359-sia8109/'+f
                       for f in ('mt6833-mt6359.conf','HiFi.conf','init.conf'))
        for path in paths:
            with self.subTest(path=path), fixture() as (root,lib):
                file = root/'usr/share/alsa/ucm2'/path
                file.write_bytes(b'')
                self.blocked(root,'prerequisite.alsa-'+file.name)
                file.unlink()
                self.blocked(root,'prerequisite.alsa-'+file.name)
        with fixture() as (root,lib):
            alias = root/'usr/share/alsa/ucm2/conf.d/mt6833_mt6359/mt6833-mt6359.conf'
            alias.unlink()
            self.blocked(root,'prerequisite.alsa-lookup')
            alias.symlink_to('/usr/share/alsa/ucm2/ucm.conf')
            self.blocked(root,'prerequisite.alsa-lookup')

    def test_no_host_link_resolution(self):
        for target,issue in (('/outside-root/fixture','slot-outside'),('../../../../file','slot-escape'),
                            ('/usr/bin/python3','slot-destination'), (EXTRA,'slot-link')):
            with self.subTest(issue=issue), fixture() as (root,lib):
                (lib/EXTRA).unlink()
                (lib/EXTRA).symlink_to(target)
                self.blocked(root,'hfp.'+issue)

    def test_link_inside_the_selected_tree(self):
        with fixture() as (root,lib):
            real = 'libexample.so.1.2'
            (lib/EXTRA).rename(lib/real)
            (lib/EXTRA).symlink_to('/usr/lib/aarch64-linux-gnu/'+real)
            self.assertEqual(inspect(root)['status'],'OFFLINE_PASS')

    def test_hardlink_rejected(self):
        with fixture() as (root,lib):
            (lib/'alias').hardlink_to(lib/EXTRA)
            self.blocked(root,'hfp.slot-file')

    def test_root_argument_must_be_explicit_and_unlinked(self):
        with fixture() as (root,lib):
            alias = link(root,'candidate','usr')
            for path in (alias,'relative','/',str(root)+'/..'):
                self.blocked(path,'inactive-root')

    def test_python_and_gi_must_match(self):
        with fixture(minor=11) as (root,lib):
            self.blocked(root,'python.unshare-unconfirmed')
        with fixture() as (root,lib):
            directory = root/'usr/lib/python3/dist-packages/gi'
            path = next(directory.glob('_gi*.so'))
            path.rename(directory/'_gi.cpython-313-x86_64-linux-gnu.so')
            self.blocked(root,'python.gi-abi')

    def test_incomplete_program_layout(self):
        with fixture() as (root,lib):
            result = inspect(root,phase='installed')
            self.assertEqual(result['status'],'BLOCKED')
            self.assertIn('hfp.missing',result['issues'])
            self.assertTrue(any(v.startswith('payload.missing.') for v in result['issues']))

    def test_wrong_bridge_interpreter_or_dependencies(self):
        for body,reason in ((binary(executable=True,libs=DIRECT,interp='/other/loader'),'elf-interpreter'),
                           (binary(executable=True,libs=DIRECT[:-1]),'bridge-direct-set'),
                           (binary(executable=True,libs=DIRECT,interp=None),'elf-interpreter')):
            with fixture() as (root,lib):
                put(root,BRIDGE,body,executable=True)
                self.blocked(root,'hfp.'+reason,phase='installed')

    def test_cs_provider_is_a_separate_condition(self):
        with fixture() as (root,lib):
            put(root,api['PROVIDER'],binary())
            self.assertEqual(inspect(root)['cs_provider'],'unapproved-digest')
            self.assertEqual(inspect(root)['status'],'OFFLINE_PASS')
            self.blocked(root,'desktop.cs-provider',cs_multi=True)

    def test_wrong_image(self):
        with fixture('ubuntu-24.04') as (root,lib):
            self.blocked(root,'platform.os-family')

    def test_bad_arguments_are_redacted(self):
        with fixture() as (root,lib):
            result = inspect(root,'unexpected-private-label')
            self.assertNotIn('private-label',str(result))
            self.assertEqual(result['issues'],['unknown-selection'])


if __name__ == '__main__':
    unittest.main(verbosity=2)
