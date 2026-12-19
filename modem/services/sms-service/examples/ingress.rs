//! Synthetic D18 poll and public operations. No modem or D-Bus connection.
#![forbid(unsafe_code)]
use a22x_inbox_service::{Clock, Inbox};
use a22x_sms_service::*;
use a22x_telephony::{
    backend::Backend,
    subscription::{Binding, Line, LineState, Slot},
    Error,
};
use std::fs::{self, DirBuilder, File};
use std::io::{self, BufRead};
use std::num::NonZeroU32;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

const CTX: Context = Context {
    gate: Gate {
        owns_bus_name: true,
        present: true,
        blocked: false,
    },
    now_ns: 1,
};
fn backend() -> Backend {
    let mut b = Backend::new(NonZeroU32::MIN);
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
    }
    b
}
#[derive(Default)]
struct Plan {
    flags: u8,
    attached: bool,
    log: String,
}
impl PairedSource for Plan {
    type Key = ();
    fn drive_plan(&mut self) -> Result<(), Error> {
        if self.flags & 1 != 0 {
            self.log.push('D');
            if self.flags & 2 != 0 {
                return Err(Error::Aborted);
            }
        }
        Ok(())
    }
    fn quarantine_plan(&mut self) {
        self.flags &= !1;
    }
    fn current(&self) -> Option<Attachment<()>> {
        self.attached.then_some(Attachment {
            key: (),
            stored: self.flags & 8 != 0,
            secondary_only: self.flags & 32 != 0,
        })
    }
    fn close(&mut self, _: ()) {
        self.attached = false;
        self.log.push('C');
    }
    fn stage(&mut self, _: ()) -> Result<(), Error> {
        self.log.push('S');
        if self.flags & 16 != 0 {
            Err(Error::Aborted)
        } else {
            Ok(())
        }
    }
    fn refresh(&mut self, _: ()) {
        self.log.push('R')
    }
    fn required(&self) -> bool {
        self.flags & 64 != 0
    }
}
fn priority(slot: Slot, flags: u8) {
    let mut b = backend();
    let mut s = Service::default();
    let owner = b.line(slot).owner;
    let call = Call { owner, serial: 1 };
    let create = Method::Create {
        number: "00".into(),
        text: "A".into(),
        options: Default::default(),
    };
    let Admission::Created(msg) = s.prepare(&mut b, None, call, CTX, create).unwrap() else {
        panic!()
    };
    let Admission::Sending(job) = s
        .prepare(&mut b, None, call, CTX, Method::Send(msg.id))
        .unwrap()
    else {
        panic!()
    };
    let marker = Marker { owner, tag: 1 };
    let next = s.send_next(&mut b, CTX).unwrap().next.unwrap();
    assert_eq!(s.reserve(next, marker), Ok(None));
    assert!(matches!(
        s.request(&mut b, CTX, marker, Some(0)).unwrap(),
        Dispatch::Issue(Request::Lookup { .. })
    ));
    let mut plan = Plan {
        flags,
        attached: flags & 4 != 0,
        log: String::new(),
    };
    let (u, poll) = s
        .sms_poll(
            &mut b,
            Context {
                now_ns: job.deadline_ns,
                ..CTX
            },
            None,
            &mut plan,
        )
        .unwrap();
    assert_eq!(u.journal, Some(Journal::Settle(marker)));
    assert_eq!(
        u.replies,
        vec![Completion {
            intent: job,
            result: Err(Error::Timeout),
            uncertain: false
        }]
    );
    if matches!(poll, Poll::Primary(Scan::Unavailable)) {
        plan.log.push('P')
    }
    println!(
        "P {} {} {} Timeout",
        plan.flags & 1,
        u8::from(plan.attached),
        plan.log
    );
}

struct Scratch(PathBuf);
impl Scratch {
    fn new(index: usize) -> Self {
        let dir =
            std::env::temp_dir().join(format!("synthetic-sms-poll-{}-{index}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let scratch = Self(dir);
        for name in ["spool", "spool/inbox", "journal"] {
            DirBuilder::new()
                .mode(0o700)
                .create(scratch.0.join(name))
                .unwrap();
        }
        scratch
    }
    fn open(&self, name: &str) -> File {
        File::open(self.0.join(name)).unwrap()
    }
    fn archived(&self) -> usize {
        let read = self.0.join("spool/read");
        if read.exists() {
            fs::read_dir(read).unwrap().count()
        } else {
            0
        }
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn wait(start: Instant) {
    assert!(start.elapsed() < Duration::from_secs(30));
    std::thread::sleep(Duration::from_micros(300));
}
fn mask(t: Targets) -> u8 {
    u8::from(t.contains(Slot::One)) | u8::from(t.contains(Slot::Two)) << 1
}
fn hex(s: &str) -> String {
    s.bytes().map(|v| format!("{v:02x}")).collect()
}

fn ingress(index: usize, row: &[&str]) {
    let mode = match row[0] {
        "0" => Routing::Explicit,
        "1" => Routing::LegacySend,
        "2" => Routing::LegacyMirror,
        _ => panic!(),
    };
    let mut s = Service::new(mode);
    let mut b = backend();
    let scratch = Scratch::new(index);
    let mut now = Clock {
        boottime_ns: 1,
        realtime_ns: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64,
    };
    let mut inbox =
        Inbox::attach(&mut b, scratch.open("spool"), scratch.open("journal"), now).unwrap();
    let batch = row[3..]
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let (slot, frame) = entry.split_once(':').unwrap();
            format!("{} {slot} {frame}\n", i + 1)
        })
        .collect::<String>();
    let start = Instant::now();
    inbox.queue(&mut b, now, batch.as_bytes()).unwrap();
    let mut plan = Plan::default();
    assert_eq!(
        s.sms_poll(&mut b, CTX, Some(&inbox), &mut plan).unwrap().1,
        Poll::Primary(Scan::Writer)
    );
    let mut acknowledgements = 0;
    while !inbox
        .poll_writer(&mut b, |_, _| {
            acknowledgements += 1;
            Ok(())
        })
        .unwrap()
    {
        wait(start)
    }
    assert_eq!(acknowledgements, row.len() - 3);
    let mut serial = 0;
    let mut disk = || {
        serial += 1;
        serial
    };
    let mut added = Vec::new();
    let mut routed = 0;
    let mut before = 0;
    for pass in 0..=u8::from(row[2] == "1") {
        if pass == 1 {
            now.boottime_ns += 2_000_000_000_000;
            now.realtime_ns += 2_000_000_000_000;
        }
        let ctx = Context {
            now_ns: now.boottime_ns,
            ..CTX
        };
        let (u, scan) = s.sms_poll(&mut b, ctx, Some(&inbox), &mut plan).unwrap();
        assert_eq!(scan, Poll::Primary(Scan::Poll));
        assert!(u.replies.is_empty());
        let update = inbox
            .poll_with(&mut b, now, &mut disk, &mut |owner, _| {
                assert_eq!(owner.slot, Slot::One);
                routed += 1;
                Ok(row[1] == "1")
            })
            .unwrap();
        for id in update.added {
            added.push(s.received(&b, &inbox, id).unwrap());
        }
        if pass == 0 {
            before = added.len()
        }
    }
    while inbox.busy() {
        let update = inbox.poll(&mut b, now, &mut disk).unwrap();
        assert!(update.added.is_empty() && update.completion.is_none());
        wait(start);
    }
    let duplicates = scratch.archived();
    let mut values = Vec::new();
    let counts = Slot::ALL.map(|slot| s.list(&b, slot).len());
    let mut deleted = 0;
    let ctx = Context {
        now_ns: now.boottime_ns,
        ..CTX
    };
    for (i, msg) in added.iter().enumerate() {
        let v = s.view(&b, Some(&inbox), msg.id).unwrap();
        assert!(msg.received && v.message == *msg && v.data.is_none());
        let text = hex(v.object.text.as_ref().unwrap());
        assert_eq!(v.object.number, "00");
        assert_eq!(v.timestamp, Some("2026-12-15T12:34:56+00:00"));
        let call = Call {
            owner: msg.owner,
            serial: i as u64 + 1,
        };
        let state = v.state.mm();
        let send = s
            .prepare(&mut b, Some(&inbox), call, ctx, Method::Send(msg.id))
            .unwrap_err();
        let store = s
            .prepare(&mut b, Some(&inbox), call, ctx, Method::Store)
            .unwrap_err();
        let other = b.line(Slot::ALL[1 - msg.owner.slot as usize]).owner;
        if !msg.targets.contains(other.slot) {
            assert_eq!(
                s.prepare(
                    &mut b,
                    Some(&inbox),
                    Call {
                        owner: other,
                        ..call
                    },
                    ctx,
                    Method::Delete(msg.id)
                ),
                Err(Error::InvalidArgs)
            );
        }
        let Admission::Archive(delete) = s
            .prepare(&mut b, Some(&inbox), call, ctx, Method::Delete(msg.id))
            .unwrap()
        else {
            panic!()
        };
        let disk_id = disk();
        inbox.delete(&mut b, msg.id, disk_id).unwrap();
        let done = loop {
            let u = inbox.poll(&mut b, now, &mut disk).unwrap();
            if let Some(done) = u.completion {
                break done;
            }
            wait(start)
        };
        let reply = s.archived(&b, delete, disk_id, &done).unwrap();
        assert_eq!(reply.result, Ok(()));
        deleted += done.files.len();
        let repeated = s
            .prepare(&mut b, Some(&inbox), call, ctx, Method::Delete(msg.id))
            .unwrap_err();
        values.push(format!(
            "{}:{}:{state}:{text}:{}:{}:{}",
            msg.owner.slot as u8,
            mask(msg.targets),
            send.mm(),
            store.mm(),
            repeated.mm()
        ));
    }
    assert!(Slot::ALL.iter().all(|slot| s.list(&b, *slot).is_empty()));
    assert_eq!(scratch.archived(), deleted + duplicates);
    values.sort();
    println!(
        "I {before} {duplicates} {deleted} {} {} {}",
        counts[0],
        counts[1],
        values.join(";")
    );
    // The writer hands the MMS port one decision per fresh SIM1 record.
    assert_eq!(
        routed,
        row[3..]
            .iter()
            .filter(|entry| entry.starts_with("0:"))
            .count()
    );
}
fn main() {
    for slot in Slot::ALL {
        for mask in 0..128 {
            priority(slot, mask)
        }
    }
    for (i, line) in io::stdin().lock().lines().enumerate() {
        let line = line.unwrap();
        ingress(i, &line.split_ascii_whitespace().collect::<Vec<_>>());
    }
}
