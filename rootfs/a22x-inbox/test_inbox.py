"""Generated envelopes, temporary storage and local pipe notifications only."""
from contextlib import contextmanager, ExitStack
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import select
import stat
import sys
import tempfile
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import sms_events as mod

engine = mod.store
CHECKED = []
real_open, real_read, real_write, real_poll = os.open, os.read, os.write, select.poll


def guard(root, event, args):
    if event == 'open' and type(args[0]) in (str, bytes):
        path = Path(os.path.abspath(os.fsdecode(args[0])))
        require(path.is_relative_to(root), 'file outside synthetic workspace')
    if event.startswith(('subprocess.', 'socket.')) or event in (
            'os.system', 'os.exec', 'os.chmod', 'os.chown', 'os.fork', 'os.posix_spawn'):
        raise AssertionError('unexpected side effect')


def require(condition, label):
    if not condition:
        raise AssertionError(label)

def check(label, condition):
    require(condition, label)
    require(label not in CHECKED, 'duplicate case label')
    CHECKED.append(label)

def sha(data):
    return hashlib.sha256(data).hexdigest()

def frame(label):
    # The collector stores envelopes. The generated body carries no subscriber identity.
    body = bytes([0]) + label.encode('utf-16-be')
    return (bytes([2, 1, 0, 0, 0, len(body)]) + body).hex()


H, K, L = (frame(label) for label in ('A', 'B', 'C'))


def retry(h):
    return h[:4] + '12abcc' + h[10:]

def name(h):
    return sha((h[:4] + h[10:]).encode())[:32] + '.hex'

def folders(root):
    store = root / 'private/store'
    return store / 'inbox', store / 'read'

def records(path):
    return {f.name: f.read_text() for f in path.glob('*.hex')}

def rows(*pairs):
    return ''.join(f'{token} {frame}\n' for token, frame in pairs).encode('ascii')


def run(root, rows, *, fault='', blocked=False):
    root.mkdir(exist_ok=True)
    inbox, archive = folders(root)
    base = inbox.parent
    base.parent.mkdir(exist_ok=True)
    queue = root / 'queue'
    if rows is not None:
        queue.write_text(''.join(f'{q} {h}\n' for q, h in rows))
    before = queue.read_bytes() if queue.exists() else None
    fired, observed = [], []
    def fail(name):
        if name == fault:
            fired.append(name)
            raise OSError('synthetic fault')
    def boundary(token):
        observed.append(token)
        return False
    old_sync, old_fsync, old_replace, old_read, old_digest = engine.sync, os.fsync, os.replace, os.read, hashlib.sha256
    def sync(path):
        fail({base: 'startup', base.parent: 'parent', inbox: 'directory', archive: 'archive'}[path])
        old_sync(path)
    def fsync(fd):
        st = os.fstat(fd)
        if stat.S_ISREG(st.st_mode):
            kind = 'temporary' if any(p.stat().st_ino == st.st_ino for p in inbox.glob('*.tmp')) else 'file'
            fail(kind)
        old_fsync(fd)
    def replace(src, dst):
        fail('rename')
        old_replace(src, dst)
        if fault == 'mismatch':
            fired.append(fault)
            dst.write_text('invalid\n')
        if fault == 'moved':
            fired.append(fault)
            dst.rename(archive / dst.name)
    def read(fd, n):
        if fault == 'read' and any(p.stat().st_ino == os.fstat(fd).st_ino for p in inbox.glob('*.hex')):
            fail('read')
        return old_read(fd, n)
    def sha256(data):
        fail('hash')
        return old_digest(data)
    failed = False
    with patch.object(engine, 'sync', sync), patch.object(os, 'fsync', fsync), patch.object(os, 'read', read), \
            patch.object(os, 'replace', replace), patch.object(hashlib, 'sha256', sha256):
        try:
            with engine.owner(base):
                reader = mod.Reader(base, queue, root / 'unsupported')
                try:
                    with patch.object(mod, 'submit', lambda fd, token: boundary(token)):
                        reader.step()
                finally:
                    reader.close()
        except OSError:
            failed = True
    require(failed == blocked, 'startup guard mismatch')
    require(bool(fired) == bool(fault), 'missed injected fault')
    require((queue.read_bytes() if queue.exists() else None) == before, 'queue modified')
    return len(observed)

def storage(root):
    h, other = frame('A'), frame('B')
    same = retry(h)
    box = root / 'consumer'
    i, r = folders(box)
    check('queue absent is idle', run(box, None) == 0 and i.is_dir() and not records(i))
    check('empty queue is idle', run(box, []) == 0 and not records(i))
    check('one stored frame, original digest and newline',
          run(box, [(1, h)]) == 1 and records(i) == {name(h): h + '\n'})
    original = (i / name(h)).stat()
    check('delivery id changes and repeats do not replace original',
          run(box, [(2, h), (3, same)]) == 2 and records(i) == {name(h): h + '\n'} and
          (i / name(h)).stat().st_ino == original.st_ino)
    check('different body has a different spool file',
          run(box, [(4, other)]) == 1 and len(records(i)) == 2)
    fd = os.open(i.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        (i.parent / 'status').write_text('owned by the first process')
        status = (i.parent / 'status').read_bytes()
        check('second cooperating owner rejected before status or data writes',
              run(box, [(5, frame('X'))], blocked=True) == 0 and
              status == (i.parent / 'status').read_bytes() and len(records(i)) == 2)
    finally:
        os.close(fd)
    r.mkdir()
    (i / name(h)).rename(r / name(h))
    check('archive retry stays archived', run(box, [(5, same)]) == 1 and
          name(h) not in records(i) and records(r) == {name(h): h + '\n'})
    check('archive sync fault prevents boundary', run(box, [(6, same)], fault='archive') == 0)
    (i / name(h)).write_text(h + '\n')
    check('two existing copies are ambiguous', run(box, [(7, same)]) == 0)
    (i / name(h)).unlink()
    (r / name(h)).write_text(other + '\n')
    check('different content under archive key is preserved and held',
          run(box, [(8, h)]) == 0 and name(h) not in records(i) and
          records(r) == {name(h): other + '\n'})
    for f in ('startup', 'parent', 'temporary', 'file', 'directory', 'rename', 'mismatch', 'read', 'hash', 'moved'):
        box = root / ('fault-' + f)
        i, r = folders(box)
        if f == 'moved':
            r.mkdir(parents=True)
        count = run(box, [(1, h)], fault=f, blocked=f in ('startup', 'parent'))
        check(f + ' failure holds the row', count == 0)
        if f in ('temporary', 'rename'):
            check(f + ' failure is invisible to the desktop',
                  not records(i) and len(list(i.glob('*.tmp'))) == 1)
        if f in ('directory', 'file'):
            check(f + ' failure on existing copy still held',
                  run(box, [(2, h)], fault=f) == 0 and records(i) == {name(h): h + '\n'})
        if f == 'mismatch':
            check('wrong read-back held again', run(box, [(2, h)]) == 0 and
                  records(i) == {name(h): 'invalid\n'})
        else:
            check(f + ' retry leaves one intact copy',
                  run(box, [(2, h)]) == 1 and len(records(i)) + len(records(r)) == 1 and
                  (records(i) or records(r)) == {name(h): h + '\n'})
    box = root / 'damage'
    i, r = folders(box)
    run(box, [])
    for label, blob in (('missing newline', h.encode()), ('trailing line', h.encode() + b'\n\n'),
                        ('NUL instead of LF', h.encode() + b'\0'),
                        ('new delivery id with malformed digits', (h[:4] + 'zzzzzz' + h[10:] + '\n').encode())):
        (i / name(h)).write_bytes(blob)
        check(label + ' held without overwrite', run(box, [(1, h)]) == 0 and (i / name(h)).read_bytes() == blob)
    (i / name(h)).unlink()
    fake = box / 'synthetic-only'
    fake.write_text(h + '\n')
    for target, label, blocked in ((i / name(h), 'record', False), (i / (name(h) + '.tmp'), 'temporary', False),
                                   (r, 'archive', True)):
        target.symlink_to(fake)
        check(label + ' alias held', run(box, [(1, h)], blocked=blocked) == 0 and fake.read_text() == h + '\n')
        target.unlink()
    box = root / 'bad'
    i, r = folders(box)
    bad = [('', ''), ('invalid', h), ('-1', h), ('1', ''), ('2', h + ' ' + h),
           ('3', 'z' + h[1:]), ('4', '01'), ('5', h[:-1]), ('6', h[:-2]), ('7', h + '00'),
           ('8', h[:10] + '00' + h[12:]), ('9', '00' * 262)]
    check('twelve malformed envelopes are held', run(box, bad) == 0 and not records(i))
    check('valid row after malformed inputs survives', run(box, bad + [(10, h)]) == 1 and
          records(i) == {name(h): h + '\n'})
    (i / name(h)).write_text('')
    check('zero-length existing copy is held', run(box, [(11, h)]) == 0 and
          records(i) == {name(h): ''})

class TimedPoll:
    """A real nonblocking pipe probe with deterministic timeout progression."""
    def __init__(self, lab):
        self.lab = lab
        self.raw = real_poll()

    def register(self, fd, mask):
        self.fd = fd
        self.raw.register(fd, mask)

    def poll(self, ms):
        lab = self.lab
        lab.waits.append(ms)
        if lab.force:
            flags, lab.force = lab.force, 0
            return [(self.fd, flags)]
        ready = self.raw.poll(0)
        if not ready:
            lab.advance(ms / 1000)
        return ready


class Lab:
    def __init__(self, root, name):
        self.root = root / name
        self.root.mkdir()
        self.base = self.root / 'spool'
        self.queue = self.root / 'inbox'
        self.events = self.root / 'marker'
        self.queue.write_bytes(b'')
        self.reader = mod.Reader(self.base, self.queue, self.events, clock=lambda:self.now, sleep=self.advance)
        self.now, self.force = 0.0, 0
        self.channel = None
        self.event_fd = self.queue_fd = None
        self.markers, self.open_errors, self.log, self.waits, self.actions = [], [], [], [], []
        self.after_marker = self.after_row = self.before_return = self.queue_read = None
        self.deferrals = []

    def advance(self, seconds):
        self.now += seconds

    def close_pipe(self):
        if self.channel:
            for fd in self.channel:
                if fd is not None:
                    os.close(fd)
            self.channel = None

    def put(self, raw):
        p = self.root / 'staging'
        p.write_bytes(raw)
        p.replace(self.queue)

    def marker(self, data=b'v1\n'):
        real_write(self.channel[1], data)

    def open(self, path, flags, *args, **kwargs):
        if path == self.events:
            self.log.append('open event')
            require(flags == os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC | os.O_NOFOLLOW, 'bad event flags')
            if self.open_errors:
                exc = self.open_errors.pop(0)
                if exc:
                    raise OSError(exc, 'synthetic event failure')
            self.close_pipe()
            self.channel = list(os.pipe2(os.O_NONBLOCK | os.O_CLOEXEC))
            self.event_fd = os.dup(self.channel[0])
            self.marker(self.markers.pop(0) if self.markers else b'v1\n')
            return self.event_fd
        fd = real_open(path, flags, *args, **kwargs)
        if path == self.queue:
            require(flags & os.O_ACCMODE == os.O_RDWR, 'queue has to be opened exactly once in read/write mode')
            self.queue_fd = fd
            self.log.append('open queue')
        return fd

    def read(self, fd, count):
        # A closed integer descriptor may already have been re-used.
        if self.channel and os.fstat(fd).st_ino == os.fstat(self.channel[0]).st_ino:
            data = real_read(fd, count)
            self.log.append('take marker')
            if self.after_marker:
                f, self.after_marker = self.after_marker, None
                f()
            return data
        if self.queue_read and fd == self.queue_fd:
            return self.queue_read(fd, count)
        return real_read(fd, count)

    def boundary(self, fd, token):
        require(fd == self.queue_fd, 'wrong endpoint at decision')
        self.actions.append((self.now, int(token)))
        if self.after_row:
            f, self.after_row = self.after_row, None
            f(fd, token)
        if self.before_return:
            self.before_return(fd, token)
        return False

    def step(self):
        self.reader.step()

    @property
    def attempts(self):
        return [q for stamp, q in self.actions]


@contextmanager
def laboratory(root, name):
    lab = Lab(root, name)
    try:
        with ExitStack() as stack:
            stack.enter_context(mod.store.owner(lab.base))
            for obj, attr, repl in ((os,'open',lab.open), (os,'read',lab.read),
                                    (select,'poll',lambda:TimedPoll(lab)), (mod,'submit',lab.boundary)):
                stack.enter_context(patch.object(obj, attr, repl))
            yield lab
    finally:
        lab.reader.close()
        lab.close_pipe()


def scheduling(root):
    with laboratory(root, 'startup') as a:
        a.put(rows((0, H), (4294967295, K)))
        a.step()
        check('startup marker precedes immediate complete scan',
              a.log == ['open event', 'take marker', 'open queue'] and a.actions == [(0, 0), (0, 4294967295)])
        check('nonempty snapshot arms half-second check', a.reader.deadline == 0.5)
        a.put(b'')
        a.step()
        check('quiet watchdog starts only after empty pass', a.now == 0.5 and a.reader.deadline == 2.5)
        a.put(rows((3,L)))
        a.step()
        check('unmarked data reconciled by 2 s watchdog', a.now == 2.5 and a.attempts == [0,4294967295,3])
    with laboratory(root, 'coalesced') as a:
        a.step()
        a.put(rows(*[(i, H) for i in range(16)]))
        a.marker()
        a.step()
        check('one coalesced marker covers 16 rows', a.now == 0 and a.attempts == list(range(16)))
        check('16 identical deliveries leave one stored file', records(a.base / 'inbox') == {name(H): H + '\n'})
        a.marker()
        a.step()
        check('immediate repeated marker produces no extra attempt', a.now == 0 and len(a.actions) == 16)
        a.advance(0.1)
        a.put(rows((0,H),(16,K)))
        a.marker()
        a.step()
        check('new row does not accelerate a retained retry', a.actions[-1] == (0.1,16) and len(a.actions) == 17)
        a.step()
        check('first retained retry respects absolute deadline', a.actions[-1] == (0.5,0))
        a.step()
        check('second retained retry respects independent deadline', abs(a.now - 0.6)<0.0011 and a.attempts[-1] == 16)
    with laboratory(root, 'marker-race') as a:
        a.after_marker = a.marker
        a.put(rows((70,H)))
        a.step()
        a.put(rows((70,H),(71,L)))
        a.step()
        check('arrival during marker consumption remains readable', a.actions == [(0,70),(0,71)])
    with laboratory(root, 'queue-race') as a:
        def arrive(fd, token):
            a.put(rows((100, H),(101, K)))
            a.marker()
        a.after_row = arrive
        a.put(rows((100,H)))
        a.step()
        a.step()
        check('arrival during persistence survives next poll', a.actions == [(0,100),(0,101)])
    with laboratory(root, 'stubborn') as a:
        a.put(rows((4,H)))
        for j in range(101):
            if j:
                a.advance(0.01)
                a.marker()
            a.step()
        check('101 coalescing opportunities do not amplify confirmations',
              2 <= len(a.actions) <= 3 and all(y[0]-x[0] >= 0.5 for x,y in zip(a.actions, a.actions[1:])))


def degradation(root):
    with laboratory(root, 'absent') as a:
        a.open_errors.append(errno.ENOENT)
        a.put(rows((1,H)))
        a.step()
        check('unsupported opens the existing queue immediately', a.actions == [(0,1)] and a.reader.watch is None)
        a.put(b'')
        for _ in range(59):
            a.step()
        check('unsupported scans at 2 Hz without re-opening the marker each time',
              a.now == 29.5 and a.log.count('open queue') == 60 and a.log.count('open event') == 1)
        a.step()
        check('late support restored after 30 s', a.now == 30 and a.reader.watch is not None)
    for fault in (errno.ENODEV, errno.EIO, errno.EINVAL, errno.EAGAIN, errno.EPERM):
        tag = errno.errorcode[fault]
        with laboratory(root, 'open-' + tag) as a:
            a.open_errors.append(fault)
            a.step()
            a.put(rows((2,H)))
            a.step()
            check('recover event open ' + tag, a.actions == [(0.5,2)] and a.reader.watch is not None)
    for label, raw in (('empty', b''), ('old', b'v0\n'), ('short', b'v1'), ('long', b'v1\nx')):
        with laboratory(root, 'initial-' + label) as a:
            a.markers.append(raw)
            a.put(rows((3,H)))
            a.step()
            check('unsupported initial marker ' + label, a.reader.watch is None and a.actions == [(0,3)])
            a.put(b'')
            a.step()
            check('recover after initial marker ' + label, a.now == 0.5 and a.reader.watch is not None)
    with laboratory(root, 'busy') as a:
        a.open_errors.extend((errno.EBUSY, errno.ENOENT, errno.EBUSY))
        a.put(rows((4,H)))
        for _ in range(3):
            a.step()
        check('busy owner blocks scans across a transient disappearance',
              not a.actions and 'open queue' not in a.log and a.reader.busy)
        a.step()
        check('busy owner recovered only after successful handshake', a.actions == [(1.5,4)] and not a.reader.busy)
        blocked = False
        try:
            mod.serve(a.base,a.queue,a.events)
        except BlockingIOError:
            blocked = True
        check('directory owner blocks second event acquisition', blocked and a.log.count('open event') == 4)
    for tag, mask in (('hup', select.POLLHUP), ('error', select.POLLERR), ('invalid', select.POLLNVAL),
                      ('mixed', select.POLLHUP | select.POLLIN), ('unknown', select.POLLPRI),
                      ('eagain', select.POLLIN)):
        with laboratory(root, 'poll-' + tag) as a:
            a.step()
            a.force = mask
            a.put(rows((5,K)))
            a.step()
            check('poll failure reconciles through a fresh handle ' + tag,
                  a.log.count('open event') == 2 and a.actions == [(0,5)])
            a.put(b'')
            a.force = mask
            a.step()
            check('repeated fault rate limited ' + tag, a.now == 0.5 and a.reader.recover)
    with laboratory(root, 'real-hup') as a:
        a.step()
        os.close(a.channel[1])
        a.channel[1] = None
        a.open_errors.append(errno.EBUSY)
        a.put(rows((6,K)))
        a.step()
        check('real HUP and busy replacement never touch newly owned queue',
              not a.actions and a.reader.busy and a.log.count('open queue') == 1)
        a.step()
        check('real HUP replacement reclaims one reader', a.actions == [(0.5,6)])
    with laboratory(root, 'stale-marker') as a:
        a.step()
        a.marker(b'v0\n')
        a.open_errors.append(errno.ENODEV)
        a.put(rows((7,K)))
        a.step()
        check('bad live marker drops into legacy scan', a.actions == [(0,7)] and a.reader.watch is None)
        a.put(b'')
        a.step()
        check('legacy to event recovery without duplicate', a.actions == [(0,7)] and a.reader.watch is not None)
    with laboratory(root, 'missing-queue') as a:
        a.queue.unlink()
        a.step()
        a.put(rows((8,K)))
        a.step()
        check('unavailable queue retries in 500 ms without any marker', a.actions == [(0.5,8)])


def interruptions(root):
    with laboratory(root, 'broken-read') as a:
        a.put(rows((1,H),(2,K)))
        length = len(rows((1,H)))
        seen = []
        def broken(fd,n):
            if seen:
                raise OSError(errno.ENODEV,'snapshot ended early')
            seen.append(True)
            return real_read(fd, length)
        a.queue_read = broken
        a.step()
        check('disconnect after one complete row discards partial snapshot',
              seen and not a.actions and not records(a.base / 'inbox'))
        a.queue_read = None
        a.step()
        check('new complete snapshot after read disconnect', a.actions == [(0.5,1),(0.5,2)])
    with laboratory(root, 'broken-confirm') as a:
        a.put(rows((1,H),(2,K),(3,L)))
        def fail(fd,token):
            a.put(rows((1,L),(7,K)))
            raise OSError(errno.ENODEV,'endpoint removed')
        a.after_row = fail
        a.step()
        check('disconnect at first boundary abandons remaining tokens', a.actions == [(0,1)])
        a.step()
        check('replacement accepts reused number only from fresh snapshot',
              a.actions == [(0,1),(0.5,1),(0.5,7)])
    with laboratory(root, 'replaced-path') as a:
        a.put(rows((30,H)))
        original = a.queue.stat()
        def reassign(fd,token):
            a.put(rows((30,K)))
            check('same read/write descriptor before and after path replacement',
                  os.fstat(fd).st_ino == original.st_ino != a.queue.stat().st_ino)
            a.marker()
        a.after_row = reassign
        a.step()
        a.step()
        check('different frame with same token gets immediate fresh observation',
              a.actions == [(0,30),(0,30)] and len(records(a.base / 'inbox')) == 2)
    with laboratory(root, 'bad-rows') as a:
        h = rows((37,H))
        cases = (('truncated', h + rows((38,K))[:-1]), ('duplicate', h + rows((37,L))),
                 ('17 rows', rows(*[(q,H) for q in range(17)])), ('excessive bytes', b'X'*(mod.MAX_BYTES+1)),
                 ('out-of-range token', rows((4294967296,H))), ('padded token', rows(('03',H))),
                 ('invalid envelope', h[:-3]+b'\n'))
        for label, raw in cases:
            a.put(raw)
            a.step()
            check('no confirmation on ' + label, not a.actions and a.reader.deadline == a.now + 0.5)
        a.put(h)
        a.step()
        check('resume after malformed snapshots', a.attempts == [37])
    with laboratory(root, 'max') as a:
        full = (bytes([2,1,0,0,0,255]) + bytes(255)).hex()
        blob = rows(*[(4294967295-j,full) for j in range(16)])
        require(len(blob) == mod.MAX_BYTES, 'max fixture length')
        a.put(blob)
        a.step()
        check('maximum bounded queue accepted', len(a.actions)==16)
    with laboratory(root, 'retry-expired') as a:
        a.put(rows((60,H)))
        a.step()
        a.put(b'broken')
        a.step()
        a.step()
        check('expired retry cannot spin on repeated broken snapshots',
              a.now == 1 and a.reader.deadline == 1.5 and a.attempts == [60])
    with laboratory(root, 'mixed-retry') as a:
        a.put(rows((61,H),(62,K)))
        def fail(fd,token):
            if token == b'62':
                raise OSError(errno.ENODEV,'second row disappeared')
        a.before_return = fail
        a.step()
        a.before_return = None
        a.marker()
        a.step()
        check('disconnect preserves previous unresolved retry suppression', a.attempts == [61,62])
    with laboratory(root, 'busy-temporary') as a:
        a.put(rows((66,H)))
        with patch.object(mod.store, 'persist', side_effect=OSError(errno.ENOSPC,'synthetic storage refusal')):
            a.step()
        check('storage fault cannot reach confirmation boundary', not a.actions)
        a.step()
        check('storage recovers in 500 ms without extra event', a.actions == [(0.5,66)])


    with laboratory(root, 'independent-storage') as a:
        a.put(rows((67,H),(68,K)))
        persist = mod.store.persist
        def fail_first(base, frame):
            if frame == H.encode():
                raise OSError(errno.EIO, 'one synthetic file is unavailable')
            return persist(base,frame)
        with patch.object(mod.store, 'persist', fail_first):
            a.step()
        check('storage I/O failure does not delay an unrelated valid row',
              a.actions == [(0,68)] and len(a.reader.retry) == 2)
        a.put(rows((67,H)))
        a.step()
        check('recovered storage is retried once on the ordinary interval', a.actions[-1] == (0.5,67))
    with laboratory(root, 'bounded-retry') as a:
        a.step()
        for index in range(50):
            a.put(rows((42, frame(str(index)))))
            a.marker()
            a.step()
        check('reused token retains only one transient retry key', len(a.reader.retry) == 1)
        a.put(b'')
        a.step()
        check('empty snapshot clears ephemeral retry keys', not a.reader.retry)


def no_real_write(root):
    observed = []
    def refused(fd,data):
        observed.append((fd,data))
        return 0
    with patch.object(os, 'write', refused):
        check('short write cannot be mistaken for success', not mod.submit(-1,b'4294967295'))
    check('one decimal token and LF on supplied fd', observed == [(-1,b'4294967295\n')])



def main():
    with tempfile.TemporaryDirectory(prefix='synthetic-inbox-') as name:
        root = Path(name).resolve()
        active = True
        sys.addaudithook(lambda event, args: guard(root, event, args) if active else None)
        try:
            check('intervals', (engine.INTERVAL, mod.WATCHDOG, mod.PROBE_ABSENT) == (0.5, 2.0, 30.0))
            storage(root)
            scheduling(root)
            degradation(root)
            interruptions(root)
            no_real_write(root)
        finally:
            # TemporaryDirectory cleans up with paths relative to its own directory FD.
            active = False
    print(json.dumps(dict(status='OFFLINE_PASS', count=len(CHECKED), queue_writes=0, checks=CHECKED), indent=2))


if __name__ == '__main__':
    main()
