"""Offline checks for the distro recipes. No admin access or package manager."""
from importlib.util import module_from_spec, spec_from_file_location
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
SPEC = spec_from_file_location('backport_build', HERE / 'backport-build.py')
bp = module_from_spec(SPEC)
SPEC.loader.exec_module(bp)


class Recipes(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.debian = self.root / 'debian'
        self.debian.mkdir()

    def test_chain(self):
        for path in (HERE / 'chains').glob('*.json'):
            chain = json.loads(path.read_text())
            names = [entry['source'] for entry in chain['chain']]
            self.assertEqual(len(names), len(set(names)))
            self.assertEqual(path.stem, chain['target'])
            self.assertLess(names.index('phosh-file-selector'), names.index('xdg-desktop-portal-phosh'))
            self.assertLess(names.index('xdg-desktop-portal-phosh'), names.index('phosh-mobile-settings'))
            self.assertLess(names.index('phosh-osk-stevia'), names.index('phosh-mobile-settings'))
            for package in ('phosh', 'gnome-calls', 'chatty', 'phosh-mobile-settings',
                            'xdg-desktop-portal-phosh', 'pfs-common'):
                self.assertIn(package, chain['install'])
            for item in chain['chain']:
                self.assertRegex(item['dsc_sha256'], r'^[0-9a-f]{64}$')
                self.assertIn(item['archive'], bp.MIRRORS)
                files = list(bp.patch_files(item))
                if item['source'] in ('chatty', 'gnome-calls', 'phosh') or item.get('patches'):
                    self.assertTrue(files)
                self.assertEqual(len(files), len(set(files)))
                self.assertTrue(all(f.is_file() for f in files))
            phoc = chain['chain'][names.index('phoc')]
            if path.stem == 'debian-13':
                self.assertEqual(phoc['patches'], 'phoc-trixie')
                self.assertEqual({p for p in chain['install'] if '/' in p},
                                 {p + '/trixie-backports' for p in
                                  ('libwayland-client0', 'libwayland-egl1', 'libwayland-server0',
                                   'libxkbcommon0', 'libxkbcommon-x11-0', 'libxkbregistry0')})
                self.assertLess(names.index('libsoup3'), names.index('phosh-osk-stevia'))
                self.assertIn('libsoup-3.0-0', chain['install'])
                self.assertNotIn('glycin', names)
                self.assertNotIn('gdk-pixbuf', names)
                self.assertLess(names.index('gtk4'), names.index('libadwaita-1'))
                self.assertLess(names.index('libadwaita-1'), names.index('phosh-file-selector'))
                self.assertEqual(chain['bd_rename']['libevince-gtk3-dev'], 'libevince-dev')
                self.assertEqual(chain['bd_rename']['gir1.2-gcr-3-dev'], 'gir1.2-gcr-3')
            else:
                self.assertFalse(any('/' in p for p in chain['install']))
                self.assertNotIn('libsoup3', names)
                self.assertNotIn('patches', phoc)
                self.assertNotIn('libevince-gtk3-dev', chain['bd_rename'])
                self.assertNotIn('gir1.2-gcr-3-dev', chain['bd_rename'])

    def test_development_dependency_mapping(self):
        p = self.debian / 'control'
        p.write_text('Source: foo\nBuild-Depends: libhandy-dev, libhandy-dev-extra\n\n'
                     'Package: foo-dev\nDepends: libhandy-dev, libhandy-1-dev\n')
        bp.adapt_packaging(self.root, {}, {'libhandy-dev': 'libhandy-1-dev'})
        self.assertIn('libhandy-dev-extra', p.read_text())
        self.assertEqual(p.read_text().count('libhandy-1-dev'), 3)

    def test_changed_gtk_requirement_stops_build(self):
        (self.debian / 'control').write_text('Build-Depends: libgst (>= 1.30)')
        with self.assertRaises(ValueError):
            bp.adapt_packaging(self.root, {'build_dep_versions': {'libgst': ['1.28', '1.26']}}, {})

    def test_cargo_keeps_binary_dependencies_and_locks(self):
        control = self.debian / 'control'
        control.write_text('Source: test\nBuild-Depends:\n cargo,\n librust-gio-dev,\n meson,\n\n'
                           'Package: test\nDepends: pfs-common\n')
        bp.adapt_packaging(self.root,
                           {'source': 'phosh-file-selector', 'cargo_locks': ['Cargo.lock']}, {})
        self.assertNotIn('librust-', control.read_text())
        self.assertIn('rustc (>= 1.92)', control.read_text())
        self.assertIn('Depends: pfs-common', control.read_text())
        self.assertIn('CARGO_NET_OFFLINE = true', (self.debian / 'rules').read_text())
        self.assertNotIn('rm -f', (self.debian / 'rules').read_text())

    def test_pinned_input(self):
        src = self.root / 'x.dsc'
        item = {'source': 'test', 'version': '2'}
        header = 'Source: test\nVersion: 2\nChecksums-Sha256:\n ' + 'a' * 64
        src.write_text(header + ' 4 test.orig.tar.gz\n')
        self.assertEqual(list(bp.source_files(src, item)), [('test.orig.tar.gz', 'a' * 64, 4)])
        with self.assertRaises(ValueError):
            list(bp.source_files(src, dict(item, version='3')))
        src.write_text(header + ' 4 ../outside\n')
        with self.assertRaises(ValueError):
            list(bp.source_files(src, item))

    def test_checksum_error_stops_before_second_mirror(self):
        with patch.object(bp.urllib.request, 'urlopen') as fetch:
            data = fetch.return_value.__enter__.return_value
            data.url = 'https://mirror.example/item'
            data.read.side_effect = [b'changed', b'']
            with self.assertRaises(ValueError):
                bp.checked_download(['first', 'second'], self.root / 'x', 'a' * 64, 7)
            fetch.assert_called_once()

    def test_cache_integrity(self):
        path = self.root / 'sample.deb'
        path.write_bytes(b'current')
        (self.root / 'outputs.json').write_text(json.dumps({path.name: bp.sha(path)}))
        (self.root / 'old.deb').write_bytes(b'stale')
        self.assertEqual(bp.cached_files(self.root), [path])
        path.write_bytes(b'corrupt')
        self.assertFalse(bp.cached_files(self.root))
        path.unlink()
        self.assertFalse(bp.cached_files(self.root))

    def test_dependent_caches_change_with_prefix(self):
        path = self.root / 'change.patch'
        path.write_bytes(b'first')
        a = bp.cache_key('root', {'version': 1}, [path])
        path.write_bytes(b'second')
        b = bp.cache_key('root', {'version': 1}, [path])
        self.assertNotEqual(bp.cache_key(a, {'version': 2}, []),
                            bp.cache_key(b, {'version': 2}, []))

    def test_generic_and_optional_series(self):
        for name in ('gnome-calls', 'phosh'):
            generic = list(bp.patch_files({'source': name}))
            adapted = list(bp.patch_files({'source': name, 'adapters': ['a22x']}))
            self.assertEqual(adapted[:len(generic)], generic)
            self.assertGreater(len(adapted), len(generic))
            self.assertTrue(all('a22x-' in p.name for p in adapted[len(generic):]))
            for path in generic:
                lines = [line for line in path.read_text().splitlines() if line.startswith('+')]
                self.assertNotRegex('\n'.join(lines), r'org\.a22x|Modem/\d+|SIM/\d+|"a22x"')
        for bad in (['other'], ['a22x', 'a22x'], ['../not-a-series']):
            with self.assertRaises(ValueError):
                list(bp.patch_files({'source': 'phosh', 'adapters': bad}))
        with self.assertRaises(ValueError):
            list(bp.patch_files({'source': 'chatty', 'adapters': ['a22x']}))

    def test_no_host_build(self):
        with patch.dict(bp.os.environ, {}, clear=True), self.assertRaises(SystemExit):
            bp.main('debian-13', Path('/out/debian-13'))


if __name__ == '__main__':
    unittest.main()
