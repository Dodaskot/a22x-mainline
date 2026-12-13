"""Verify local A22x build inputs. No storage, process or device access."""
from dataclasses import dataclass
from hashlib import sha256
import json
import re
from types import MappingProxyType

__all__ = ("Authority", "Refused", "recipe", "prepare", "verify_release", "remove_sms_fixture")

_MAX_FILE = 96 << 20
_MAX_TOTAL = 512 << 20
_TABLE = "service_table.bin"
_ROLE = re.compile(r"[A-Za-z0-9_]{1,128}\.(?:c|inc|h|bin)")
_OUTPUT = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}")
_ADAPTERS = MappingProxyType({
    "local-table.mk": "494f2a5a0ba479f2036b4769220a475729e592f819d63f2aab334c5e396cde87",
    "service_table.S": "dbaf70aef005bca972f59ce0d670e6bfcd73a0994ba161d2bc8743f875756496",
})


@dataclass(frozen=True)
class _Layout:
    count: int
    digest: str
    # Zero-based positions in the complete, verified, ASCII-sorted role list.
    header: int
    preload: int
    messaging: int


_LAYOUTS = MappingProxyType({
    "tcp": _Layout(6609, "0cd3ab887e7ec1b10606fc35bb3ec6926c00150115f134e5fab654bd346462e4",
                   6486, 6579, 6518),
    "events": _Layout(6612, "6e18870590310978cee73b5d42d0320b29b38d0fa89ed8634632e7a6b9b34964",
                      6488, 6581, 6520),
    "inbox": _Layout(6613, "d83b8faf535d2c80514d081c92f1fdf418fd92c27c9305bbecdb3d27c3bceae9",
                     6489, 6582, 6521),
})


class Refused(ValueError):
    """Fixed diagnostic codes. Never enumerate local inputs in an error."""


def _need(condition, reason):
    if not condition:
        raise Refused(reason)


def _sha(data):
    return sha256(data).hexdigest()


def _pin(value):
    return type(value) is str and bool(re.fullmatch(r"[a-f0-9]{64}", value))


def _text(value):
    return type(value) is str and 0 < len(value) <= 256 and value.isascii() and value.isprintable()


@dataclass(frozen=True, repr=False)
class Authority:
    """Supply these approvals through a trusted channel independent of the files."""
    epoch: str
    kernel: tuple[str, str]
    source_sha256: str
    release_sha256: str | None = None


@dataclass(frozen=True, repr=False)
class _Profile:
    tag: str
    board: str
    table_bytes: int
    makefile_sha256: str

    Authority = Authority

    @property
    def ROLE_COUNT(self):
        return _LAYOUTS[self.tag].count

    @property
    def ROLE_DIGEST(self):
        return _LAYOUTS[self.tag].digest

    def prepare(self, approval, authority, inputs, read_local):
        return prepare(approval, authority, inputs, read_local, profile=self)

    def verify_release(self, approval, release, authority, *, outputs):
        return verify_release(approval, release, authority, profile=self, outputs=outputs)


def _profile(profile):
    _need(type(profile) is _Profile and type(profile.tag) is str and profile.tag in _LAYOUTS,
          "unknown-profile")
    _need(_text(profile.board) and type(profile.table_bytes) is int
          and 0 < profile.table_bytes <= _MAX_FILE and _pin(profile.makefile_sha256), "profile-input")
    return _LAYOUTS[profile.tag]


def recipe(tag, *, board, table_bytes, makefile_sha256):
    """Bind the public layout to the owner's independently verified local contract."""
    profile = _Profile(tag, board, table_bytes, makefile_sha256)
    _profile(profile)
    return profile


def _unique(items):
    result = {}
    for key, value in items:
        _need(key not in result, "duplicate-key")
        result[key] = value
    return result


def _bad_constant(_):
    raise Refused("manifest-json")


def _manifest(raw, authority, profile, *, release=False):
    _need(type(authority) is Authority and _pin(authority.source_sha256) and _pin(authority.epoch)
          and type(authority.kernel) is tuple and len(authority.kernel) == 2
          and all(_text(s) for s in authority.kernel), "authority")
    pin = authority.release_sha256 if release else authority.source_sha256
    _need(type(raw) is bytes and 0 < len(raw) <= (8192 if release else 2 << 20), "manifest-size")
    _need(_pin(pin) and _sha(raw) == pin, "approval-mismatch")
    try:
        record = json.loads(raw.decode("utf-8"), object_pairs_hook=_unique, parse_constant=_bad_constant)
    except Refused:
        raise
    except (ValueError, RecursionError):
        raise Refused("manifest-json") from None
    fields = {"schema", "board", "epoch", "kernel", "files"}
    if release:
        fields.add("source")
    _need(type(record) is dict and record.keys() == fields, "manifest-fields")
    _need(record["schema"] == ("a22x-release-v1" if release else "a22x-source-v1")
          and record["board"] == profile.board and record["epoch"] == authority.epoch
          and record["kernel"] == list(authority.kernel), "profile-mismatch")
    if release:
        _need(record["source"] == authority.source_sha256, "release-source")
    files = record["files"]
    _need(type(files) is dict and files, "file-map")
    total = 0
    for item in files.values():
        _need(type(item) is list and len(item) == 2 and type(item[0]) is int
              and 0 < item[0] <= _MAX_FILE and _pin(item[1]), "file-pin")
        total += item[0]
    _need(total <= _MAX_TOTAL, "combined-size")
    return files


def _source(raw, authority, profile, layout):
    files = _manifest(raw, authority, profile)
    _need(len(files) == layout.count and _TABLE in files
          and all(_ROLE.fullmatch(name) and "sms_test_private" not in name.lower()
                  for name in files), "role-shape")
    names = sorted(files)
    _need(_sha(("\n".join(names) + "\n").encode("ascii")) == layout.digest, "role-set")
    _need(files[_TABLE][0] == profile.table_bytes, "table-size")
    return names, files


def _inputs(inputs, profile):
    _need(type(inputs) in (dict, MappingProxyType)
          and set(inputs) == {"Makefile", *_ADAPTERS}, "kit-roles")
    data = {}
    for name, pin in {"Makefile": profile.makefile_sha256, **_ADAPTERS}.items():
        value = inputs[name]
        _need(type(value) is bytes and 0 < len(value) <= _MAX_FILE
              and _sha(value) == pin, "kit-changed")
        _need(b"sms_test_private.inc" not in value, "sms-contract")
        data[name] = value
    return {"Makefile": data["Makefile"] + b"\n" + data["local-table.mk"],
            "service_table.S": data["service_table.S"]}


def _clean(unit):
    _need(unit.splitlines().count(b"#define SMS_TEST_ARMED 0") == 1
          and unit.count(b"SMS_TEST_ARMED") == 1
          and all(name not in unit for name in
                  (b"sms_data", b"sms_tpdu", b"sms_test_private", b"&send,")), "sms-contract")


def _interfaces(data, names, layout, profile):
    header = data[names[layout.header]]
    preload = data[names[layout.preload]]
    actual = _sha(data[_TABLE]).encode("ascii")
    size = re.findall(rb"^#define SB_TEMPLATE_BYTES ([0-9]{1,9})U$", header, re.M)
    pins = re.findall(rb'^#define SB_TEMPLATE_SHA256 "([a-f0-9]{64})"$', header, re.M)
    array = re.findall(rb"^ static const u8 expected_sha\[32\]=\{([0-9a-fx,]+)\};$", preload, re.M)
    declarations = re.findall(rb"^[ \t]*#[ \t]*(?:define|undef)[ \t]+SB_TEMPLATE_(BYTES|SHA256)\b",
                              header, re.M)
    _need(sorted(declarations) == [b"BYTES", b"SHA256"]
          and size == [str(profile.table_bytes).encode("ascii")] and pins == [actual], "table-contract")
    _need(len(array) == 1 and array[0].split(b",") ==
          [b"0x" + actual[i:i+2] for i in range(0, 64, 2)], "preload-contract")
    _clean(data[names[layout.messaging]])


def _assemble(raw, authority, inputs, read_local, profile, layout):
    names, files = _source(raw, authority, profile, layout)
    data = _inputs(inputs, profile)
    _need(callable(read_local), "reader")
    for name in names:
        size, pin = files[name]
        try:
            value = read_local(name, size)
        except Exception:
            raise Refused("local-unavailable") from None
        _need(type(value) is bytes and len(value) == size and _sha(value) == pin, "local-changed")
        if name.endswith((".h", ".c", ".inc")):
            _need(b"sms_test_private.inc" not in value, "sms-contract")
        data[name] = value
    _interfaces(data, names, layout, profile)
    return MappingProxyType(data)


def prepare(approval, authority, inputs, read_local, *, profile):
    """Return one immutable input map. Consume it once in an empty private tree."""
    return _assemble(approval, authority, inputs, read_local, profile, _profile(profile))


def verify_release(approval, release, authority, *, profile, outputs):
    """Verify metadata binding only. This grants no permission to load an output."""
    _source(approval, authority, profile, _profile(profile))
    _need(type(outputs) is tuple and outputs
          and all(type(n) is str and _OUTPUT.fullmatch(n) for n in outputs)
          and len(set(outputs)) == len(outputs), "release-roles")
    files = _manifest(release, authority, profile, release=True)
    _need(set(files) == set(outputs), "release-roles")
    return MappingProxyType({k: tuple(v) for k, v in files.items()})


def remove_sms_fixture(source, patch, *, source_sha256, patch_sha256, output_sha256):
    """Apply four approved local edits, verify reversibility and the exact output.

    The caller supplies three independent pins. The patch and both versions of
    the unit stay local. The build manifest must already approve the clean unit.
    """
    for data, pin in ((source, source_sha256), (patch, patch_sha256)):
        _need(type(data) is bytes and 0 < len(data) <= _MAX_FILE and _pin(pin)
              and _sha(data) == pin, "patch-input")
    _need(_pin(output_sha256), "patch-output")
    groups = re.split(rb"^@@ [^\n]+\n", patch, flags=re.M)[1:]
    _need(len(groups) == 4, "patch-layout")
    clean = source
    edits = []
    for group in groups:
        lines = group.splitlines(keepends=True)
        old = b"".join(line[1:] for line in lines if line.startswith(b"-"))
        new = b"".join(line[1:] for line in lines if line.startswith(b"+"))
        _need(old and new and old != new and clean.count(old) == 1, "patch-context")
        extra = old.count(b"\n") - new.count(b"\n")
        _need(extra >= 0, "patch-size")
        new += b"\n" * extra
        start = clean.index(old)
        edits.append((start, old, new))
        clean = clean[:start] + new + clean[start + len(old):]
    _need(clean.count(b"\n") == source.count(b"\n") and _sha(clean) == output_sha256, "patch-output")
    _clean(clean)
    check = clean
    for start, old, new in reversed(edits):
        _need(check[start:start + len(new)] == new, "patch-undo")
        check = check[:start] + old + check[start + len(new):]
    _need(check == source, "patch-undo")
    return clean
