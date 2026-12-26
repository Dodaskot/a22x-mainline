#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Host tool: a small ePDG with its AAA server, on loopback only.

It shares no code with the Rust client. MILENAGE, IKEv2, EAP-AKA and ESP
are written from TS 35.206, RFC 7296, RFC 4187 and RFC 4303, on top of
hashlib and the cryptography package. The subscriber is test set 1 of
TS 35.208. Its certificate is made anew for every run. Any difference is an
assertion, and exit status 0 means that the client authenticated both sides,
echoed every packet and deleted its SA.

usage: epdg.py [OPTION...] -- CLIENT [ARGUMENT...]
--old        SHA-1 and AES-128 everywhere
--sha        384 or 512: SHA-2 of this size everywhere
--group      2, 5, 14, 15 or 16: its only Diffie-Hellman group
--short      the client is told to use this group alone
--opaque     ID_KEY_ID and private numbers, as some clients have them
--xcbc       AES-XCBC-MAC-96 for ESP
--ip         4, 6 or 46: what the client asks for, 46 by default
--give       the same for what it gets
--split      long answers in fragments, in the wrong order
--eaponly    no certificate, only EAP-AKA (RFC 5998)
--atonce     the client sends its identity in the first IKE_AUTH
--plain      EAP-Request/Identity instead of AKA-Identity
--rekey      this side replaces both SAs, and the client has to do it later
--signature  rsa, pss, ecdsa or ecdsa14: the AUTH method
--wrong      foreign, expired, name or signature: the client has to refuse
--reach      the client only asks for the first exchange
--inspect    the client only asks for the certificate
@ANCHORS@ and @NAME@ in ARGUMENT are replaced.
"""
import argparse
import datetime
import hashlib
import hmac
import ipaddress
import os
import pathlib
import select
import socket
import struct
import subprocess
import sys
import tempfile

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa, utils
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

PRIMES = {
    int(group): int(prime, 16)
    for group, prime in (
        line.split()
        for line in (pathlib.Path(__file__).parent / "../../ims-access/src/swu/tests/primes.tsv")
        .read_text()
        .splitlines()
    )
}
LOCAL = ipaddress.ip_address("2001:db8:1::a22")
PROXIES = [ipaddress.ip_address(f"2001:db8:5::{n}") for n in (1, 2)]
INNER = {
    "6": (LOCAL, PROXIES),
    "4": (ipaddress.ip_address("192.0.2.22"), [ipaddress.ip_address(f"192.0.2.{n}") for n in (1, 2)]),
}
NAI = b"0001010123456789@nai.epc.mnc001.mcc001.3gppnetwork.org"
NOBODY = b"anonymous@nai.epc.mnc001.mcc001.3gppnetwork.org"
NAME = "epdg.epc.mnc001.mcc001.pub.3gppnetwork.org"
RESPONDER = b"\x02\0\0\0epdg.example.invalid"


class Certificate:
    """A root, an issuer and the ePDG, and the signature of its AUTH."""

    def __init__(self, options):
        self.method = options.signature
        ecdsa = self.method.startswith("ecdsa")
        self.key = (
            ec.generate_private_key(ec.SECP256R1())
            if ecdsa
            else rsa.generate_private_key(65537, 2048)
        )
        self.wrong = options.wrong
        root = ec.generate_private_key(ec.SECP384R1())
        middle = rsa.generate_private_key(65537, 3072)
        self.root = self.make("Root", root, root, "Root", True)
        issuer = self.make("Issuer", middle, root, "Root", True)
        signer = root if self.wrong == "foreign" else middle
        leaf = self.make("ePDG", self.key, signer, "Issuer", False)
        self.chain = [c.public_bytes(serialization.Encoding.DER) for c in (leaf, issuer)]

    def make(self, subject, key, signer, issuer, ca):
        name = lambda n: x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, n)])
        now = datetime.datetime.now(datetime.timezone.utc)
        end = -1 if self.wrong == "expired" and not ca else 9
        b = x509.CertificateBuilder().subject_name(name(subject)).issuer_name(name(issuer))
        b = b.public_key(key.public_key()).serial_number(x509.random_serial_number())
        b = b.not_valid_before(now - datetime.timedelta(9))
        b = b.not_valid_after(now + datetime.timedelta(end))
        b = b.add_extension(x509.BasicConstraints(ca, None), True)
        if not ca:
            host = "epdg.example.invalid" if self.wrong == "name" else NAME
            b = b.add_extension(x509.SubjectAlternativeName([x509.DNSName(host)]), False)
        return b.sign(signer, hashes.SHA256())

    def sign(self, data):
        if self.wrong == "signature":
            data += b"x"
        sha = hashes.SHA256()
        if self.method == "rsa":
            return b"\x01\0\0\0" + self.key.sign(data, padding.PKCS1v15(), hashes.SHA1())
        if self.method == "pss":
            tag = self.key.sign(data, padding.PSS(padding.MGF1(sha), 32), sha)
            # RSASSA-PSS with SHA-256, MGF1 with SHA-256 and 32 octets of salt.
            name = bytes.fromhex(
                "304106092a864886f70d01010a3034a00f300d06096086480165030402010500"
                "a11c301a06092a864886f70d010108300d06096086480165030402010500a203020120"
            )
            return b"\x0e\0\0\0" + bytes([len(name)]) + name + tag
        tag = self.key.sign(data, ec.ECDSA(sha))
        if self.method == "ecdsa14":
            name = bytes.fromhex("300a06082a8648ce3d040302")
            return b"\x0e\0\0\0" + bytes([len(name)]) + name + tag
        both = b"".join(n.to_bytes(32) for n in utils.decode_dss_signature(tag))
        return b"\x09\0\0\0" + both


def xor(a, b):
    return bytes(x ^ y for x, y in zip(a, b, strict=True))


def milenage():
    """RAND, AUTN, RES, CK and IK from K, OP, SQN and AMF."""
    k = bytes.fromhex("465b5ce8b199b49faa5f0a2ee238a6bc")
    op = bytes.fromhex("cdc202d5123e20f62b6d676ac72cb318")
    rand = bytes.fromhex("23553cbe9637a89d218ae64dae47bf35")
    sqn, amf = bytes.fromhex("ff9bb4d0b607"), bytes.fromhex("b9b9")

    def e(block):
        c = Cipher(algorithms.AES(k), modes.ECB()).encryptor()
        return c.update(block) + c.finalize()

    def rotate(block, bits):
        n = int.from_bytes(block)
        return ((n << bits | n >> (128 - bits)) & (2**128 - 1)).to_bytes(16)

    opc = xor(e(op), op)
    temp = e(xor(rand, opc))

    def out(bits, constant):
        mixed = xor(rotate(xor(temp, opc), bits), constant.to_bytes(16))
        return xor(e(mixed), opc)

    in1 = (sqn + amf) * 2
    mac = xor(e(xor(temp, rotate(xor(in1, opc), 64))), opc)[:8]
    second = out(0, 1)
    autn = xor(sqn, second[:6]) + amf + mac
    return rand, autn, second[8:], out(32, 2), out(64, 4)


def fips186(key):
    """The EAP-AKA PRF. G is SHA-1 without padding, so it is written out."""

    def g(value):
        block = value + bytes(44)
        w = list(struct.unpack(">16I", block))
        left = lambda n, s: (n << s | n >> (32 - s)) & 0xFFFFFFFF
        for i in range(16, 80):
            w.append(left(w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16], 1))
        start = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0]
        a, b, c, d, f = start
        for i in range(80):
            if i < 20:
                m, k = b & c | ~b & d, 0x5A827999
            elif i < 40:
                m, k = b ^ c ^ d, 0x6ED9EBA1
            elif i < 60:
                m, k = b & c | b & d | c & d, 0x8F1BBCDC
            else:
                m, k = b ^ c ^ d, 0xCA62C1D6
            t = left(a, 5) + (m & 0xFFFFFFFF) + f + k + w[i] & 0xFFFFFFFF
            a, b, c, d, f = t, a, left(b, 30), c, d
        done = [x + y & 0xFFFFFFFF for x, y in zip(start, [a, b, c, d, f])]
        return struct.pack(">5I", *done)

    out, x = b"", int.from_bytes(key)
    for _ in range(8):
        w = g(x.to_bytes(20))
        out += w
        x = (1 + x + int.from_bytes(w)) % 2**160
    return out


class Algorithm:
    def __init__(self, old, sha=256):
        self.hash = "sha1" if old else f"sha{sha}"
        self.size, self.tag = (20, 12) if old else (sha // 8, sha // 16)
        self.key = 16 if old else 32

    def prf(self, key, data):
        return hmac.digest(key, data, self.hash)

    mac = prf

    def plus(self, key, seed, size):
        out, last, n = b"", b"", 1
        while len(out) < size:
            last = self.prf(key, last + seed + bytes([n]))
            out, n = out + last, n + 1
        return out[:size]

    def seal(self, head, plain, cipher, integrity):
        iv = os.urandom(16)
        c = Cipher(algorithms.AES(cipher), modes.CBC(iv)).encryptor()
        out = head + iv + c.update(plain) + c.finalize()
        return out + self.mac(integrity, out)[: self.tag]

    def open(self, packet, at, cipher, integrity):
        body, tag = packet[: -self.tag], packet[-self.tag :]
        assert hmac.compare_digest(self.mac(integrity, body)[: self.tag], tag), "tag"
        c = Cipher(algorithms.AES(cipher), modes.CBC(body[at : at + 16])).decryptor()
        return c.update(body[at + 16 :]) + c.finalize()


class Xcbc(Algorithm):
    """ESP with the integrity check of RFC 3566."""

    def __init__(self, old):
        super().__init__(old)
        self.size, self.tag = 16, 12

    def mac(self, key, data):
        def aes(key, blocks, mode):
            c = Cipher(algorithms.AES(key), mode).encryptor()
            return c.update(blocks) + c.finalize()

        first, *ends = (aes(key, bytes([n]) * 16, modes.ECB()) for n in (1, 2, 3))
        whole = data and len(data) % 16 == 0
        if not whole:
            data += b"\x80" + bytes(-(len(data) + 1) % 16)
        data = data[:-16] + xor(data[-16:], ends[not whole])
        return aes(first, data, modes.CBC(bytes(16)))[-16:]


def split(data, sizes):
    out = []
    for size in sizes:
        out.append(data[:size])
        data = data[size:]
    assert not data
    return out


def payloads(kind, data):
    out = []
    while kind:
        following, _, size = struct.unpack_from(">BBH", data)
        out.append((kind, data[4:size]))
        kind, data = following, data[size:]
    assert not data
    return out


def chain(items):
    kinds = [kind for kind, _ in items] + [0]
    data = b"".join(
        struct.pack(">BBH", following, 0, 4 + len(body)) + body
        for following, (_, body) in zip(kinds[1:], items)
    )
    return kinds[0], data


def transforms(body, wanted=1):
    size, number, protocol, spi, count = struct.unpack_from(">xxHBBBB", body)
    assert size == len(body) and number == wanted
    rest, out = body[8 + spi :], set()
    for _ in range(count):
        length, kind, name = struct.unpack_from(">xxHBxH", rest)
        out.add((kind, name, rest[8:length]))
        rest = rest[length:]
    assert not rest
    return protocol, body[8 : 8 + spi], out


def proposal(protocol, spi, chosen):
    body = b""
    for i, (kind, name, extra) in enumerate(chosen):
        more = 3 if i + 1 < len(chosen) else 0
        body += struct.pack(">BBHBBH", more, 0, 8 + len(extra), kind, 0, name) + extra
    size = 8 + len(spi) + len(body)
    return struct.pack(">BBHBBBB", 0, 0, size, 1, protocol, len(spi), len(chosen)) + spi + body


def eap(code, name, body=b""):
    return struct.pack(">BBH", code, name, 4 + len(body)) + body


def udp_sum(source, target, data):
    return old_sum(source.packed + target.packed + struct.pack(">IxxxB", len(data), 17) + data)


def old_sum(whole):
    whole += bytes(len(whole) % 2)
    n = sum(struct.unpack(f">{len(whole) // 2}H", whole))
    while n >> 16:
        n = (n & 0xFFFF) + (n >> 16)
    return n


class Sa:
    """The keys of one IKE SA. asked is true if this side is its initiator."""

    def __init__(self, a, spis, seed, nonces, asked):
        self.a, self.spis, self.asked, self.next = a, spis, asked, 0
        sizes = [a.size] * 3 + [a.key] * 2 + [a.size] * 2
        keys = split(a.plus(seed, nonces + b"".join(spis), sum(sizes)), sizes)
        self.d = keys[0]
        both = (keys[1::2], keys[2::2])
        # Integrity, encryption and identity of the client, then ours.
        self.theirs, self.ours = reversed(both) if asked else both

    def seal(self, first, data, exchange, response, number, extra=b""):
        pad = -(len(data) + 1) % 16
        plain = data + os.urandom(pad) + bytes([pad])
        size = 4 + len(extra) + 16 + len(plain) + self.a.tag
        flags = (0x20 if response else 0) | (8 if self.asked else 0)
        kind = 53 if extra else 46
        head = struct.pack(
            ">8s8sBBBBII", *self.spis, kind, 0x20, exchange, flags, number, 28 + size
        )
        head += struct.pack(">BBH", first, 0, size) + extra
        return self.a.seal(head, plain, self.ours[1], self.ours[0])


class Child:
    def __init__(self, a, keys, inbound, outbound, asked):
        self.a, self.inbound, self.outbound = a, inbound, outbound
        both = split(keys, [a.key, a.size] * 2)
        self.theirs, self.ours = (both[2:], both[:2]) if asked else (both[:2], both[2:])
        self.last = self.sequence = 0


class Gateway:
    def __init__(self, options):
        self.o, self.a = options, Algorithm(options.old, options.sha)
        self.certificate = Certificate(options)
        self.sockets = []
        for port in (500, 4500):
            s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            s.bind(("127.0.0.1", port))
            self.sockets.append(s)
        self.client = None
        self.state, self.transcript, self.partial = "init", b"", {}
        self.echoed, self.deleted = 0, False
        self.sa, self.old, self.children, self.asking = None, None, [], None
        # Replacements which were asked by the client and by this side.
        self.replaced = {"client": [0, 0], "gateway": [0, 0]}

    def bits(self):
        return struct.pack(">HH", 0x800E, 8 * self.a.key)

    def suite(self, protocol, group):
        name, prf = {256: (12, 5), 384: (13, 6), 512: (14, 7)}[self.o.sha]
        if self.o.old:
            name, prf = 2, 2
        if protocol == 3 and self.o.xcbc:
            name = 5
        out = [(1, 12, self.bits()), (3, name, b"")]
        out += [(2, prf, b"")] if protocol == 1 else [(5, 0, b"")]
        return out + ([(4, self.o.group, b"")] if group else [])

    def share(self, theirs=None):
        x, p = int.from_bytes(os.urandom(40)), PRIMES[self.o.group]
        size = p.bit_length() // 8
        public = struct.pack(">HH", self.o.group, 0) + pow(2, x, p).to_bytes(size)
        if theirs is None:
            return x, public
        return self.secret(x, theirs), public

    def secret(self, x, theirs):
        p = PRIMES[self.o.group]
        size = p.bit_length() // 8
        assert theirs[:4] == struct.pack(">HH", self.o.group, 0) and len(theirs) == 4 + size
        return pow(int.from_bytes(theirs[4:]), x, p).to_bytes(size)

    def no(self, spi, kind, data):
        first, body = chain([(41, struct.pack(">HH", 0, kind) + data)])
        return struct.pack(">8s8sBBBBII", spi, bytes(8), first, 0x20, 34, 0x20, 0, 28 + len(body)) + body

    def hello(self, data, source):
        head = struct.unpack_from(">8s8sBBBBII", data)
        assert head[1:3] == (bytes(8), 33) and head[3:7] == (0x20, 34, 8, 0)
        assert head[7] == len(data)
        items = dict((k, b) for k, b in payloads(33, data[28:]) if k != 41)
        notes = dict(
            (struct.unpack_from(">H", b, 2)[0], b[4:])
            for k, b in payloads(33, data[28:])
            if k == 41
        )
        # The destination hash is honest, the source one asks for UDP.
        address = socket.inet_aton("127.0.0.1")
        seen = hashlib.sha1(head[0] + bytes(8) + address + struct.pack(">H", 500))
        assert notes[16389] == seen.digest()
        own = socket.inet_aton(source[0]) + struct.pack(">H", source[1])
        assert notes[16388] != hashlib.sha1(head[0] + bytes(8) + own).digest()
        assert notes[16431] == b"\0\2\0\3\0\4" and 16417 not in notes
        protocol, spi, offered = transforms(items[33])
        chosen = self.suite(1, True)
        assert protocol == 1 and not spi
        assert offered.issuperset(t for t in chosen if t[0] != 4)
        groups = {t[1] for t in offered if t[0] == 4}
        assert groups == ({self.o.group} if self.o.short else {14, 15, 16})
        if items[34][:2] != struct.pack(">H", self.o.group):
            answer = self.no(head[0], 17, struct.pack(">H", self.o.group))
            return self.sockets[0].sendto(answer, source)
        shared, public = self.share(items[34])
        spis = head[0], os.urandom(8)
        self.nonces = items[40], os.urandom(32)
        first, body = chain(
            [
                (33, proposal(1, b"", chosen)),
                (34, public),
                (40, self.nonces[1]),
                (41, struct.pack(">HH", 0, 16388) + os.urandom(20)),
                (41, struct.pack(">HH", 0, 16389) + os.urandom(20)),
                (41, struct.pack(">HH", 0, 16430)),
                (41, struct.pack(">HH3H", 0, 16431, 2, 3, 4)),
            ]
        )
        answer = struct.pack(
            ">8s8sBBBBII", *spis, first, 0x20, 34, 0x20, 0, 28 + len(body)
        )
        both = b"".join(self.nonces)
        self.sa = Sa(self.a, spis, self.a.prf(both, shared), both, False)
        self.messages = data, answer + body
        self.state = "auth"
        self.sockets[0].sendto(answer + body, source)

    def send(self, sa, exchange, response, number, items):
        first, data = chain(items)
        # RFC 7383, in the wrong order, for a long answer with --split.
        parts = [data]
        if self.o.split and len(data) > 500:
            parts = [data[i : i + 400] for i in range(0, len(data), 400)]
        out = []
        for i, part in enumerate(parts):
            extra = struct.pack(">HH", i + 1, len(parts)) if len(parts) > 1 else b""
            kind = 0 if i else first
            out.append(sa.seal(kind, part, exchange, response, number, extra))
        for message in reversed(out):
            self.sockets[1].sendto(bytes(4) + message, self.client)

    def request(self, exchange, items):
        self.send(self.sa, exchange, False, self.sa.next, items)
        self.sa.next += 1

    def challenge(self):
        self.rand, autn, self.res, ck, ik = milenage()
        master = hashlib.sha1(NAI + ik + ck).digest()
        _, self.aut, self.msk, _ = split(fips186(master), [16, 16, 64, 64])
        check = hashlib.sha1(self.transcript).digest() if self.transcript else b""
        body = b"\x17\x01\0\0\x01\x05\0\0" + self.rand + b"\x02\x05\0\0" + autn
        body += bytes([134, 1 + len(check) // 4, 0, 0]) + check
        packet = eap(1, 7, body + b"\x0b\x05\0\0" + bytes(16))
        return packet[:-16] + hmac.digest(self.aut, packet, "sha1")[:16]

    def message(self, data):
        spis, kind = split(data[:16], [8, 8]), data[16]
        exchange, flags, number, size = struct.unpack_from(">BBII", data, 18)
        sa = next(s for s in (self.sa, self.old) if s and s.spis == tuple(spis))
        assert size == len(data) and kind == 46
        assert flags & ~0x20 == (0 if sa.asked else 8)
        plain = self.a.open(data, 32, sa.theirs[1], sa.theirs[0])
        items = dict(payloads(data[28], plain[: -1 - plain[-1]]))
        if flags & 0x20:
            return self.answered(sa, exchange, items)
        new = None
        if exchange == 37:
            out = self.informed(sa, items)
        elif exchange == 36:
            out, new = self.create(items)
        else:
            assert exchange == 35
            out = getattr(self, self.state)(items)
        self.send(sa, exchange, True, number, out)
        if new:
            self.old, self.sa = self.sa, new

    def informed(self, sa, items):
        gone = items.get(42)
        if gone == b"\x01\0\0\0":
            if sa is self.old:
                self.old = None
            else:
                self.deleted = True
        elif gone:
            assert gone[:4] == b"\x03\x04\0\x01"
            child = next(c for c in self.children if c.outbound == gone[4:])
            # Never the only one, and never the one which replaced it.
            assert child is self.children[0] and len(self.children) == 2
            self.children.remove(child)
            return [(42, b"\x03\x04\0\x01" + child.inbound)]
        return []

    def material(self, seed, inbound, outbound, asked):
        e = Xcbc(self.o.old) if self.o.xcbc else self.a
        keys = self.a.plus(self.sa.d, seed, 2 * (e.key + e.size))
        return Child(e, keys, inbound, outbound, asked)

    def create(self, items):
        """The client replaces a child (RFC 7296 §1.3.3) or the SA (§1.3.2)."""
        protocol, spi, offered = transforms(items[33])
        chosen = self.suite(protocol, True)
        assert offered.issuperset(chosen)
        shared, public = self.share(items[34])
        nonce = os.urandom(32)
        out = [(40, nonce), (34, public)]
        self.replaced["client"][protocol == 1] += 1
        if protocol == 1:
            assert len(spi) == 8 and 41 not in items
            own = os.urandom(8)
            seed = self.a.prf(self.sa.d, shared + items[40] + nonce)
            new = Sa(self.a, (spi, own), seed, items[40] + nonce, False)
            return [(33, proposal(1, own, chosen))] + out, new
        [child] = self.children
        assert items[41] == b"\x03\x04\x40\x09" + child.outbound
        assert (items[44], items[45]) == self.selectors
        own = os.urandom(4)
        self.children.append(self.material(shared + items[40] + nonce, own, spi, False))
        selectors = [(44, items[44]), (45, items[45])]
        return [(33, proposal(3, own, chosen))] + out + selectors, None

    def replace(self, protocol):
        own, nonce = os.urandom(8 if protocol == 1 else 4), os.urandom(32)
        x, public = self.share()
        # A second, foreign proposal comes first, as from a real product.
        chosen = self.suite(protocol, True)
        foreign = [(1, 20, struct.pack(">HH", 0x800E, 256))] + chosen[2:]
        first = proposal(protocol, own, foreign)
        second = proposal(protocol, own, chosen)
        offer = b"\x02" + first[1:] + second[:4] + b"\x02" + second[5:]
        items = [(33, offer), (40, nonce), (34, public)]
        if protocol == 3:
            [child] = self.children
            items.insert(0, (41, b"\x03\x04\x40\x09" + child.inbound))
            items += [(44, self.selectors[1]), (45, self.selectors[0])]
        self.asking = protocol, own, nonce, x
        self.request(36, items)

    def answered(self, sa, exchange, items):
        if exchange == 37:
            if sa is self.old:
                self.old = None
            elif 42 in items:
                old = self.children.pop()
                assert items[42] == b"\x03\x04\0\x01" + old.outbound
            return
        assert exchange == 36
        protocol, own, nonce, x = self.asking
        self.asking = None
        assert items[33][4] == 2, items
        got, spi, chosen = transforms(items[33], 2)
        assert got == protocol and chosen == set(self.suite(protocol, True))
        shared, nonces = self.secret(x, items[34]), nonce + items[40]
        self.replaced["gateway"][protocol == 1] += 1
        if protocol == 1:
            seed = self.a.prf(self.sa.d, shared + nonces)
            new = Sa(self.a, (own, spi), seed, nonces, True)
            self.request(37, [(42, b"\x01\0\0\0")])
            self.old, self.sa = self.sa, new
        else:
            assert (items[45], items[44]) == self.selectors
            [old] = self.children
            # The old one still receives, until its deletion is confirmed.
            self.children.insert(0, self.material(shared + nonces, own, spi, True))
            self.request(37, [(42, b"\x03\x04\0\x01" + old.inbound)])

    def auth(self, items):
        user = NAI if self.o.atonce else NOBODY
        assert items[35] == b"\x03\0\0\0" + user and items[36] == (b"\x0b" if self.o.opaque else b"\x02") + b"\0\0\0ims"
        # RFC 7651, and two generations of private numbers before it.
        asked = {"6": "00080000 00150000 40020000 40060000"}
        asked["4"] = "00010000 00140000 40000000 40050000"
        if self.o.opaque:
            asked = {"6": "00080000 40060000", "4": "00010000 40050000"}
        asked = asked.get(self.o.ip, asked["6"] + asked["4"])
        assert items[47] == bytes.fromhex("01000000" + asked)
        assert items[44][0] == len(self.o.ip)
        assert 39 not in items and items[44] == items[45]
        if self.o.eaponly:
            assert 38 not in items and items[41] == b"\0\0\x40\x21"
        else:
            assert items[38] == b"\x04" and 41 not in items
        protocol, spi, offered = transforms(items[33])
        self.chosen = self.suite(3, False)
        assert protocol == 3 and offered.issuperset(self.chosen)
        self.outbound = spi
        self.initiator = items[35]
        mac = self.a.prf(self.sa.ours[2], RESPONDER)
        signed = self.messages[1] + self.nonces[0] + mac
        out = [(36, RESPONDER)]
        if not self.o.eaponly:
            out += [(37, b"\x04" + c) for c in self.certificate.chain]
            out += [(39, self.certificate.sign(signed))]
        if self.o.atonce:
            self.state = "keyed"
            return out + [(48, self.challenge())]
        self.state = "named"
        if self.o.plain:
            return out + [(48, eap(1, 6, b"\x01"))]
        self.transcript = eap(1, 6, b"\x17\x05\0\0\x0a\x01\0\0")
        return out + [(48, self.transcript)]

    def named(self, items):
        said = items[48]
        if self.o.plain:
            assert said == eap(2, 6, b"\x01" + NAI)
        else:
            pad = bytes(-len(NAI) % 4)
            expected = b"\x17\x05\0\0\x0e" + bytes([1 + len(NAI + pad) // 4, 0, len(NAI)])
            assert said == eap(2, 6, expected + NAI + pad)
            self.transcript += said
        self.state = "keyed"
        return [(48, self.challenge())]

    def keyed(self, items):
        expected = eap(2, 7, b"\x17\x01\0\0\x03\x03\0\x40" + self.res + b"\x0b\x05\0\0" + bytes(16))
        mac = hmac.digest(self.aut, expected, "sha1")[:16]
        assert items[48] == expected[:-16] + mac
        self.state = "proven"
        return [(48, eap(3, 7))]

    def proven(self, items):
        a = self.a
        secret = a.prf(self.msk, b"Key Pad for IKEv2")
        signed = self.messages[0] + self.nonces[1] + a.prf(self.sa.theirs[2], self.initiator)
        assert items[39] == b"\x02\0\0\0" + a.prf(secret, signed)
        signed = self.messages[1] + self.nonces[0] + a.prf(self.sa.ours[2], RESPONDER)
        ours = b"\x02\0\0\0" + a.prf(secret, signed)
        inbound = os.urandom(4)
        self.children = [self.material(b"".join(self.nonces), inbound, self.outbound, False)]
        config, line, all_ = b"\x02\0\0\0", [], []
        given = self.o.give or self.o.ip
        for version, (local, proxies) in INNER.items():
            if version not in given:
                continue
            own = local.packed + (b"\x40" if version == "6" else b"")
            kind = {"6": (8, 21, 8), "4": (1, 20, 7)}[version]
            if self.o.opaque:
                kind = kind[0], {21: 16390, 20: 16389}[kind[1]], kind[2]
            config += struct.pack(">HH", kind[0], len(own)) + own
            for proxy in proxies:
                config += struct.pack(">HH", kind[1], len(proxy.packed)) + proxy.packed
            size = len(local.packed)
            head = struct.pack(">BBHHH", kind[2], 0, 8 + 2 * size, 0, 65535)
            line.append(head + local.packed * 2)
            all_.append(head + bytes(size) + b"\xff" * size)
        self.selectors = tuple(bytes([len(s), 0, 0, 0]) + b"".join(s) for s in (line, all_))
        self.local, self.proxies = INNER["6" if "6" in given else "4"]
        self.state = "over"
        return [
            (39, ours),
            (47, config),
            (33, proposal(3, inbound, self.chosen)),
            (44, self.selectors[0]),
            (45, self.selectors[1]),
        ]

    def esp(self, data):
        spi, sequence = data[:4], struct.unpack_from(">I", data, 4)[0]
        child = next(c for c in self.children if c.inbound == spi)
        assert sequence == child.last + 1
        child.last = sequence
        plain = child.a.open(data, 8, *child.theirs)
        pad, following = plain[-2:]
        assert following == {6: 41, 4: 4}[plain[0] >> 4]
        assert plain[-2 - pad : -2] == bytes(range(1, pad + 1))
        self.packet(plain[: -2 - pad])

    def packet(self, packet):
        assert len(packet) <= 1280
        if packet[0] >> 4 == 4:
            return self.old_packet(packet)
        version, size, kind, _, source, target = struct.unpack_from(">IHBB16s16s", packet)
        source, target = ipaddress.ip_address(source), ipaddress.ip_address(target)
        assert version == 6 << 28 and size == len(packet) - 40
        assert source == self.local and target in self.proxies
        payload = packet[40:]
        if kind == 44:
            kind, place, name = struct.unpack_from(">BxHI", payload)
            payload = self.join(name, place & ~7, place & 1, payload[8:])
        if payload:
            self.reply(kind, source, target, payload)

    def old_packet(self, packet):
        fields = struct.unpack_from(">BBHHHBBH4s4s", packet)
        first, _, size, name, place, _, kind, _, source, target = fields
        source, target = ipaddress.ip_address(source), ipaddress.ip_address(target)
        assert first == 0x45 and size == len(packet) and old_sum(packet[:20]) == 0xFFFF
        assert source == self.local and target in self.proxies
        payload = packet[20:]
        if place:
            assert not place & 0xC000
            payload = self.join(name, 8 * (place & 0x1FFF), place & 0x2000, payload)
        if payload:
            self.reply(kind, source, target, payload)

    def join(self, name, place, more, data):
        parts = self.partial.setdefault(name, {})
        parts[place] = data
        if not more:
            parts["end"] = place + len(data)
        size = sum(len(v) for k, v in parts.items() if k != "end")
        if parts.get("end") != size:
            return None
        del parts["end"], self.partial[name]
        return b"".join(parts[k] for k in sorted(parts))

    def reply(self, kind, source, target, payload):
        if kind == 17:
            assert udp_sum(source, target, payload) == 0xFFFF
            assert payload[:4] == struct.pack(">HH", 5060, 5060)
            head = struct.pack(">HHHH", 5060, 5060, len(payload), 0)
            answer = head + payload[:7:-1]
            check = 0xFFFF - udp_sum(target, source, answer) or 0xFFFF
            payload = head[:6] + struct.pack(">H", check) + payload[:7:-1]
        else:
            assert kind == 50
            payload = payload[::-1]
        self.inside(kind, target, payload)
        self.echoed += 1
        if self.o.rekey and self.echoed in (14, 28):
            self.replace(3 if self.echoed == 14 else 1)

    def inside(self, kind, source, payload):
        if source.version == 4:
            packets = []
            for at in range(0, len(payload), 1256):
                chunk = payload[at : at + 1256]
                place = at // 8 | (0x2000 if at + 1256 < len(payload) else 0)
                head = struct.pack(
                    ">BBHHHBBH4s4s", 0x45, 0, 20 + len(chunk), 77 + self.echoed, place, 60,
                    kind, 0, source.packed, self.local.packed,
                )  # fmt: skip
                check = struct.pack(">H", 0xFFFF - old_sum(head))
                packets.append(head[:10] + check + head[12:] + chunk)
            return self.wrap(packets, 4)
        chunks = [payload[i : i + 1232] for i in range(0, len(payload), 1232)]
        packets = []
        for i, chunk in enumerate(chunks):
            if len(payload) > 1240:
                place = i * 1232 | (i + 1 < len(chunks))
                chunk, outer = struct.pack(">BxHI", kind, place, 77 + self.echoed) + chunk, 44
            else:
                chunk, outer = payload, kind
            head = struct.pack(">IHBB", 6 << 28, len(chunk), outer, 60)
            packets.append(head + source.packed + self.local.packed + chunk)
            if outer != 44:
                break
        self.wrap(packets, 41)

    def wrap(self, packets, following):
        child = self.children[0]
        for packet in reversed(packets):
            child.sequence += 1
            pad = -(len(packet) + 2) % 16
            plain = packet + bytes(range(1, pad + 1)) + bytes([pad, following])
            data = child.outbound + struct.pack(">I", child.sequence)
            data = child.a.seal(data, plain, *child.ours)
            # Before each good packet, one with a wrong tag and a replay.
            for bad in (data[:-1] + bytes([data[-1] ^ 1]), data, data):
                self.sockets[1].sendto(bad, self.client)

    def run(self):
        with tempfile.NamedTemporaryFile() as anchors:
            root = self.certificate.root.public_bytes(serialization.Encoding.PEM)
            anchors.write(root)
            anchors.flush()
            names = {"@ANCHORS@": anchors.name, "@NAME@": NAME}
            with subprocess.Popen([names.get(w, w) for w in self.o.client]) as client:
                self.serve(client)
        assert client.returncode == 0
        if self.o.reach:
            assert self.state == "auth" and self.client is None
        elif self.o.group < 14 and not self.o.short:
            # The client does not follow a wish for a short group.
            assert self.sa is None and self.state == "init"
        elif self.o.wrong or self.o.inspect:
            # It has not even answered the request for its identity.
            assert self.state in ("named", "keyed") and not self.children
        else:
            assert self.deleted and self.echoed == (84 if self.o.rekey else 14)
            assert not self.old and len(self.children) == 1
        if self.o.rekey:
            print("replaced", self.replaced)
            assert self.replaced["gateway"] == [1, 1]
            assert self.replaced["client"][0] >= 2 and self.replaced["client"][1] >= 1
        print("gateway ok")

    def serve(self, client):
        try:
            while client.poll() is None:
                for s in select.select(self.sockets, [], [], 0.1)[0]:
                    data, source = s.recvfrom(65536)
                    if s is self.sockets[0]:
                        self.hello(data, source)
                        continue
                    self.client = source
                    if data[:4] == bytes(4):
                        self.message(data[4:])
                    elif data != b"\xff":
                        self.esp(data)
        finally:
            client.kill()


def main():
    parser = argparse.ArgumentParser()
    for name in ("old", "xcbc", "split", "atonce", "plain", "rekey", "short", "opaque", "eaponly", "reach", "inspect"):
        parser.add_argument(f"--{name}", action="store_true")
    parser.add_argument("--ip", default="46")
    parser.add_argument("--give")
    parser.add_argument("--signature", default="pss")
    parser.add_argument("--group", type=int, default=14)
    parser.add_argument("--sha", type=int, default=256)
    parser.add_argument("--wrong")
    parser.add_argument("client", nargs="+")
    vectors = [v.hex() for v in milenage()]
    assert vectors[1:] == [
        "55f328b43577b9b94a9ffac354dfafb3",
        "a54211d5e3ba50bf",
        "b40ba9a3c58b2a05bbf0d987b21bf8cb",
        "f769bcd751044604127672711c6d3441",
    ]
    Gateway(parser.parse_args()).run()


if __name__ == "__main__":
    sys.exit(main())
