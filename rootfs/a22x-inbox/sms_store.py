"""One primary-SIM queue reader. Keep the existing file format and polling interval."""
from contextlib import contextmanager
import fcntl
import hashlib
import os
from pathlib import Path
import re
import stat
import time

QUEUE = Path('/sys/kernel/debug/a22x_sms/inbox')
BASE = Path('/var/lib/a22x-sms')
INTERVAL = 0.5
FLAGS = os.O_CLOEXEC | os.O_NOFOLLOW
ROW = re.compile(rb'[ \t]*([0-9]+)[ \t]+([a-fA-F0-9]{14,522})[ \t]*\n')
HEX = re.compile(rb'[a-fA-F0-9]+')


def exists(path):
    try:
        path.lstat()
        return True
    except FileNotFoundError:
        return False


def sync(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | FLAGS)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


@contextmanager
def regular(path, flags):
    fd = os.open(path, flags | FLAGS | os.O_NONBLOCK, 0o600)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise OSError('private regular file required')
        yield fd
    finally:
        os.close(fd)


def write_file(path, data, durable=False):
    with regular(path, os.O_WRONLY | os.O_CREAT) as fd:
        os.ftruncate(fd, 0)
        if os.write(fd, data) != len(data):
            raise OSError('short write')
        if durable:
            os.fsync(fd)


def status(path, phase):
    stamp = time.clock_gettime(time.CLOCK_BOOTTIME)
    write_file(path, f'{phase} {stamp:.2f}\n'.encode('ascii'))


@contextmanager
def owner(base):
    base.mkdir(mode=0o700, exist_ok=True)
    fd = os.open(base, os.O_RDONLY | os.O_DIRECTORY | FLAGS)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        for part in ('inbox', 'read', 'status'):
            if (base / part).is_symlink():
                raise OSError('aliased spool path')
        (base / 'inbox').mkdir(mode=0o700, exist_ok=True)
        sync(base)
        sync(base.parent)
        status(base / 'status', 'started')
        yield
    finally:
        os.close(fd)


def stable(frame):
    # The original index excludes only bytes 3..5 of the case-sensitive hex text.
    return frame[:4] + frame[10:]


def persist(base, frame):
    key = stable(frame)
    name = hashlib.sha256(key).hexdigest()[:32] + '.hex'
    inbox, archive = base / 'inbox', base / 'read'
    dest, other, tmp = inbox / name, archive / name, inbox / (name + '.tmp')
    if any(p.is_symlink() for p in (dest, other, tmp, inbox, archive)):
        return False
    if not exists(dest):
        if exists(other):
            dest = other
        else:
            write_file(tmp, frame + b'\n', durable=True)
            os.replace(tmp, dest)
    elif exists(other):
        return False
    with regular(dest, os.O_RDONLY) as fd:
        os.fsync(fd)
        sync(inbox)
        if exists(archive):
            sync(archive)
            sync(base)
    # Re-open after syncing to recheck the selected path across an archive move.
    with regular(dest, os.O_RDONLY) as fd:
        stored = os.read(fd, len(frame) + 2)
    return (len(stored) == len(frame) + 1 and stored.endswith(b'\n')
            and HEX.fullmatch(stored[:-1]) is not None and stable(stored[:-1]) == key)


def drain(base, queue, confirm):
    try:
        with queue.open('rb') as lines:
            for row in lines:
                fields = ROW.fullmatch(row)
                if fields is None:
                    continue
                token, frame = fields.groups()
                if len(frame) != 12 + 2 * int(frame[10:12], 16):
                    continue
                try:
                    if persist(base, frame) and confirm(token):
                        status(base / 'status', 'stored at')
                except OSError:
                    continue
    except OSError:
        # The endpoint can appear after startup or disappear between reads.
        return


def serve(base, queue, confirm, wait=time.sleep):
    with owner(base):
        while True:
            wait(INTERVAL)
            drain(base, queue, confirm)


def submit(token):
    payload = token + b'\n'
    fd = os.open(QUEUE, os.O_WRONLY | FLAGS)
    try:
        return os.write(fd, payload) == len(payload)
    finally:
        os.close(fd)


if __name__ == '__main__':
    try:
        serve(BASE, QUEUE, submit)
    except OSError:
        raise SystemExit(1) from None
