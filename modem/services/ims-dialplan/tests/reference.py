"""Produce a synthetic transcript using both unmodified Python dial plans."""
import importlib.util
import itertools
import os
from pathlib import Path
import random
import sys
import tempfile
import xml.etree.ElementTree as ET


def load(directory):
    base = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib"
    spec = importlib.util.spec_from_file_location("dialplan", base / directory / "dialplan.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def documents():
    providers = b"""<?xml version='1.0' encoding='utf-8'?>
    <!-- synthetic -->
    <!DOCTYPE serviceproviders SYSTEM 'serviceproviders.2.dtd'>
    <serviceproviders>
      <country code="us"><a><network-id mcc="001" mnc="01"/></a></country>
      <country code="u&#83;"><network-id mcc="001" mnc="012"/></country>
      <country code="ca"><network-id mcc="001" mnc="013"/></country>
      <network-id mcc="001" mnc="03"/>
      <country code="bad"><network-id mcc="001" mnc="04"/></country>
    </serviceproviders>"""
    apns = b'<apns><apn mcc="001" mnc="014"/><apn mcc="001" mnc="02"/></apns>'
    yield from itertools.product(
        [None, b"", providers, providers[:-5], b"\xef\xbb\xbf" + providers,
         b'<network-id mcc="001" mnc="01"/>',
         b'<r xmlns="urn:ignore"><network-id mcc="001" mnc="01"/></r>'],
        [None, apns, apns[:-1], b'<apn mcc="001" mnc="015"/>'],
    )
    rng = random.Random(661)
    for _ in range(32):
        rows = []
        apn_rows = []
        for _ in range(15):
            mnc = rng.choice(["01", "02", "03", "010", "011", "013", "0", "0123", "０１"])
            code = rng.choice(["us", "US", "ca", "ß", "bad", ""])
            attrs = f'mnc="{mnc}" mcc="001"'
            if rng.randrange(3):
                rows.append(f'<country code="{code}"><network-id {attrs}/></country>')
            else:
                apn_rows.append(f"<apn {attrs}/>")
        yield (("<r>" + "".join(rows) + "</r>").encode(),
               ("<r>" + "".join(apn_rows) + "</r>").encode())


def transcript(module, root):
    module.PROVIDERS = str(root / "providers.xml")
    module.APNS_CONF = str(root / "apns.xml")
    identities = ["", "00101", "001010", "001011", "001012", "001013", "001014",
                  "001015", "001020", "001030", "001040", "001000", "001010\n",
                  "00101０", "001010000000000", "0010100000000000"]
    numbers = ["", "*1234567#", "+100000", "+1000000", "+0000000", "+100000000000000",
               "+1000000000000000", "+1000000\n", "2025550123", "2025550124",
               "2025550125", "2025550126", "123456", "1234567", "123456７",
               "12345678901234567890", "123456789012345678901"]
    for providers, apns in documents():
        module.regions_by_plmn.cache_clear()
        for path, data in [(Path(module.PROVIDERS), providers), (Path(module.APNS_CONF), apns)]:
            if data is None:
                path.unlink(missing_ok=True)
            else:
                path.write_bytes(data)
        try:
            regions = module.regions_by_plmn()
        except (OSError, ET.ParseError):
            regions = {}
        pairs = ",".join(f"{p}={r}" for p in sorted(regions) for r in sorted(regions[p]))
        print("D", providers.hex() if providers is not None else "-",
              apns.hex() if apns is not None else "-", pairs, sep="\t")
        for imsi in identities:
            home = module.home_plmn(imsi) or ""
            region = module.home_region(imsi) or ""
            for number in numbers:
                print("Q", imsi.encode().hex(), number.encode().hex(), home, region,
                      module.full_number(number, imsi) or "", sep="\t")


if __name__ == "__main__":
    if not sys.flags.isolated or not sys.dont_write_bytecode or not sys.flags.no_site:
        raise SystemExit("use python3 -I -B -S tests/reference.py")
    with tempfile.TemporaryDirectory(dir=os.environ.get("EVIDENCE")) as scratch:
        for directory in ["a22x-volte", "a22x-volte2"]:
            transcript(load(directory), Path(scratch))
