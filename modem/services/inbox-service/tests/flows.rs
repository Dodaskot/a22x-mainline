//! Synthetic input and private test directories only. There is no transport,
//! external process, system bus or source of real queue records.
use a22x_inbox_service::{
    Backend, Binding, Clock, Completion, Error, Id, Inbox, Result, Slot, Update,
};
use a22x_telephony::{
    backend::{Change, Direction, SmsState, State},
    sms_store::file_name,
    subscription::{Line, LineState},
};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write;
use std::num::NonZeroU32;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

const A: Binding = Binding {
    slot: Slot::One,
    generation: 8,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 14,
};
const NEXT: Binding = Binding {
    slot: Slot::One,
    generation: 9,
};
const WAP: &str = "02010000001d00400281000004622151214365000e0605040b8423f0010601be8c8200";
const DATA: &[u8] = &[1, 6, 1, 190, 140, 130, 0];
static COUNT: AtomicU32 = AtomicU32::new(0);

fn now() -> Clock {
    Clock {
        boottime_ns: 45_000_000_000,
        realtime_ns: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64,
    }
}
fn text(c: u8) -> String {
    format!("02010000001100000281000008622151214365000200{c:02x}")
}
fn row(seq: u32, slot: Slot, pdu: &str) -> String {
    format!("{seq} {} {pdu}\n", slot as u8)
}
fn part(seq: u8, lane: u8, part: u8, more: bool) -> String {
    let code = b'A' + part - 1;
    let flags = if more { 0x44 } else { 0x40 };
    format!("{seq} {lane} 02010000{seq:02x}1700{flags:02x}028100000862215121436500080500030702{part:02x}00{code:02x}\n")
}
const STALL_LIMIT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_micros(150);

#[track_caller]
fn wait(start: Instant) {
    assert!(start.elapsed() < STALL_LIMIT, "worker stalled");
    std::thread::sleep(POLL_INTERVAL);
}

// A batch serializes up to sixteen durable writes and confirmations. Only
// a new receipt advances the idle deadline. Polling alone never extends it.
fn writer_deadline(
    deadline: Instant,
    now: Instant,
    before: usize,
    after: usize,
) -> Option<Instant> {
    if now >= deadline {
        return None;
    }
    if before == after {
        return Some(deadline);
    }
    assert_eq!(after, before + 1, "expected one ACK per writer turn");
    Some(now + STALL_LIMIT)
}

#[test]
fn writer_deadline_requires_progress_and_rejects_late_ack() {
    // Synthetic instants keep this regression independent of filesystem speed.
    let mut now = Instant::now();
    let mut deadline = now + STALL_LIMIT;
    for count in 0..16 {
        now += STALL_LIMIT - Duration::from_secs(1);
        assert_eq!(writer_deadline(deadline, now, count, count), Some(deadline));
        deadline = writer_deadline(deadline, now, count, count + 1).unwrap();
        assert_eq!(deadline, now + STALL_LIMIT);
    }
    assert_eq!(writer_deadline(deadline, deadline, 16, 16), None);
    assert_eq!(writer_deadline(deadline, deadline, 16, 17), None);
}
fn mkdir(path: &Path) {
    DirBuilder::new().mode(0o700).create(path).unwrap()
}
fn write(path: &Path, bytes: &[u8]) {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(bytes).unwrap();
}
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let dir = std::env::var_os("EVIDENCE")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!(
                "synthetic-inbox-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            ));
        mkdir(&dir);
        for name in ["spool", "spool/inbox", "journal"] {
            mkdir(&dir.join(name))
        }
        Self(dir)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn marker(&self) -> PathBuf {
        self.path("journal/pending.inbox")
    }
    fn seed(&self, lane: Option<Slot>, hex: &str) -> PathBuf {
        let path = self.path("spool/inbox").join(file_name(lane, hex).unwrap());
        write(&path, format!("{hex}\n").as_bytes());
        path
    }
    fn attach(&self, b: &mut Backend) -> Result<Inbox> {
        Inbox::attach(
            b,
            File::open(self.path("spool")).unwrap(),
            File::open(self.path("journal")).unwrap(),
            now(),
        )
    }
    fn count(&self, folder: &str) -> usize {
        fs::read_dir(self.path(folder)).unwrap().count()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap()
    }
}
fn backend() -> Backend {
    let mut b = Backend::new(NonZeroU32::MIN);
    for owner in [A, B] {
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap()
    }
    b.drain().for_each(drop);
    b
}
struct Fixture {
    service: Inbox,
    b: Backend,
    root: Temp,
    calls: Vec<(Binding, u32)>,
}
impl Fixture {
    fn new() -> Self {
        Self::open(Temp::new(), backend())
    }
    fn mm() -> Self {
        let root = Temp::new();
        let mut b = backend();
        b.update_line(Line {
            owner: B,
            state: LineState::Searching,
        })
        .unwrap();
        b.drain().for_each(drop);
        let service = Inbox::attach_mm(
            &mut b,
            File::open(root.path("spool")).unwrap(),
            File::open(root.path("journal")).unwrap(),
            now(),
        )
        .unwrap();
        Self {
            service,
            b,
            root,
            calls: Vec::new(),
        }
    }
    fn open(root: Temp, mut b: Backend) -> Self {
        Self {
            service: root.attach(&mut b).unwrap(),
            b,
            root,
            calls: Vec::new(),
        }
    }
    fn queue(&mut self, s: &str) {
        self.service
            .queue(&mut self.b, now(), s.as_bytes())
            .unwrap()
    }
    fn drive(&mut self) -> Result<()> {
        let mut deadline = Instant::now() + STALL_LIMIT;
        let mut received = self.calls.len();
        while !self.service.poll_writer(&mut self.b, |owner, seq| {
            let marker = fs::read(self.root.marker()).unwrap();
            assert_eq!(marker.len(), 32);
            assert_eq!(&marker[..6], b"MMWR01");
            let offset = 8 + 8 * owner.slot as usize;
            assert_eq!(&marker[offset..offset + 8], &owner.generation.to_le_bytes());
            assert!(self.root.path("spool/confirming.v1").is_file());
            self.calls.push((owner, seq));
            Ok(())
        })? {
            let count = self.calls.len();
            deadline =
                writer_deadline(deadline, Instant::now(), received, count).unwrap_or_else(|| {
                    panic!(
                        "writer stalled after {received} ACKs, last {:?}",
                        self.calls.last()
                    )
                });
            if count == received {
                std::thread::sleep(POLL_INTERVAL);
            }
            received = count;
        }
        assert!(!self.service.writer_pending());
        assert!(!self.root.marker().exists());
        Ok(())
    }
    fn write(&mut self, s: &str) {
        self.queue(s);
        self.drive().unwrap();
    }
    fn poll(&mut self) -> Update {
        self.service
            .poll(&mut self.b, now(), &mut || panic!("unexpected duplicate"))
            .unwrap()
    }
    fn settle(&mut self) {
        let start = Instant::now();
        while self.service.busy() {
            let update = self.poll();
            assert!(update.completion.is_none() && update.added.is_empty());
            wait(start)
        }
    }
    fn receive(&mut self) -> Id {
        self.write(&row(7, A.slot, &text(b'A')));
        let update = self.poll();
        assert_eq!(update.added.len(), 1);
        update.added[0]
    }
    fn finish(&mut self) -> Completion {
        let start = Instant::now();
        loop {
            if let Some(done) = self.poll().completion {
                return done;
            }
            wait(start)
        }
    }
    fn replace(&mut self) {
        self.service.interrupt(A).unwrap();
        self.b
            .update_line(Line {
                owner: NEXT,
                state: LineState::Home,
            })
            .unwrap()
    }
}

#[test]
fn persim_undecodable_tpdu_cannot_block_a_confirmed_sibling_or_reach_mms() {
    // Valid Inbox2 IPC envelope, but no address field in the DELIVER.
    const SHORT: &str = "0201000000020000";
    for bad in [A, B] {
        let mut t = Fixture::mm();
        t.write(
            &(row(1, bad.slot, SHORT)
                + &row(2, B.slot, &text(b'B'))
                + &row(3, A.slot, &text(b'A'))),
        );
        let mut routed = Vec::new();
        let update = t
            .service
            .poll_with(
                &mut t.b,
                now(),
                &mut || panic!("duplicate"),
                &mut |owner, record| {
                    assert!(record.entry().unwrap().is_some());
                    routed.push(owner);
                    Ok(false)
                },
            )
            .unwrap();
        assert_eq!(routed, [A]);
        assert_eq!(update.added.len(), 2);
        for (owner, expected) in [(A, "A"), (B, "B")] {
            let rows = t.service.snapshot(&t.b, owner).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].object.text.as_deref(), Some(expected));
        }
        assert_eq!(t.service.existing().len(), 3);
        assert_eq!(t.root.count("spool/inbox"), 3);
        assert!(!t.root.path("spool/read").exists());
        assert!(t.poll().added.is_empty());
        t.settle();
        assert_eq!(t.calls, [(bad, 1), (B, 2), (A, 3)]);
    }
}

#[test]
fn persim_lost_sim2_source_fences_the_snapshot_without_another_receipt() {
    let mut t = Fixture::mm();
    let hex = text(b'B');
    t.write(&row(1, B.slot, &hex));
    let id = t.poll().added[0];
    assert_eq!(t.service.snapshot(&t.b, B).unwrap()[0].object.id, id);
    let source = t
        .root
        .path("spool/inbox")
        .join(file_name(Some(B.slot), &hex).unwrap());
    fs::rename(source, t.root.path("unavailable")).unwrap();
    let start = Instant::now();
    loop {
        match t.service.poll(&mut t.b, now(), &mut || panic!("archive")) {
            Ok(update) => {
                assert!(update.added.is_empty() && update.completion.is_none());
                wait(start);
            }
            Err(error) => {
                assert_eq!(error, Error::Stale);
                break;
            }
        }
    }
    assert!(matches!(t.service.snapshot(&t.b, B), Err(Error::Aborted)));
    assert!(matches!(
        t.service.delete(&mut t.b, id, 1),
        Err(Error::Aborted)
    ));
    assert_eq!(t.calls, [(B, 1)]);
    assert!(!t.root.marker().exists());
}

#[test]
fn persim_sim2_replacement_revokes_only_its_messages_and_unfinished_parts() {
    let mut t = Fixture::mm();
    t.write(&(row(1, A.slot, &text(b'A')) + &row(2, B.slot, &text(b'B')) + &part(3, 1, 1, false)));
    assert_eq!(t.poll().added.len(), 2);
    let primary = t.service.snapshot(&t.b, A).unwrap()[0].object.id;
    let old = t.service.snapshot(&t.b, B).unwrap()[0].object.id;
    assert!(t.service.deadline_ns().is_some());
    let next = Binding {
        generation: B.generation + 1,
        ..B
    };
    t.service.interrupt(B).unwrap();
    t.b.update_line(Line {
        owner: next,
        state: LineState::Home,
    })
    .unwrap();
    let update = t.poll();
    assert_eq!(update.removed, [old]);
    assert!(update.added.is_empty() && t.service.deadline_ns().is_none());
    assert!(matches!(t.service.snapshot(&t.b, B), Err(Error::Stale)));
    assert!(t.service.snapshot(&t.b, next).unwrap().is_empty());
    assert_eq!(t.service.snapshot(&t.b, A).unwrap()[0].object.id, primary);
    t.settle();
    assert!(matches!(
        t.service.delete(&mut t.b, old, 1),
        Err(Error::NotFound)
    ));
    t.write(&part(4, 1, 2, false));
    assert!(t.poll().added.is_empty());
    assert!(t.service.snapshot(&t.b, next).unwrap().is_empty());
    assert!(t.service.deadline_ns().is_some());
    t.service.delete(&mut t.b, primary, 2).unwrap();
    let done = t.finish();
    assert_eq!((done.owner, done.id, done.result), (A, primary, Ok(())));
    assert_eq!(t.root.count("spool/inbox"), 3);
    assert_eq!(t.calls, [(A, 1), (B, 2), (B, 3), (next, 4)]);
}

#[test]
fn two_lines_wrap_and_replayed_snapshot_are_correlated_once() {
    let mut t = Fixture::new();
    let snapshot = row(u32::MAX, B.slot, &text(b'A')) + &row(0, A.slot, &text(b'A'));
    t.queue(&snapshot);
    assert_eq!(
        t.service.queue(&mut t.b, now(), snapshot.as_bytes()),
        Err(Error::InProgress)
    );
    assert!(t.poll().added.is_empty());
    t.drive().unwrap();
    assert_eq!(t.calls, [(B, u32::MAX), (A, 0)]);
    let mut routed = Vec::new();
    let update = t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |owner, record| {
            routed.push((owner, record.slot()));
            Ok(false)
        })
        .unwrap();
    assert_eq!(routed, [(A, Some(A.slot))]);
    assert_eq!(update.added.len(), 2);
    let mut owners = Vec::new();
    for id in update.added {
        let object = t.b.object(id).unwrap();
        owners.push(object.owner.slot);
        assert_eq!(object.direction, Direction::Incoming);
        assert_eq!(object.text.as_deref(), Some("A"));
        assert_eq!(object.state, State::Sms(SmsState::Received));
        assert_eq!(t.service.timestamp(id), Some("2026-12-15T12:34:56+00:00"));
        assert!(t.service.owns(id) && t.service.data(id).is_none());
    }
    owners.sort();
    assert_eq!(owners, [A.slot, B.slot]);
    assert_eq!(
        t.b.drain()
            .filter(|e| matches!(
                e,
                Change::Added {
                    direction: Direction::Incoming,
                    ..
                }
            ))
            .count(),
        2
    );
    t.write(&snapshot);
    assert!(t.poll().added.is_empty());
    assert_eq!(t.calls.len(), 2);
    t.settle();
    t.write("");
    t.write(&row(0, A.slot, &text(b'B')));
    assert_eq!(t.poll().added.len(), 1);
    assert_eq!(t.calls.len(), 3);
}

#[test]
fn history_and_watch_arrivals_never_gain_a_new_generation() {
    let root = Temp::new();
    root.seed(Some(A.slot), &text(b'A'));
    root.seed(None, &text(b'A'));
    let mut t = Fixture::open(root, backend());
    assert_eq!(t.service.existing().len(), 2);
    t.root.seed(Some(B.slot), &text(b'B'));
    let _fd = t.service.watch_fd();
    assert!(t.poll().added.is_empty());
    t.settle();
    assert_eq!(t.service.existing().len(), 3);
    t.write(&(row(1, A.slot, &text(b'A')) + &row(2, B.slot, &text(b'B'))));
    let out = t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| {
            panic!("history routed")
        })
        .unwrap();
    assert!(out.added.is_empty());
    assert_eq!(t.calls, [(A, 1), (B, 2)]);
    assert_eq!(t.root.count("spool/inbox"), 3);
    assert_eq!(t.b.objects().count(), 0);
}

#[test]
fn client_delete_waits_for_matching_archive_and_prevents_replay() {
    let mut t = Fixture::new();
    let id = t.receive();
    assert!(matches!(
        t.service.delete(&mut t.b, id, 0),
        Err(Error::Stale)
    ));
    assert!(t
        .service
        .delete(&mut t.b, id, 11)
        .unwrap()
        .completion
        .is_none());
    assert!(t.service.pending(id) && t.b.object(id).is_ok());
    assert!(matches!(
        t.service.delete(&mut t.b, id, 12),
        Err(Error::InProgress)
    ));
    assert_eq!(
        t.service.queue(&mut t.b, now(), b""),
        Err(Error::InProgress)
    );
    let done = t.finish();
    assert_eq!(
        (done.owner, done.id, done.serial, done.result),
        (A, id, 11, Ok(()))
    );
    assert_eq!(done.files.len(), 1);
    assert!(!t.service.pending(id) && !t.service.owns(id));
    assert!(t.b.object(id).is_err());
    assert_eq!(t.root.count("spool/read"), 1);
    assert_eq!(t.root.count("spool/inbox"), 0);
    assert!(t.service.existing().is_empty());
    assert!(!t.root.marker().exists());
    // A genuinely new transport sequence bearing the same content is
    // confirmed once, then archived as a duplicate with a fresh IO serial.
    t.write(&row(8, A.slot, &text(b'A')));
    let mut serials = 0;
    let update = t
        .service
        .poll(&mut t.b, now(), &mut || {
            serials += 1;
            12
        })
        .unwrap();
    assert!(update.added.is_empty());
    assert_eq!(serials, 1);
    t.settle();
    assert_eq!(t.root.count("spool/read"), 1);
    assert_eq!(t.root.count("spool/inbox"), 0);
    assert_eq!(t.calls, [(A, 7), (A, 8)]);
}

#[test]
fn confirmed_duplicate_on_a_retired_sim_keeps_the_other_line_and_single_acks() {
    for (old, peer) in [(A, B), (B, A)] {
        let root = Temp::new();
        let saved = root.seed(Some(old.slot), &text(b'H'));
        let mut t = Fixture::open(root, backend());
        // A restart left H in this lane. Its fresh sequence can be
        // confirmed, but only the peer has a newly attributed copy.
        let batch = row(1, old.slot, &text(b'H'))
            + &row(2, peer.slot, &text(b'H'))
            + &row(3, old.slot, &text(b'A'));
        t.write(&batch);
        assert_eq!(t.poll().added.len(), 2);
        let original = t.service.snapshot(&t.b, old).unwrap()[0].object.id;
        let survivor = t.service.snapshot(&t.b, peer).unwrap()[0].object.id;
        assert_eq!(t.b.object(original).unwrap().text.as_deref(), Some("A"));
        assert_eq!(t.b.object(survivor).unwrap().text.as_deref(), Some("H"));
        let mut copy = text(b'A');
        copy.replace_range(14..16, "04"); // TP-MMS changes the spool name.
        t.write(&row(4, old.slot, &copy));
        let update = t.service.poll(&mut t.b, now(), &mut || 1).unwrap();
        assert!(update.added.is_empty() && t.service.busy());

        // The disk can finish at any time, but the owner has not consumed
        // the archive receipt yet. Retire only the duplicate's line.
        let next = Binding {
            generation: old.generation + 1,
            ..old
        };
        t.service.interrupt(old).unwrap();
        t.b.update_line(Line {
            owner: next,
            state: LineState::Home,
        })
        .unwrap();
        let update = t.poll();
        assert_eq!(update.removed, [original]);
        assert!(update.added.is_empty() && update.completion.is_none());
        t.settle();
        assert_eq!(t.root.count("spool/read"), 1);
        assert_eq!(t.root.count("spool/inbox"), 3);
        assert_eq!(
            fs::read(saved).unwrap(),
            format!("{}\n", text(b'H')).as_bytes()
        );
        assert_eq!(
            t.service.snapshot(&t.b, peer).unwrap()[0].object.id,
            survivor
        );
        assert!(t.service.snapshot(&t.b, next).unwrap().is_empty());

        t.write("");
        let fresh = row(5, next.slot, &copy);
        t.write(&fresh);
        let [id]: [Id; 1] = t.poll().added.try_into().unwrap();
        assert_eq!(t.b.object(id).unwrap().owner, next);
        t.write(&fresh);
        assert!(t.poll().added.is_empty());
        assert_eq!(
            t.calls,
            [(old, 1), (peer, 2), (old, 3), (old, 4), (next, 5)]
        );
    }
}

#[test]
fn refused_duplicate_still_fails_after_generation_change() {
    let mut t = Fixture::new();
    let original = t.receive();
    let mut copy = text(b'A');
    copy.replace_range(14..16, "04");
    t.write(&row(8, A.slot, &copy));
    // The pinned spool cannot adopt a new, independently created directory.
    mkdir(&t.root.path("spool/read"));
    let update = t.service.poll(&mut t.b, now(), &mut || 1).unwrap();
    assert!(update.added.is_empty() && t.service.busy());
    t.replace();
    let start = Instant::now();
    loop {
        match t
            .service
            .poll(&mut t.b, now(), &mut || panic!("duplicate replay"))
        {
            Ok(_) if t.service.busy() => wait(start),
            Err(Error::Stale) => break,
            _ => panic!("refused archive accepted"),
        }
    }
    assert_eq!(t.calls, [(A, 7), (A, 8)]);
    assert!(!t.service.owns(original));
    assert_eq!(t.root.count("spool/read"), 0);
    assert_eq!(t.root.count("spool/inbox"), 2);
    assert!(!t.root.marker().exists());
}

#[test]
fn reversed_parts_are_assembled_per_lane_and_archived_in_index_order() {
    let mut t = Fixture::new();
    let batch = [
        part(1, 0, 2, false),
        part(2, 1, 2, false),
        part(3, 1, 1, false),
        part(4, 0, 1, false),
        part(5, 0, 1, true),
    ]
    .concat();
    t.write(&batch);
    let mut received = Vec::new();
    let update = t
        .service
        .poll_with(&mut t.b, now(), &mut || 1, &mut |owner, record| {
            assert_eq!(owner, A);
            received.push((record.raw[4], record.id));
            Ok(false)
        })
        .unwrap();
    assert_eq!(received.len(), 3);
    assert_eq!(update.added.len(), 2);
    let mut target = None;
    for id in update.added {
        let object = t.b.object(id).unwrap();
        assert_eq!(object.text.as_deref(), Some("AB"));
        if object.owner == A {
            target = Some(id)
        }
    }
    t.settle();
    assert_eq!(t.root.count("spool/read"), 1);
    t.service.delete(&mut t.b, target.unwrap(), 2).unwrap();
    let done = t.finish();
    assert_eq!(done.result, Ok(()));
    assert_eq!(done.files.len(), 2);
    let first = received.iter().find(|r| r.1 == done.files[0]).unwrap().0;
    let second = received.iter().find(|r| r.1 == done.files[1]).unwrap().0;
    assert!([4, 5].contains(&first));
    assert_eq!(second, 1);
    assert_eq!(t.root.count("spool/read"), 3);
    assert_eq!(t.root.count("spool/inbox"), 2);
}

#[test]
fn incomplete_series_expires_at_its_boot_deadline() {
    let mut t = Fixture::new();
    t.write(&part(1, 0, 2, false));
    assert!(t.poll().added.is_empty());
    let due = t.service.deadline_ns().unwrap();
    let mut clock = now();
    clock.boottime_ns = due - 1;
    assert!(t
        .service
        .poll(&mut t.b, clock, &mut || panic!())
        .unwrap()
        .added
        .is_empty());
    clock.boottime_ns = due;
    let update = t.service.poll(&mut t.b, clock, &mut || panic!()).unwrap();
    assert_eq!(update.added.len(), 1);
    assert_eq!(
        t.b.object(update.added[0]).unwrap().text.as_deref(),
        Some(" […] B")
    );
    assert_eq!(t.service.deadline_ns(), None);
    assert!(matches!(
        t.service.poll(&mut t.b, now(), &mut || 1),
        Err(Error::Stale)
    ));
}

#[test]
fn route_uses_only_admitted_sim1_deliver_and_mms_files_round_trip() {
    let mut t = Fixture::new();
    let snapshot =
        row(1, A.slot, WAP) + &row(2, B.slot, WAP) + &row(3, A.slot, "020100000003000200");
    t.write(&snapshot);
    let mut routed = Vec::new();
    let update = t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |owner, record| {
            assert_eq!(owner, A);
            assert!(record.entry().unwrap().is_some());
            assert_eq!(&record.raw[record.raw.len() - DATA.len()..], DATA);
            routed.push(record.id);
            Ok(true)
        })
        .unwrap();
    assert_eq!(update.added.len(), 1);
    let ordinary = update.added[0];
    assert_eq!(t.b.object(ordinary).unwrap().owner, B);
    assert_eq!(routed.len(), 1);
    assert_eq!(t.service.held(A).len(), 1);
    assert!(t.service.held(B).is_empty() && t.service.held(NEXT).is_empty());
    assert_eq!(
        t.service.publish_mms(&mut t.b, B, &routed, DATA.to_vec()),
        Err(Error::Stale)
    );
    assert_eq!(
        t.service
            .publish_mms(&mut t.b, A, &[routed[0], routed[0]], DATA.to_vec()),
        Err(Error::InvalidArgs)
    );
    let binary = t
        .service
        .publish_mms(&mut t.b, A, &routed, DATA.to_vec())
        .unwrap();
    assert_eq!(t.service.data(binary), Some(DATA));
    assert_eq!(t.b.object(binary).unwrap().text.as_deref(), Some(""));
    assert_eq!(
        t.service.timestamp(binary),
        Some("2026-12-15T12:34:56+00:00")
    );
    assert!(t.service.held(A).is_empty());
    assert_eq!(
        t.service.publish_mms(&mut t.b, A, &routed, DATA.to_vec()),
        Err(Error::Stale)
    );
    assert_eq!(
        t.service.withdraw_mms(&mut t.b, A).unwrap().removed,
        [binary]
    );
    assert!(t.b.object(ordinary).is_ok() && t.b.object(binary).is_err());
    assert_eq!(t.service.held(A)[0].id, routed[0]);
    assert_eq!(t.root.count("spool/inbox"), 3);
    let next = t
        .service
        .publish_mms(&mut t.b, A, &routed, DATA.to_vec())
        .unwrap();
    assert_ne!(next, binary);
    t.service.delete(&mut t.b, next, 4).unwrap();
    let done = t.finish();
    assert_eq!((done.id, done.owner, done.result), (next, A, Ok(())));
    assert_eq!(done.files, routed);
    assert_eq!(t.root.count("spool/read"), 1);
    assert!(t.service.held(A).is_empty());
    assert_eq!(t.service.existing().len(), 2);
}

#[test]
fn route_rejection_prevents_a_partial_batch_publication() {
    let mut t = Fixture::new();
    t.write(
        &(row(1, A.slot, &text(b'A'))
            + &row(2, A.slot, &text(b'B'))
            + &row(3, B.slot, &text(b'B'))),
    );
    let mut calls = 0;
    let out = t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| {
            calls += 1;
            if calls == 2 {
                Err(Error::Rejected)
            } else {
                Ok(false)
            }
        });
    assert!(matches!(out, Err(Error::Rejected)));
    assert_eq!(calls, 2);
    assert_eq!(t.b.objects().count(), 0);
    assert_eq!(t.root.count("spool/inbox"), 3);
    assert!(matches!(
        t.service.poll(&mut t.b, now(), &mut || panic!()),
        Err(Error::Aborted)
    ));
}

#[test]
fn unconfirmed_ack_is_fenced_across_owner_loss_and_reopen() {
    let mut t = Fixture::new();
    t.queue(&(row(1, A.slot, &text(b'A')) + &row(2, B.slot, &text(b'B'))));
    let start = Instant::now();
    loop {
        match t.service.poll_writer(&mut t.b, |owner, seq| {
            t.calls.push((owner, seq));
            Err(Error::Timeout)
        }) {
            Ok(false) => wait(start),
            Err(Error::Aborted) => break,
            _ => panic!("unproved receipt accepted"),
        }
    }
    assert_eq!(t.calls, [(A, 1)]);
    assert!(t.root.marker().exists() && t.root.path("spool/confirming.v1").exists());
    assert_eq!(t.root.count("spool/inbox"), 1);
    assert_eq!(
        t.service.poll_writer(&mut t.b, |_, _| panic!()),
        Err(Error::Aborted)
    );
    assert_eq!(t.service.queue(&mut t.b, now(), b""), Err(Error::Aborted));
    assert!(matches!(
        t.service.poll(&mut t.b, now(), &mut || panic!()),
        Err(Error::Aborted)
    ));
    drop(t.service);
    drop(t.b);
    assert!(matches!(
        t.root.attach(&mut backend()),
        Err(Error::InProgress)
    ));
}

#[test]
fn generation_change_before_dispatch_releases_only_the_local_reservation() {
    let mut t = Fixture::new();
    t.queue(&row(1, A.slot, &text(b'A')));
    t.replace();
    assert_eq!(t.drive(), Err(Error::Stale));
    assert!(t.calls.is_empty());
    assert!(!t.root.marker().exists());
    assert_eq!(t.root.count("spool/inbox"), 0);
    t.write(&row(2, NEXT.slot, &text(b'B')));
    let id = t.poll().added[0];
    assert_eq!(t.b.object(id).unwrap().owner, NEXT);
}

#[test]
fn stale_binding_at_second_receipt_preserves_persisted_bytes_without_another_ack() {
    let mut t = Fixture::new();
    t.queue(&(row(1, A.slot, &text(b'A')) + &row(2, A.slot, &text(b'B'))));
    let start = Instant::now();
    // Exactly one callback per writer turn. A replacement between the
    // callbacks cannot be mistaken for the original captured owner.
    while t.calls.is_empty() {
        assert!(!t
            .service
            .poll_writer(&mut t.b, |owner, seq| {
                t.calls.push((owner, seq));
                Ok(())
            })
            .unwrap());
        wait(start)
    }
    t.replace();
    assert_eq!(t.drive(), Err(Error::Aborted));
    assert_eq!(t.calls, [(A, 1)]);
    assert!(t.root.marker().exists() && t.root.path("spool/confirming.v1").exists());
    assert_eq!(t.root.count("spool/inbox"), 2);
    assert_eq!(t.b.objects().count(), 0);
}

#[test]
fn replacement_after_confirmation_retires_old_objects_and_queued_files() {
    let mut t = Fixture::new();
    let first = t.receive();
    t.write(&(row(2, A.slot, WAP) + &row(3, B.slot, &text(b'B'))));
    t.replace();
    let update = t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| {
            panic!("old MM source")
        })
        .unwrap();
    assert_eq!(update.removed, [first]);
    assert_eq!(update.added.len(), 1);
    assert_eq!(t.b.object(update.added[0]).unwrap().owner, B);
    assert!(!t.service.owns(first));
    assert!(t.service.held(NEXT).is_empty());
    assert_eq!(t.service.existing().len(), 3);
    t.write(&row(4, NEXT.slot, &text(b'A')));
    assert!(t.poll().added.is_empty());
    assert_eq!(t.root.count("spool/inbox"), 3);
}

#[test]
fn replacement_during_client_delete_cannot_complete_for_the_new_owner() {
    let mut t = Fixture::new();
    let id = t.receive();
    t.service.delete(&mut t.b, id, 10).unwrap();
    t.replace();
    let done = t.finish();
    assert_eq!(
        (done.id, done.owner, done.serial, done.result),
        (id, A, 10, Err(Error::Stale))
    );
    assert_eq!(t.root.count("spool/read"), 1);
    assert!(!t.service.owns(id));
    t.write(&row(8, NEXT.slot, &text(b'A')));
    let next = t.poll().added[0];
    assert_eq!(t.b.object(next).unwrap().owner, NEXT);
}

#[test]
fn pin_blocks_capture_and_searching_can_preserve_but_not_publish() {
    let mut b = Backend::new(NonZeroU32::MIN);
    b.update_line(Line {
        owner: A,
        state: LineState::Pin,
    })
    .unwrap();
    let mut t = Fixture::open(Temp::new(), b);
    let s = row(1, A.slot, &text(b'A'));
    assert_eq!(
        t.service.queue(&mut t.b, now(), s.as_bytes()),
        Err(Error::WrongState)
    );
    assert!(!t.root.marker().exists());
    t.b.update_line(Line {
        owner: A,
        state: LineState::Searching,
    })
    .unwrap();
    t.write(&s);
    assert!(t.poll().added.is_empty());
    assert_eq!(t.calls, [(A, 1)]);
    t.b.update_line(Line {
        owner: A,
        state: LineState::Roaming,
    })
    .unwrap();
    assert_eq!(t.poll().added.len(), 1);
    assert!(t.poll().added.is_empty());
}

#[test]
fn malformed_snapshots_fail_before_reserving_or_dispatching_any_prefix() {
    let mut t = Fixture::new();
    let hex = text(b'A');
    let valid = row(1, A.slot, &hex);
    for bad in [
        format!("1 2 {hex}\n"),
        format!("-1 0 {hex}\n"),
        format!("+1 0 {hex}\n"),
        format!("01 0 {hex}\n"),
        format!("1 0 {hex} \n"),
        format!("1 {hex}\n"),
        "1 0 invalid\n".into(),
        format!("1 0 {hex}"),
        valid.repeat(2),
        valid.clone() + "2 0 invalid\n",
        (0..17).map(|s| row(s, A.slot, &hex)).collect(),
    ] {
        assert_eq!(
            t.service.queue(&mut t.b, now(), bad.as_bytes()),
            Err(Error::InvalidArgs)
        );
    }
    assert_eq!(t.root.count("spool/inbox"), 0);
    assert!(!t.root.marker().exists() && !t.service.busy());
    t.write(&valid);
    assert_eq!(t.calls, [(A, 1)]);
}

#[test]
fn archive_preflight_failure_keeps_message_and_does_not_retry() {
    let mut t = Fixture::new();
    let id = t.receive();
    // An uncoordinated directory appeared after the spool was pinned.
    mkdir(&t.root.path("spool/read"));
    t.service.delete(&mut t.b, id, 5).unwrap();
    let done = t.finish();
    assert_eq!(
        (done.id, done.owner, done.serial, done.result),
        (id, A, 5, Err(Error::Stale))
    );
    assert!(t.service.owns(id) && t.b.object(id).is_ok());
    assert!(!t.service.pending(id));
    assert_eq!(t.root.count("spool/inbox"), 1);
    assert_eq!(t.root.count("spool/read"), 0);
    assert!(!t.root.marker().exists());
    assert!(matches!(
        t.service.delete(&mut t.b, id, 5),
        Err(Error::Stale)
    ));
    // No implicit activity after refusal. Removing the synthetic obstruction
    // is not itself a client authorization to archive.
    fs::remove_dir(t.root.path("spool/read")).unwrap();
    assert!(t.poll().completion.is_none());
    t.settle();
    assert!(t.service.owns(id));
    assert_eq!(t.root.count("spool/inbox"), 1);
}

#[test]
fn generation_without_a_registered_line_does_not_block_the_other_lane() {
    let mut t = Fixture::new();
    t.b.update_line(Line {
        owner: A,
        state: LineState::Searching,
    })
    .unwrap();
    t.write(&(row(1, A.slot, &text(b'A')) + &row(2, B.slot, &text(b'B'))));
    let first = t.poll().added;
    assert_eq!(first.len(), 1);
    assert_eq!(t.b.object(first[0]).unwrap().owner, B);
    t.b.update_line(Line {
        owner: A,
        state: LineState::Home,
    })
    .unwrap();
    let second = t.poll().added;
    assert_eq!(second.len(), 1);
    assert_eq!(t.b.object(second[0]).unwrap().owner, A);
    assert!(t.poll().added.is_empty());
}

#[test]
fn ambiguous_archive_worker_failure_delivers_one_failed_completion_and_stops() {
    let mut t = Fixture::new();
    let id = t.receive();
    write(&t.root.marker(), b"unresolved");
    t.service.delete(&mut t.b, id, 33).unwrap();
    let done = t.finish();
    assert_eq!(
        (done.id, done.owner, done.serial, done.result),
        (id, A, 33, Err(Error::Aborted))
    );
    assert!(t.service.owns(id) && t.b.object(id).is_ok());
    assert_eq!(t.root.count("spool/inbox"), 1);
    assert!(matches!(
        t.service.poll(&mut t.b, now(), &mut || 0),
        Err(Error::Aborted)
    ));
    assert!(matches!(
        t.service.delete(&mut t.b, id, 34),
        Err(Error::Aborted)
    ));
    assert_eq!(fs::read(t.root.marker()).unwrap(), b"unresolved");
}

#[test]
fn tampering_with_a_journal_after_ack_leaves_a_fence_without_publication() {
    let mut t = Fixture::new();
    t.queue(&row(1, A.slot, &text(b'A')));
    let start = Instant::now();
    loop {
        match t.service.poll_writer(&mut t.b, |owner, seq| {
            t.calls.push((owner, seq));
            fs::write(t.root.marker(), [0; 32]).unwrap();
            Ok(())
        }) {
            Ok(false) => wait(start),
            Err(Error::Aborted) => break,
            _ => panic!("invalid marker silently accepted"),
        }
    }
    assert_eq!(t.calls, [(A, 1)]);
    assert!(t.root.marker().exists());
    assert_eq!(t.b.objects().count(), 0);
    assert_eq!(t.root.count("spool/inbox"), 1);
    assert_eq!(
        t.service.poll_writer(&mut t.b, |_, _| panic!()),
        Err(Error::Aborted)
    );
}

#[test]
fn journal_is_exclusive_private_and_checked_before_writer_startup() {
    use std::os::unix::fs::PermissionsExt;
    let root = Temp::new();
    fs::set_permissions(root.path("journal"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(root.attach(&mut backend()), Err(Error::Protocol)));
    fs::set_permissions(root.path("journal"), fs::Permissions::from_mode(0o700)).unwrap();
    let other = File::open(root.path("journal")).unwrap();
    other.try_lock().unwrap();
    assert!(matches!(
        root.attach(&mut backend()),
        Err(Error::InProgress)
    ));
    drop(other);
    std::os::unix::fs::symlink("not-a-file", root.marker()).unwrap();
    assert!(matches!(
        root.attach(&mut backend()),
        Err(Error::InProgress)
    ));
    assert!(!root.path("spool/status").exists());
}

#[test]
fn newly_inserted_unowned_copy_never_gains_ownership_from_a_matching_name() {
    let mut t = Fixture::new();
    t.root.seed(Some(A.slot), &text(b'A'));
    // No watch dispatch occurred since the insertion. The native producer
    // sees an existing file while the consumer expects a fresh creation.
    t.queue(&row(1, A.slot, &text(b'A')));
    assert_eq!(t.drive(), Err(Error::Stale));
    assert_eq!(t.calls, [(A, 1)]);
    assert_eq!(t.b.objects().count(), 0);
    assert!(matches!(
        t.service.poll(&mut t.b, now(), &mut || 0),
        Err(Error::Aborted)
    ));
    assert_eq!(t.root.count("spool/inbox"), 1);
}

#[test]
fn watch_loss_stops_the_instance_without_scanning_a_replacement() {
    let mut t = Fixture::new();
    fs::rename(t.root.path("spool/inbox"), t.root.path("spool/retired")).unwrap();
    mkdir(&t.root.path("spool/inbox"));
    t.root.seed(Some(A.slot), &text(b'A'));
    assert!(matches!(
        t.service.poll(&mut t.b, now(), &mut || 0),
        Err(Error::Stale)
    ));
    assert_eq!(t.service.queue(&mut t.b, now(), b""), Err(Error::Aborted));
    assert_eq!(t.b.objects().count(), 0);
}

#[test]
fn backend_capacity_releases_a_deferred_delivery_without_reacknowledging() {
    let mut t = Fixture::new();
    let mut ids = Vec::new();
    for index in 1..=a22x_telephony::backend::MAX_OBJECTS {
        ids.push(
            t.b.incoming(B, index as u64, String::new(), Some(String::new()))
                .unwrap(),
        );
    }
    t.write(&row(1, A.slot, &text(b'A')));
    assert!(t.poll().added.is_empty());
    t.b.delete(B, ids[0]).unwrap();
    let update = t.poll();
    assert_eq!(update.added.len(), 1);
    assert_eq!(t.b.object(update.added[0]).unwrap().owner, A);
    assert_eq!(t.calls, [(A, 1)]);
}

#[test]
fn withdrawal_during_client_delete_completes_once_with_the_same_files() {
    let mut t = Fixture::new();
    t.write(&row(1, A.slot, WAP));
    let out = t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| Ok(true))
        .unwrap();
    assert!(out.added.is_empty());
    let file = t.service.held(A)[0].id;
    let id = t
        .service
        .publish_mms(&mut t.b, A, &[file], DATA.to_vec())
        .unwrap();
    t.service.delete(&mut t.b, id, 5).unwrap();
    assert_eq!(t.service.withdraw_mms(&mut t.b, A).unwrap().removed, [id]);
    assert!(t.service.held(A).is_empty() && t.service.pending(id));
    let done = t.finish();
    assert_eq!((done.owner, done.id, done.result), (A, id, Ok(())));
    assert_eq!(done.files, [file]);
    assert!(t.service.held(A).is_empty() && !t.service.pending(id));
    assert_eq!(t.root.count("spool/read"), 1);
    assert_eq!(
        t.b.drain()
            .filter(|e| matches!(e, Change::Removed { .. }))
            .count(),
        1
    );
}

#[test]
fn full_mm_change_queue_defers_only_local_object_removal_after_disk_success() {
    let mut t = Fixture::new();
    let id = t.receive();
    t.service.delete(&mut t.b, id, 5).unwrap();
    let mut state = LineState::Home;
    // Fill the synthetic change queue without changing the generation.
    for _ in 0..1024 {
        state = if state == LineState::Home {
            LineState::Roaming
        } else {
            LineState::Home
        };
        if t.b.update_line(Line { owner: B, state }) == Err(Error::TooMany) {
            break;
        }
    }
    let start = Instant::now();
    loop {
        assert!(t.poll().completion.is_none());
        if t.root.path("spool/read").is_dir()
            && t.root.count("spool/inbox") == 0
            && !t.root.marker().exists()
        {
            break;
        }
        wait(start)
    }
    for _ in 0..8 {
        assert!(t.poll().completion.is_none());
        wait(start)
    }
    assert!(t.service.pending(id) && t.b.object(id).is_ok());
    t.b.drain().for_each(drop);
    let done = t.finish();
    assert_eq!((done.id, done.serial, done.result), (id, 5, Ok(())));
    assert_eq!(t.root.count("spool/read"), 1);
    assert_eq!(t.calls, [(A, 7)]);
}

#[test]
fn cloned_journal_fd_cannot_share_the_owner_lock() {
    let first = Temp::new();
    let second = Temp::new();
    let journal = File::open(first.path("journal")).unwrap();
    let mut b = backend();
    let _service = Inbox::attach(
        &mut b,
        File::open(first.path("spool")).unwrap(),
        journal.try_clone().unwrap(),
        now(),
    )
    .unwrap();
    let result = Inbox::attach(
        &mut backend(),
        File::open(second.path("spool")).unwrap(),
        journal,
        now(),
    );
    assert!(matches!(result, Err(Error::InProgress)));
    assert!(!second.path("spool/status").exists());
}

#[test]
fn rejected_route_still_allows_withdrawal_of_an_earlier_publication() {
    let mut t = Fixture::new();
    t.write(&row(1, A.slot, WAP));
    t.service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| Ok(true))
        .unwrap();
    let file = t.service.held(A)[0].id;
    let id = t
        .service
        .publish_mms(&mut t.b, A, &[file], DATA.to_vec())
        .unwrap();
    t.write(&row(2, A.slot, &text(b'X')));
    let outcome = t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| {
            Err(Error::Rejected)
        });
    assert!(matches!(outcome, Err(Error::Rejected)));
    assert_eq!(t.service.withdraw_mms(&mut t.b, A).unwrap().removed, [id]);
    assert!(t.b.object(id).is_err());
    assert_eq!(t.root.count("spool/inbox"), 2);
    assert_eq!(t.service.queue(&mut t.b, now(), b""), Err(Error::Aborted));
}

#[test]
fn a_full_lane_retains_an_already_acknowledged_record_without_routing_twice() {
    let mut t = Fixture::new();
    let mut first = None;
    for batch in 0..16 {
        let mut rows = String::new();
        for seq in batch * 16..(batch + 1) * 16 {
            let tag = 0x0400u32 + seq;
            rows.push_str(&row(
                seq,
                A.slot,
                &format!("020100000011000002810000086221512143650002{tag:04x}"),
            ));
        }
        t.write(&rows);
        let update = t.poll();
        assert_eq!(update.added.len(), 16);
        first.get_or_insert(update.added[0]);
    }
    t.write(&row(256, A.slot, &text(b'X')));
    let mut routed = 0;
    let out = t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| {
            routed += 1;
            Ok(false)
        })
        .unwrap();
    assert!(out.added.is_empty());
    assert_eq!(routed, 1);
    assert_eq!(
        t.service
            .queue(&mut t.b, now(), row(257, A.slot, &text(b'Y')).as_bytes()),
        Err(Error::TooMany)
    );
    t.write(&row(257, B.slot, &text(b'B')));
    assert!(t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| panic!(
            "second route"
        ))
        .unwrap()
        .added
        .is_empty());
    t.service.delete(&mut t.b, first.unwrap(), 5).unwrap();
    assert_eq!(t.finish().result, Ok(()));
    let out = t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| {
            panic!("second route")
        })
        .unwrap();
    assert_eq!(out.added.len(), 1);
    let next = out.added[0];
    assert_eq!(t.b.object(next).unwrap().owner, B);
    t.service.delete(&mut t.b, next, 6).unwrap();
    assert_eq!(t.finish().result, Ok(()));
    let out = t
        .service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| {
            panic!("second route")
        })
        .unwrap();
    assert_eq!(out.added.len(), 1);
    assert_eq!(t.b.object(out.added[0]).unwrap().text.as_deref(), Some("X"));
    assert_eq!(t.calls.len(), 258);
    for (seq, &receipt) in t.calls.iter().enumerate() {
        let owner = if seq == 257 { B } else { A };
        assert_eq!(receipt, (owner, seq as u32));
    }
}

#[test]
fn snapshot_tracks_only_committed_parts_and_original_owner() {
    let mut t = Fixture::new();
    assert!(t.service.snapshot(&t.b, A).unwrap().is_empty());
    t.write(&(part(1, 0, 2, false) + &row(2, B.slot, &text(b'B'))));
    assert!(t.service.snapshot(&t.b, B).unwrap().is_empty());
    assert_eq!(t.poll().added.len(), 1);
    assert!(t.service.snapshot(&t.b, A).unwrap().is_empty());
    assert_eq!(t.service.snapshot(&t.b, B).unwrap().len(), 1);
    t.write(&part(3, 0, 1, false));
    let id = t.poll().added[0];
    let row = t.service.snapshot(&t.b, A).unwrap().pop().unwrap();
    assert_eq!(row.object.id, id);
    assert_eq!(row.object.text.as_deref(), Some("AB"));
    assert_eq!(row.timestamp, "2026-12-15T12:34:56+00:00");
    assert_eq!(row.files.len(), 2);
    assert!(!row.pending && row.data.is_none());
    let files = row.files.to_vec();
    t.service.delete(&mut t.b, id, 11).unwrap();
    assert!(t.service.snapshot(&t.b, A).unwrap()[0].pending);
    let done = t.finish();
    assert_eq!(done.result, Ok(()));
    assert_eq!(done.files, files);
    assert!(t.service.snapshot(&t.b, A).unwrap().is_empty());
    t.replace();
    assert!(matches!(t.service.snapshot(&t.b, A), Err(Error::Stale)));
    assert!(matches!(t.service.snapshot(&t.b, NEXT), Err(Error::Stale)));
    t.poll();
    assert!(t.service.snapshot(&t.b, NEXT).unwrap().is_empty());
    assert_eq!(t.service.snapshot(&t.b, B).unwrap().len(), 1);
}

#[test]
fn snapshot_rejects_stale_backend_without_exposing_a_partial_list() {
    let mut t = Fixture::new();
    t.write(&(row(1, A.slot, &text(b'A')) + &row(2, A.slot, &text(b'B'))));
    let ids = t.poll().added;
    assert_eq!(t.service.snapshot(&t.b, A).unwrap().len(), 2);
    t.b.delete(A, ids[1]).unwrap();
    assert!(matches!(t.service.snapshot(&t.b, A), Err(Error::Stale)));
    t.b.update_line(Line {
        owner: NEXT,
        state: LineState::Home,
    })
    .unwrap();
    assert!(matches!(t.service.snapshot(&t.b, A), Err(Error::Stale)));
    assert!(matches!(t.service.snapshot(&t.b, NEXT), Err(Error::Stale)));
    assert!(t.service.snapshot(&t.b, B).unwrap().is_empty());
}

#[test]
fn snapshot_never_promotes_held_or_historical_records() {
    let root = Temp::new();
    root.seed(Some(A.slot), &text(b'H'));
    let mut t = Fixture::open(root, backend());
    t.write(&(row(1, A.slot, WAP) + &row(2, B.slot, WAP)));
    t.service
        .poll_with(&mut t.b, now(), &mut || panic!(), &mut |_, _| Ok(true))
        .unwrap();
    assert!(t.service.snapshot(&t.b, A).unwrap().is_empty());
    let files = [t.service.held(A)[0].id];
    let id = t
        .service
        .publish_mms(&mut t.b, A, &files, DATA.to_vec())
        .unwrap();
    let view = t.service.snapshot(&t.b, A).unwrap();
    assert_eq!(view.len(), 1);
    assert_eq!(view[0].object.id, id);
    assert_eq!(view[0].files, files);
    assert_eq!(view[0].data, Some(DATA));
    assert_eq!(t.service.snapshot(&t.b, B).unwrap()[0].data, None);
    t.service.withdraw_mms(&mut t.b, A).unwrap();
    assert!(t.service.snapshot(&t.b, A).unwrap().is_empty());
}
