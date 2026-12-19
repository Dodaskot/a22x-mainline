"""Resolve the home SIM network and format destinations in its numbering plan."""
import re
import xml.etree.ElementTree as ET
from functools import lru_cache

PROVIDERS = "/usr/share/mobile-broadband-provider-info/serviceproviders.xml"
APNS_CONF = "/usr/share/mobile-broadband-provider-info/apns-conf.xml"
E164 = re.compile(r"\+[1-9][0-9]{6,14}\Z")


def home_plmn(imsi, providers=None, apns=None):
    """Infer a unique listed home PLMN from the SIM. Keep ambiguous MNC lengths unknown."""
    if not re.fullmatch(r'[0-9]{6,15}', imsi or ''):
        return None
    mcc = imsi[:3]
    candidates = {imsi[3:5], imsi[3:6]}
    matches = set()
    for path, tag in ((providers or PROVIDERS, 'network-id'), (apns or APNS_CONF, 'apn')):
        try:
            root = ET.parse(path).getroot()
        except (OSError, ET.ParseError):
            continue
        matches.update(row.get('mnc') for row in root.iter(tag)
                       if row.get('mcc') == mcc and row.get('mnc') in candidates)
    if len(matches) == 1:
        return mcc + matches.pop()
    return None


@lru_cache(maxsize=1)
def regions_by_plmn():
    """Keep only public network prefixes in the cache."""
    regions = {}
    for country in ET.parse(PROVIDERS).getroot().findall("country"):
        region = country.get("code", "").upper()
        if not re.fullmatch(r"[A-Z]{2}", region):
            continue
        for network in country.iter("network-id"):
            mcc, mnc = network.get("mcc", ""), network.get("mnc", "")
            if re.fullmatch(r"[0-9]{3}", mcc) and re.fullmatch(r"[0-9]{2,3}", mnc):
                regions.setdefault(mcc + mnc, set()).add(region)
    return regions


def home_region(imsi):
    if not re.fullmatch(r"[0-9]{6,15}", imsi or ""):
        return None
    try:
        regions = regions_by_plmn()
    except (OSError, ET.ParseError):
        return None
    # MNCs can have two or three digits. Conflicting matches are ambiguous.
    matches = regions.get(imsi[:5], set()) | regions.get(imsi[:6], set())
    return next(iter(matches)) if len(matches) == 1 else None


def normalize_national(number, region):
    try:
        import phonenumbers
    except ImportError:
        pass
    else:
        try:
            parsed = phonenumbers.parse(number, region)
        except phonenumbers.NumberParseException:
            return None
        if phonenumbers.is_valid_number(parsed):
            return phonenumbers.format_number(parsed, phonenumbers.PhoneNumberFormat.E164)
        return None

    # Debian Phosh includes the Evolution Data Server library even when its
    # optional introspection bindings and Python phonenumbers are absent.
    import ctypes as c
    try:
        lib = c.CDLL("libebook-contacts-1.2.so.4")
        glib = c.CDLL("libglib-2.0.so.0")
    except OSError:
        return None
    lib.e_phone_number_from_string.argtypes = [c.c_char_p, c.c_char_p, c.c_void_p]
    lib.e_phone_number_from_string.restype = c.c_void_p
    lib.e_phone_number_to_string.argtypes = [c.c_void_p, c.c_int]
    lib.e_phone_number_to_string.restype = c.c_void_p
    lib.e_phone_number_free.argtypes = [c.c_void_p]
    lib.e_phone_number_free.restype = None
    glib.g_free.argtypes = [c.c_void_p]
    glib.g_free.restype = None
    parsed = lib.e_phone_number_from_string(number.encode("ascii"), region.encode("ascii"), None)
    if not parsed:
        return None
    try:
        formatted = lib.e_phone_number_to_string(parsed, 0)  # E_PHONE_NUMBER_FORMAT_E164
        try:
            return c.string_at(formatted).decode("ascii") if formatted else None
        finally:
            glib.g_free(formatted)
    finally:
        lib.e_phone_number_free(parsed)


def full_number(number, imsi):
    """Leave service codes and unrecognized national forms for ordinary dialing."""
    if E164.fullmatch(number):
        return number
    if not re.fullmatch(r"[0-9]{7,20}", number):
        return None
    region = home_region(imsi)
    if region:
        formatted = normalize_national(number, region)
        if formatted and E164.fullmatch(formatted):
            return formatted
    return None
