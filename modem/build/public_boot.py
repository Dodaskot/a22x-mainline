#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""public_boot.py INPUTS MODULE.ko OUT: the publishable twin of an accepted private BOOT. Reads only; writes only OUT.

Differs from the private image in three things, all checked at the end:
  1. media-stock.json (both lanes) loses the per-operator tables that were taken from Samsung's firmware;
     the nine fixed descriptors of the modem's media interface stay. Access points come from the open table
     access-points (AOSP, Apache 2.0, with its notice), which the inputs of r4c on bring.
  2. The build machine's home directory in panic messages is overwritten with a neutral path of the same length.
  3. Himax_firmware_fw_txd.bin is the file of the published v148, like the other two touch firmware files
     (the owner's decision of 22.12.2026: only files that v148 already carried).
Everything else must be byte-identical. The twin has its own SHA-256: test THIS image on the phone before publishing it.
"""
import gzip, hashlib, json, lzma, os, re, struct, subprocess, sys, zlib
from pathlib import Path
os.umask(0o077)
A = Path(os.environ.get('A22X_BOOT_PARTS', 'boot-parts'))   # the packer, the base image and the driver modules, pinned below
PACK, PACK_SHA = A / 'a22x-boot-r-native', 'b289246e92485f260200d47a14d9f8821cd3dd6f1b1303f656f49656947d7f2c'
BASE, BASE_SHA = A / 'pair11-dbc7ba5.img', '1cee1fadc23ea02f458748af2c69d068427b26d23b0c84b306e60fcf4a58342d'
BT, BT_SHA = A / 'btmtk_stp.ko', '38a0a676abcbbad28fcd1b2c64e96186c1b163177e349f1eb0dfa4fa70779004'
WIFI, WIFI_SHA = A / 'wlan_6833_axi.ko', '0fc5677663855f3db4750bb2f97dafc52750216e00b69f124e07d11d5cad110b'
CONSYS, CONSYS_SHA = A / 'wmt_drv.ko', '338f0f1c5ff0c95ed068794556235cf01c37a90539cb9f63e791f0ab0ab15d69'
ARCHIVE, MANIFEST = 'a22x-runtime.cpio.xz', 'run/a22x/MANIFEST.json'
MEDIA = ('run/a22x/lib/a22x-volte/media-stock.json', 'run/a22x/lib/a22x-volte2/media-stock.json')
FIXED = ('call_info', 'codec', 'codec_nb', 'dtmf', 'rtcp', 'rtcp_mt', 'media_reset', 'media_tail', 'media_end')
TABLES = ('data_profiles_v1', 'mno_by_plmn', 'voice_by_plmn', 'ussi_by_plmn')
TXD = 'lib/firmware/Himax_firmware_fw_txd.bin'
V148 = Path(__file__).resolve().parents[2] / 'releases/v148/boot.img'
FIRMWARE = {'lib/firmware/Himax_firmware_fw_jdi.bin': 'fd4df971965dfe5e550ba4a6a9e94e1b67d5ca128dad3eb74ebaa1873d591f1a',
            TXD: 'b58260db3229a4d5339e8b8ba9a497bb7b92f9f5460aba204b54949ca48d7793',
            'lib/firmware/novatek_ts_fw.bin': '6a75652cd36b48da932bad83624cd12505b6a536236ec83da9fd30dd116a2cb1'}
# The builder's home directory, and a neutral path of the same length.
OLD = os.path.expanduser('~').encode() + b'/'; NEW = b'/' + b'a22x-source'.ljust(len(OLD) - 2, b'-')[:len(OLD) - 2] + b'/'
assert len(OLD) == len(NEW)
sha = lambda b: hashlib.sha256(b).hexdigest()


def need(ok, why):
    if not ok:
        sys.exit(f'FAIL {why}')


def cpio_read(b):
    out, at = [], 0
    while True:
        need(b[at:at + 6] == b'070701', 'newc')
        h = [int(b[at + 6 + 8 * i:at + 14 + 8 * i], 16) for i in range(13)]
        start = at; name = b[at + 110:at + 109 + h[11]].decode(); at = (at + 110 + h[11] + 3) & ~3
        data = b[at:at + h[6]]; at = (at + h[6] + 3) & ~3
        if name == 'TRAILER!!!':
            need(not b[at:].strip(b'\0'), 'data after the archive'); return out + [[None, start % 512, b[start:]]]
        out.append([name, h, data])


def cpio_write(entries):
    out = bytearray()
    for name, h, data in entries:
        if name is None:            # the original end record, padded to 512 bytes as newc writers do
            out += data.rstrip(b'\0'); out += b'\0' * (-len(out) % 512); break
        h = h[:]; h[6], h[11] = len(data), len(name) + 1
        out += b'070701' + ''.join(f'{v:08X}' for v in h).encode() + name.encode() + b'\0'
        out += b'\0' * (-len(out) % 4) + data; out += b'\0' * (-len(out) % 4)
    return bytes(out)


def parse(b):
    need(b[:8] == b'ANDROID!', 'magic'); ks, rs, ds = (struct.unpack('<I', b[i:i + 4])[0] for i in (8, 16, 1648))
    up = lambda n: (n + 2047) // 2048 * 2048
    r = 2048 + up(ks); d = r + up(rs)
    return b[:2048], b[2048:2048 + ks], b[r:r + rs], b[d:d + ds]


def assemble(header, kernel, ramdisk, dtb):
    h = bytearray(header); h[16:20] = struct.pack('<I', len(ramdisk))
    i = hashlib.sha1()
    for p in (kernel, ramdisk, b'', b'', dtb):      # AOSP mkbootimg v2: kernel, ramdisk, second, recovery dtbo, dtb
        i.update(p); i.update(struct.pack('<I', len(p)))
    h[576:608] = i.digest().ljust(32, b'\0')
    pad = lambda p: p + b'\0' * (-len(p) % 2048)
    return bytes(h) + pad(kernel) + pad(ramdisk) + pad(dtb)


def numbers():
    rows = [l.split('\t') for l in [] if l and not l.startswith('#')]
    need(all(len(r) == 3 and re.fullmatch('[0-9]{5,6}', r[0]) and re.fullmatch('[0-9]{1,5}', r[1]) and r[2] for r in rows), 'operator-numbers.tsv')
    return {r[0]: int(r[1]) for r in rows}


def public_media(b):
    j = json.loads(b); need(set(j) == set(FIXED) | set(TABLES), 'media keys')
    return json.dumps({**{k: j[k] for k in FIXED}, **{k: {} for k in TABLES}, 'mno_by_plmn': numbers()}, sort_keys=True, separators=(',', ':')).encode() + b'\n'


def layers(image):
    _, kernel, ramdisk, dtb = parse(image)
    outer = cpio_read(gzip.decompress(ramdisk)); inner = cpio_read(lzma.decompress(next(e[2] for e in outer if e[0] == ARCHIVE)))
    return kernel, dtb, outer, inner


def published_txd():
    """From the second gzip archive of the published v148 ramdisk."""
    d = zlib.decompressobj(31); rest = parse(V148.read_bytes())[2]; d.decompress(rest)
    return next(e[2] for e in cpio_read(gzip.decompress(d.unused_data.lstrip(b'\0'))) if e[0] == TXD)


def public_base(raw):
    header, kernel, ramdisk, dtb = parse(raw)
    need(assemble(header, kernel, ramdisk, dtb) == raw, 'the base does not reassemble to itself')
    outer = cpio_read(gzip.decompress(ramdisk)); arch = next(e for e in outer if e[0] == ARCHIVE); old = sha(arch[2])
    inner = cpio_read(lzma.decompress(arch[2])); need(cpio_write(inner).rstrip(b'\0') == lzma.decompress(arch[2]).rstrip(b'\0'), 'cpio round trip')
    man = next(e for e in inner if e[0] == MANIFEST)
    for e in inner:
        if e[0] in MEDIA:
            new = public_media(e[2]); need(man[2].count(f'"{e[0]}":"{sha(e[2])}"'.encode()) == 1, 'manifest entry')
            man[2] = man[2].replace(f'"{e[0]}":"{sha(e[2])}"'.encode(), f'"{e[0]}":"{sha(new)}"'.encode()); e[2] = new
    arch[2] = subprocess.run(['xz', '-9e', '--check=crc32', '-T1', '-c'], input=cpio_write(inner), capture_output=True, check=True).stdout
    init = next(e for e in outer if e[0] == 'init'); need(init[2].count(old.encode()) == 1, 'init pin')
    init[2] = init[2].replace(old.encode(), sha(arch[2]).encode())
    txd = next(e for e in outer if e[0] == TXD); txd[2] = published_txd()
    return assemble(header, kernel, gzip.compress(cpio_write(outer), 9, mtime=0), dtb)


def main():
    inputs, ko, out = (Path(p).absolute() for p in sys.argv[1:4]); private = Path(sys.argv[4]).absolute() if len(sys.argv) > 4 else None
    for p, s in ((PACK, PACK_SHA), (BASE, BASE_SHA), (BT, BT_SHA), (WIFI, WIFI_SHA), (CONSYS, CONSYS_SHA)):
        need(sha(p.read_bytes()) == s, f'pin {p.name}')
    subprocess.run(['sha256sum', '--strict', '--quiet', '-c', 'SHA256SUMS'], cwd=inputs, check=True)
    out.mkdir(mode=0o700); src = out / 'inputs'; src.mkdir()
    n = 0
    for line in (inputs / 'SHA256SUMS').read_text().splitlines():
        f = line.split()[1]; b = (inputs / f).read_bytes(); n += b.count(OLD); b2 = b.replace(OLD, NEW)
        need(len(b2) == len(b) and b2.replace(NEW, OLD) == b, f'path rewrite {f}'); (src / f).write_bytes(b2)
    (src / 'SHA256SUMS').write_text(''.join(f'{sha((src / l.split()[1]).read_bytes())}  {l.split()[1]}\n' for l in (inputs / 'SHA256SUMS').read_text().splitlines()))
    base = out / 'base.img'; base.write_bytes(public_base(BASE.read_bytes()))
    for d in ('image', 'again'):
        r = subprocess.run([PACK, 'pack', base, sha(base.read_bytes()), src, sha((src / 'SHA256SUMS').read_bytes()), out / d, ko, sha(ko.read_bytes()), BT, BT_SHA, WIFI, WIFI_SHA, CONSYS, CONSYS_SHA], capture_output=True, text=True, timeout=300)
        need(r.returncode == 0, 'packer: ' + r.stderr[-300:])
    img = (out / 'image/boot.img').read_bytes(); need(img == (out / 'again/boot.img').read_bytes(), 'two builds differ')
    subprocess.run(['rm', '-r', out / 'again', base], check=True)
    need({e[0]: sha(e[2]) for e in layers(img)[2] if e[0] and e[0].startswith('lib/firmware/') and e[2]} == FIRMWARE, 'touch firmware is not the published one')
    if private:
        k1, d1, o1, i1 = layers(private.read_bytes()); k2, d2, o2, i2 = layers(img); need((k1, d1) == (k2, d2), 'kernel or DTB differs')
        head = lambda e: [(n, h[1], h[2], h[3]) for n, h, _ in e if n]; need(head(o1) == head(o2) and head(i1) == head(i2), 'names, modes or owners differ')
        a, b = {e[0]: e[2] for e in i1 if e[0]}, {e[0]: e[2] for e in i2 if e[0]}; kinds = {}
        for f in a:
            if a[f] == b[f]: continue
            kinds[f] = 'media tables' if f in MEDIA and b[f] == public_media(a[f]) else 'path only' if a[f].replace(OLD, NEW) == b[f] else \
                'digest record' if re.sub(rb'[0-9a-f]{64}', b'', a[f]) == re.sub(rb'[0-9a-f]{64}', b'', b[f]) else 'UNEXPECTED'
        oo = [x[0] for x, y in zip(o1, o2) if x[0] and x[2] != y[2]]; need(set(oo) <= {'init', ARCHIVE, TXD}, 'outer files differ')
        for f, k in sorted(kinds.items()): print(f'{k}\t{f}')
        need('UNEXPECTED' not in kinds.values(), 'unexpected difference')
    full = img.ljust(33554432, b'\0'); (out / 'boot.img').write_bytes(full)
    print(json.dumps({'boot_img_sha256': sha(full), 'unpadded_sha256': sha(img), 'unpadded_bytes': len(img), 'module_sha256': sha(ko.read_bytes()), 'rewritten_paths': n}, indent=1))


main()
