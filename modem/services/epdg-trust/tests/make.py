#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Make the public test certificates in tests/data. Nothing here is a secret
or belongs to an operator. Rust tests use a clock of 2026-07-01."""
import datetime
import pathlib
import sys

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, rsa
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

NAME = "epdg.epc.mnc001.mcc001.pub.3gppnetwork.org"
OUT = pathlib.Path(sys.argv[1])


def day(year):
    return datetime.datetime(year, 1, 1, tzinfo=datetime.timezone.utc)


def make(subject, key, issuer=None, name=None, years=(2020, 2040), ca=False, uses=None):
    title = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, subject)])
    signer, by = issuer or (key, title)
    b = x509.CertificateBuilder().subject_name(title).issuer_name(by)
    b = b.public_key(key.public_key()).serial_number(x509.random_serial_number())
    b = b.not_valid_before(day(years[0])).not_valid_after(day(years[1]))
    b = b.add_extension(x509.BasicConstraints(ca, None), True)
    if name:
        b = b.add_extension(x509.SubjectAlternativeName([x509.DNSName(name)]), False)
    if uses:
        b = b.add_extension(x509.ExtendedKeyUsage(uses), False)
    return b.sign(signer, hashes.SHA256()), title


def write(name, data):
    (OUT / name).write_bytes(data)


def save(name, cert):
    write(name + ".der", cert.public_bytes(serialization.Encoding.DER))


def secret(name, key):
    f = serialization
    write(name + ".pk8", key.private_bytes(f.Encoding.DER, f.PrivateFormat.PKCS8, f.NoEncryption()))


root = ec.generate_private_key(ec.SECP384R1())
root_cert, root_name = make("Lab Root", root, ca=True)
write("root.pem", b"# lab\n" + root_cert.public_bytes(serialization.Encoding.PEM))
other = ec.generate_private_key(ec.SECP256R1())
other_cert, other_name = make("Lab Root", other, ca=True)
middle = rsa.generate_private_key(65537, 2048)
middle_cert, middle_name = make("Lab Issuer", middle, (root, root_name), ca=True)
save("middle", middle_cert)

key = rsa.generate_private_key(65537, 2048)
secret("rsa", key)
p256 = ec.generate_private_key(ec.SECP256R1())
secret("p256", p256)
p384 = ec.generate_private_key(ec.SECP384R1())
secret("p384", p384)
by = (middle, middle_name)
ike = x509.ObjectIdentifier("1.3.6.1.5.5.7.3.17")
save("good", make(NAME, key, by, NAME, uses=[ike])[0])
save("good256", make(NAME, p256, by, NAME, uses=[ExtendedKeyUsageOID.SERVER_AUTH])[0])
save("good384", make(NAME, p384, by, NAME)[0])
save("expired", make(NAME, key, by, NAME, years=(2020, 2026))[0])
save("early", make(NAME, key, by, NAME, years=(2027, 2040))[0])
save("name", make(NAME, key, by, NAME.replace("mnc001", "mnc002"))[0])
# The right name in the subject only, which nobody may use for this.
save("subject", make(NAME, key, by)[0])
save("usage", make(NAME, key, by, NAME, uses=[ExtendedKeyUsageOID.CLIENT_AUTH])[0])
# An issuer with the same name and another key.
save("foreign", make(NAME, key, (other, other_name), NAME)[0])
# Signed by a certificate which is no CA.
save("pretender", make(NAME, p256, (key, x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, NAME)])), NAME)[0])
