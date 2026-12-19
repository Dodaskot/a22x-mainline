#!/usr/bin/env python3
"""Build a pinned backport chain in a disposable Debian/Ubuntu CI container."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import urllib.error
import urllib.request

HERE = Path(__file__).resolve().parent
WORK = Path('/build/bp')
MIRRORS = {
    'debian': ('https://deb.debian.org/debian',),
    'ubuntu': ('https://ports.ubuntu.com/ubuntu-ports', 'https://archive.ubuntu.com/ubuntu'),
}
ENV = dict(os.environ, DEBEMAIL='Dodaskot@users.noreply.github.com', DEBFULLNAME='Dodaskot',
           DEBIAN_FRONTEND='noninteractive',
           DEB_BUILD_OPTIONS='nocheck noddebs parallel=%d' % os.cpu_count(),
           CARGO_HOME=str(WORK / 'cargo'), CARGO_BUILD_JOBS='2')


def run(*cmd, cwd=None):
    print('+', ' '.join(map(str, cmd)), flush=True)
    subprocess.run(list(map(str, cmd)), cwd=cwd, env=ENV, check=True)


def sha(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def checked_download(urls, dst, digest, size=None):
    for url in urls:
        try:
            with urllib.request.urlopen(url, timeout=120) as r, dst.open('wb') as f:
                if not r.url.startswith('https://'):
                    raise ValueError(f'not HTTPS: {r.url}')
                shutil.copyfileobj(r, f, length=1 << 20)
        except (urllib.error.URLError, TimeoutError) as error:
            print('not available:', url, error)
            continue
        if sha(dst) != digest or (size is not None and dst.stat().st_size != size):
            raise ValueError(f'unexpected content: {url}')
        return
    raise RuntimeError(f'source not found: {dst.name}')


def source_files(dsc, item):
    text = dsc.read_text()
    for key, value in (('Source', item['source']), ('Version', item['version'])):
        if f'{key}: {value}' not in text.splitlines():
            raise ValueError(f'incorrect {key} in {dsc}')
    rows = re.search(r'^Checksums-Sha256:\n((?: .+\n)+)', text, re.M)
    if not rows:
        raise ValueError(f'missing checksums in {dsc}')
    for row in rows[1].splitlines():
        digest, size, name = row.split()
        if not re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9._+~-]*', name):
            raise ValueError(f'invalid source filename: {name}')
        yield name, digest, int(size)


def extract(item, dest):
    src = item['source']
    prefix = src[:4] if src.startswith('lib') else src[0]
    urls = [f"{base}/pool/{item.get('component', 'main')}/{prefix}/{src}/"
            for base in MIRRORS[item['archive']]]
    dsc = dest / (src + '_' + item['version'].split(':')[-1] + '.dsc')
    checked_download([url + dsc.name for url in urls], dsc, item['dsc_sha256'])
    for name, digest, size in source_files(dsc, item):
        checked_download([url + name for url in urls], dest / name, digest, size)
    # The reviewed pin covers the .dsc, which authenticates every input above.
    run('dpkg-source', '-x', '--no-check', dsc.name, 'src', cwd=dest)


def patch_files(item):
    directory = HERE / 'patches' / item.get('patches', item['source'])
    adapters = item.get('adapters', [])
    if adapters and (adapters != ['a22x'] or item['source'] not in ('gnome-calls', 'phosh')):
        raise ValueError(f'unknown adapters for {item["source"]}: {adapters}')
    if not directory.is_dir():
        if adapters:
            raise ValueError(f'missing patches: {directory}')
        return
    seen = set()
    for series in ['series'] + [f'series.{name}' for name in adapters]:
        for name in (directory / series).read_text().split():
            if name in seen or Path(name).name != name or not name.endswith('.patch'):
                raise ValueError(f'invalid or duplicate patch: {name}')
            seen.add(name)
            yield directory / name


def patch_source(tree, patches):
    if not patches:
        return
    dest = tree / 'debian/patches/a22x'
    dest.mkdir(parents=True, exist_ok=True)
    series = dest.parent / 'series'
    lines = series.read_text().splitlines() if series.exists() else []
    for path in patches:
        shutil.copyfile(path, dest / path.name)
        lines.append('a22x/' + path.name)
    series.write_text('\n'.join(lines) + '\n')
    run('sh', '-ec', 'export QUILT_PATCHES=debian/patches; '
        'quilt push -a --fuzz=0; quilt pop -a', cwd=tree)


def adapt_packaging(tree, item, renames):
    control = tree / 'debian/control'
    text = control.read_text()
    for old, new in renames.items():
        # Development packages also need the renamed dependency at install time.
        text = re.sub(r'(?<![\w.+-])%s(?![\w.+-])' % re.escape(old), new, text)
    for name, (old, new) in item.get('build_dep_versions', {}).items():
        # GTK 4.22.4's Meson requires GStreamer >=1.24. Trixie ships 1.26.
        literal = f'{name} (>= {old})'
        if text.count(literal) != 1:
            raise ValueError(f'changed dependency: {literal}')
        text = text.replace(literal, f'{name} (>= {new})')
    if item.get('cargo_locks'):
        # Both packages ship their upstream Cargo.lock. Sid's rules delete these
        # and build against sid-only librust-* .debs. Keep the upstream graph.
        if item['source'] not in {'phosh-file-selector', 'xdg-desktop-portal-phosh'}:
            raise ValueError('unknown Cargo package')
        source, sep, binaries = text.partition('\n\n')
        source, removed = re.subn(r'^ librust-.*\n', '', source, flags=re.M)
        if not removed or ' cargo,\n' not in source or not sep:
            raise ValueError('unexpected Rust package control')
        source = source.replace(' cargo,\n', ' cargo (>= 1.92),\n rustc (>= 1.92),\n')
        text = source + sep + binaries
        rules = tree / 'debian/rules'
        # Debian's Meson patches default to an empty target triplet, the
        # correct location for a native cargo build with the stock toolchain.
        rules.write_text("""#!/usr/bin/make -f
export DEB_BUILD_MAINT_OPTIONS = hardening=+all
export CARGO_NET_OFFLINE = true

%:
\tdh $@

override_dh_auto_install:
\tdh_auto_install --destdir=debian/tmp

override_dh_auto_test:
\tdh_auto_test -- -t 10
""")
    control.write_text(text)


def publish(repo):
    run('sh', '-ec', 'apt-ftparchive packages . > Packages; '
        'apt-ftparchive release . > Release', cwd=repo)
    run('apt-get', 'update', '-qq')
    # build-dep alone keeps already installed, older build dependencies.
    run('apt-get', '-y', '--no-install-recommends', 'upgrade')


def cache_key(prefix, item, patches):
    h = hashlib.sha256(prefix.encode())
    h.update(json.dumps(item, sort_keys=True).encode())
    for path in patches:
        h.update(path.name.encode() + b'\0' + path.read_bytes())
    return h.hexdigest()


def cached_files(directory):
    manifest = directory / 'outputs.json'
    if not manifest.is_file():
        return []
    entries = json.loads(manifest.read_text())
    for name, digest in entries.items():
        path = directory / name
        if (Path(name).name != name or not name.endswith('.deb') or path.is_symlink()
                or not path.is_file() or sha(path) != digest):
            return []
    return [directory / name for name in entries]


def build(chain, item, patches, cache):
    src, ver = item['source'], item['version']
    dest = WORK / src
    dest.mkdir()
    extract(item, dest)
    tree = dest / 'src'
    patch_source(tree, patches)
    adapt_packaging(tree, item, chain['bd_rename'])
    suffix = '+a22x%d~%s' % (chain['revision'], chain['target'].replace('-', ''))
    run('dch', '--newversion', ver + suffix, '--distribution', 'UNRELEASED',
        '--force-distribution', 'UI backport for %s.' % chain['target'], cwd=tree)
    rel = ['-t', chain['build_dep_release']] if chain.get('build_dep_release') else []
    run('apt-get', 'build-dep', '-y', '--no-install-recommends', *rel, './', cwd=tree)
    locks = {tree / name: sha(tree / name) for name in item.get('cargo_locks', [])}
    for lock in locks:
        run('cargo', 'fetch', '--locked', cwd=lock.parent)
        run('cargo', 'tree', '--frozen', '--depth', '1', cwd=lock.parent)
    run('dpkg-buildpackage', '-b', '-us', '-uc', '-j%d' % os.cpu_count(), cwd=tree)
    if any(sha(lock) != digest for lock, digest in locks.items()):
        raise RuntimeError('Cargo.lock changed during build')
    outputs = {path.name: sha(path) for path in sorted(dest.glob('*.deb'))}
    if not outputs:
        raise RuntimeError(f'no binary packages from {src}')
    cache.mkdir(parents=True, exist_ok=True)
    for name in outputs:
        shutil.move(str(dest / name), str(cache / name))
    (cache / 'outputs.json').write_text(json.dumps(outputs, indent=2) + '\n')
    # The GTK source and build trees can take several GiB on a hosted runner.
    shutil.rmtree(dest)
    return cached_files(cache)


def main(target, out):
    if (os.getenv('A22X_BUILD_CONTAINER') != '1' or not Path('/.dockerenv').exists()
            or os.getuid() != 0 or target not in ('debian-13', 'ubuntu-26.04')
            or out != Path('/out') / target):
        raise SystemExit('CI container only')
    chain = json.loads((HERE / 'chains' / (target + '.json')).read_text())
    if chain['target'] != target:
        raise ValueError('target mismatch')
    WORK.mkdir(parents=True)
    repo = out / 'repo'
    repo.mkdir(parents=True)
    # Restore a prefix only, never expose unrelated or stale .debs to APT.
    Path('/etc/apt/sources.list.d/a22x-chain.list').write_text(f'deb [trusted=yes] file:{repo} ./\n')
    Path('/etc/apt/preferences.d/a22x-chain').write_text('Package: *\nPin: origin ""\nPin-Priority: 1001\n')
    if chain.get('extra_sources'):
        Path('/etc/apt/sources.list.d/a22x-extra.list').write_text('\n'.join(chain['extra_sources']) + '\n')
    publish(repo)
    options = {k: v for k, v in chain.items() if k not in ('chain', 'note', 'install')}
    key = sha(Path(__file__)) + sha(HERE / 'container-build.sh') + json.dumps(options, sort_keys=True)
    for item in chain['chain']:
        patches = list(patch_files(item))
        key = cache_key(key, item, patches)
        cache = out / 'cache' / key
        outputs = cached_files(cache)
        if outputs:
            print('cached:', item['source'], item['version'], flush=True)
        else:
            outputs = build(chain, item, patches, cache)
        if not outputs:
            raise RuntimeError('invalid package cache')
        for path in outputs:
            os.link(path, repo / path.name)
        publish(repo)
    (out / 'install.list').write_text('\n'.join(chain['install']) + '\n')
    print('CHAIN OK', target, len(chain['chain']))


if __name__ == '__main__':
    main(sys.argv[1], Path(sys.argv[2]))
