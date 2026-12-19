# SPDX-License-Identifier: GPL-2.0-or-later
"""Read the full n084 generation twice before exec. No slot or identity reads."""
import os
import re
import stat

_STATE = '/sys/kernel/debug/a22x_sms/state'
_MAX = (1 << 64) - 1
_RECORD = re.compile(rb'([a-z][a-z0-9_]{0,62})=(0|[1-9][0-9]{0,19}|-[1-9][0-9]{0,9}|0x[0-9a-f]{1,8})')


def _need(condition):
    if not condition:
        raise ValueError('mm-generation')


def _healthy(raw):
    # Same numeric grammar and two independent generation fields as healthy_run in Rust.
    _need(type(raw) is bytes and 0 < len(raw) <= 8192 and raw.endswith(b'\n'))
    fields = {}
    for item in raw[:-1].replace(b'\n', b' ').split(b' '):
        record = _RECORD.fullmatch(item)
        _need(record is not None)
        key, value = record.groups()
        _need(key not in fields and -(1 << 31) <= int(value, 0) <= _MAX)
        fields[key] = value
    _need(all(fields.get(key) == b'0' for key in (b'blocked', b'stop', b'finished', b'error')))
    _need(fields.get(b'd17d_v') == fields.get(b'd17q_v') == b'1')
    full = fields.get(b'd17d_run', b'')
    _need(full.isdigit() and full == fields.get(b'd17e_run'))
    generation = int(full)
    first = (generation // 1_000_000) & 0xffffffff
    _need(0 < generation < _MAX and first and fields.get(b't_first') == str(first).encode('ascii'))
    return generation


def _identity(st):
    _need(st.st_uid == st.st_gid == 0 and stat.S_ISREG(st.st_mode)
          and stat.S_IMODE(st.st_mode) == 0o400 and st.st_nlink == 1)
    return st.st_dev, st.st_ino


def _read(identity):
    _need(_identity(os.lstat(_STATE)) == identity)
    fd = os.open(_STATE, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        _need(_identity(os.fstat(fd)) == identity)
        raw = os.read(fd, 8193)
        _need(not os.read(fd, 1) and _identity(os.fstat(fd)) == identity)
    finally:
        os.close(fd)
    _need(_identity(os.lstat(_STATE)) == identity)
    return _healthy(raw)


def mm_run_pair() -> tuple[int, int]:
    try:
        _need(os.geteuid() == os.getuid() == 0 and os.path.realpath(_STATE) == _STATE)
        identity = _identity(os.lstat(_STATE))
        first = _read(identity)
        second = _read(identity)
        _need(first == second and os.path.realpath(_STATE) == _STATE)
        return first, second
    except (OSError, ValueError):
        raise ValueError('mm-generation') from None
