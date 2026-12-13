"""Optional single-owner inbox event reader. Keep the existing SMS spool."""
import errno
import hashlib
import math
import os
from pathlib import Path
import select
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import sms_store as store

EVENT = store.QUEUE.with_name('inbox_events_v1')
WATCHDOG = 2.0
PROBE_ABSENT = 30.0
LIMIT = 16
MAX_BYTES = LIMIT * (10 + 1 + 522 + 1)
READABLE = select.POLLIN | select.POLLRDNORM
INVALID = select.POLLERR | select.POLLHUP | select.POLLNVAL


class Watch:
    def __init__(self, path):
        self.fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | store.FLAGS)
        try:
            self.poller = select.poll()
            self.poller.register(self.fd, READABLE)
            self.take()  # A fresh reader must have an initial marker.
        except BaseException:
            self.close()
            raise

    def close(self):
        os.close(self.fd)

    def take(self):
        if os.read(self.fd, 64) != b'v1\n':
            raise OSError(errno.EPROTO, 'invalid event version')

    def wait(self, delay):
        ready = self.poller.poll(math.ceil(1000 * delay))
        if not ready:
            return  # Periodic full scan, including the quiet watchdog.
        fd, flags = ready[0]
        if fd != self.fd or flags & INVALID or not flags & READABLE:
            raise OSError(errno.ENODEV, 'event source unavailable')
        self.take()


def snapshot(fd):
    # Finish the bounded snapshot before a single write can change its contents.
    raw = bytearray()
    while True:
        chunk = os.read(fd, MAX_BYTES + 1 - len(raw))
        if not chunk:
            break
        raw.extend(chunk)
        if len(raw) > MAX_BYTES:
            raise OSError(errno.EOVERFLOW, 'oversize inbox')
    if not raw:
        return {}, False
    if raw[-1] != 10 or raw.count(10) > LIMIT:
        raise OSError(errno.EPROTO, 'partial inbox')
    rows = {}
    seen = set()
    for line in bytes(raw).splitlines(keepends=True):
        fields = store.ROW.fullmatch(line)
        if not fields:
            continue
        token, frame = fields.groups()
        if len(token) > 10 or int(token) > 0xffffffff or token != str(int(token)).encode():
            continue
        if token in seen:
            raise OSError(errno.EPROTO, 'ambiguous token')
        seen.add(token)
        if len(frame) == 12 + 2 * int(frame[10:12], 16):
            rows[token] = frame
    return rows, True


def submit(fd, token):
    # A queue token is valid only on the same live endpoint as this snapshot.
    data = token + b'\n'
    return os.write(fd, data) == len(data)


class Reader:
    def __init__(self, base, queue, events, *, clock=time.monotonic, sleep=time.sleep):
        self.base, self.queue, self.events = base, queue, events
        self.clock, self.sleep = clock, sleep
        self.watch = None
        self.busy = self.recover = False
        self.deadline = self.reopen = 0.0
        self.retry = {}

    def close(self):
        watch, self.watch = self.watch, None
        if watch is not None:
            try:
                watch.close()
            except OSError:
                pass

    def attach(self):
        try:
            self.watch = Watch(self.events)
        except OSError as exc:
            # Never enter legacy mode over a known competing consumer.
            self.busy |= exc.errno == errno.EBUSY
            gap = store.INTERVAL if self.busy or exc.errno != errno.ENOENT else PROBE_ABSENT
            self.reopen = self.clock() + gap
        else:
            self.busy = False

    def scan(self):
        fd = os.open(self.queue, os.O_RDWR | store.FLAGS)
        try:
            rows, active = snapshot(fd)
            self.retry = {q: entry for q, entry in self.retry.items() if q in rows}
            for token, frame in rows.items():
                key = hashlib.sha256(frame).digest()
                last, due = self.retry.get(token, (None, 0))
                if key == last and self.clock() < due:
                    continue
                try:
                    saved = store.persist(self.base, frame)
                except OSError:
                    saved = False
                if saved:
                    try:
                        sent = submit(fd, token)
                    except OSError as exc:
                        self.retry[token] = key, self.clock() + store.INTERVAL
                        # Only a lost endpoint invalidates other tokens in this pass.
                        if exc.errno in (errno.ENODEV, errno.EBADF, errno.EPIPE, errno.EIO):
                            raise
                        continue
                    if sent:
                        self.retry.pop(token, None)
                        try:
                            store.status(self.base / 'status', 'stored at')
                        except OSError:
                            pass  # A status failure cannot undo a completed write.
                        continue
                self.retry[token] = key, self.clock() + store.INTERVAL
            return active
        finally:
            os.close(fd)

    def step(self):
        delay = max(0.0, self.deadline - self.clock())
        if self.watch is None or self.recover:
            if delay:
                self.sleep(delay)
            self.recover = False
            delay = 0.0
        if self.watch is not None:
            try:
                self.watch.wait(delay)
            except OSError:
                self.close()
                # Recheck ownership before touching a potentially replaced queue.
                self.reopen = 0.0
                self.recover = True
        if self.watch is None and self.clock() >= self.reopen:
            self.attach()
        if self.busy:
            self.deadline = self.clock() + store.INTERVAL
            return
        try:
            active = self.scan()
        except OSError:
            self.deadline = self.clock() + store.INTERVAL
            return
        gap = WATCHDOG if self.watch is not None and not (self.recover or active) else store.INTERVAL
        self.deadline = self.clock() + gap
        if self.retry:
            self.deadline = min(self.deadline, min(due for key, due in self.retry.values()))


def serve(base, queue, events):
    with store.owner(base):
        reader = Reader(base, queue, events)
        try:
            while True:
                reader.step()
        finally:
            reader.close()


if __name__ == '__main__':
    try:
        serve(store.BASE, store.QUEUE, EVENT)
    except OSError:
        raise SystemExit(1) from None
