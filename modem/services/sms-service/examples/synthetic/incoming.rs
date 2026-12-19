use super::*;
use a22x_inbox_service::{Clock, Inbox};
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn now() -> Clock {
    Clock {
        boottime_ns: CTX.now_ns,
        realtime_ns: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64,
    }
}
fn wait(start: Instant) {
    assert!(start.elapsed() < Duration::from_secs(30));
    std::thread::sleep(Duration::from_millis(1));
}

pub(super) fn run(mode: Routing) {
    let dir = std::env::var_os("EVIDENCE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("synthetic-sms-service-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let scratch = Scratch(dir);
    for name in ["spool", "spool/inbox", "journal"] {
        DirBuilder::new()
            .mode(0o700)
            .create(scratch.0.join(name))
            .unwrap();
    }
    let file = |name| File::open(scratch.0.join(name)).unwrap();
    let (mut b, mut s) = fixture(mode);
    let mut store = Inbox::attach(&mut b, file("spool"), file("journal"), now()).unwrap();
    let mut batch = String::new();
    for (seq, lane, part, flags) in [
        (1, 0, 2, 64),
        (2, 1, 2, 64),
        (3, 1, 1, 64),
        (4, 0, 1, 64),
        (5, 0, 1, 68),
    ] {
        let c = 64 + part;
        batch.push_str(&format!("{seq} {lane} 02010000{seq:02x}1700{flags:02x}028100000862215121436500080500030702{part:02x}00{c:02x}\n"));
    }
    store.queue(&mut b, now(), batch.as_bytes()).unwrap();
    assert_eq!(s.poll(&mut b, CTX, Some(&store)).unwrap().1, Scan::Writer);
    let start = Instant::now();
    while !store.poll_writer(&mut b, |_, _| Ok(())).unwrap() {
        wait(start)
    }
    assert_eq!(s.poll(&mut b, CTX, Some(&store)).unwrap().1, Scan::Poll);
    let mut routed = 0;
    let u = store
        .poll_with(&mut b, now(), &mut || 11, &mut |owner, _| {
            assert_eq!(owner, FIRST);
            routed += 1;
            Ok(false)
        })
        .unwrap();
    let mut metadata = Vec::new();
    let mut target = None;
    for id in u.added {
        let msg = s.received(&b, &store, id).unwrap();
        let view = s.view(&b, Some(&store), id).unwrap();
        assert_eq!(msg, view.message);
        assert!(msg.received && view.data.is_none());
        assert_eq!(view.object.text.as_deref(), Some("AB"));
        assert_eq!(view.object.number, "00");
        assert_eq!(view.timestamp, Some("2026-12-15T12:34:56+00:00"));
        metadata.push(10 * msg.owner.slot.number() + mask(msg.targets));
        if msg.owner == SECOND {
            target = Some(msg);
        }
    }
    metadata.sort();
    while store.busy() {
        wait(start);
        assert!(store
            .poll(&mut b, now(), &mut || panic!())
            .unwrap()
            .completion
            .is_none());
    }
    let count = || fs::read_dir(scratch.0.join("spool/read")).unwrap().count();
    let duplicates = count();
    let msg = target.unwrap();
    let call = Call {
        owner: if msg.targets.contains(Slot::One) {
            FIRST
        } else {
            SECOND
        },
        serial: 42,
    };
    let admit = |s: &mut Service, b: &mut Backend, store: &Inbox, call| {
        s.prepare(b, Some(store), call, CTX, Method::Delete(msg.id))
    };
    let Admission::Archive(first) =
        admit(&mut s, &mut b, &store, Call { serial: 41, ..call }).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        s.deleted(&b, first, Err(Error::InProgress)).unwrap().result,
        Err(Error::InProgress)
    );
    let Admission::Archive(delete) = admit(&mut s, &mut b, &store, call).unwrap() else {
        panic!()
    };
    assert_eq!(s.deleted(&b, first, Ok(())), Err(Error::Stale));
    assert_eq!(s.deleted(&b, delete, Ok(())), Err(Error::InProgress));
    store.delete(&mut b, msg.id, 12).unwrap();
    assert!(s.view(&b, Some(&store), msg.id).unwrap().pending_delete);
    assert_eq!(admit(&mut s, &mut b, &store, call), Err(Error::InProgress));
    let mut done = loop {
        if let Some(done) = store
            .poll(&mut b, now(), &mut || panic!())
            .unwrap()
            .completion
        {
            break done;
        }
        wait(start)
    };
    assert_eq!(
        (done.owner, done.id, done.serial),
        (delete.message.owner, msg.id, 12)
    );
    assert_eq!(s.archived(&b, delete, 11, &done), Err(Error::Stale));
    done.owner.generation += 1;
    assert_eq!(s.archived(&b, delete, 12, &done), Err(Error::Stale));
    done.owner.generation -= 1;
    let reply = s.archived(&b, delete, 12, &done).unwrap();
    assert_eq!(reply.result, Ok(()));
    assert_eq!(reply.delete.call, call);
    assert_eq!(s.deleted(&b, delete, done.result), Err(Error::Stale));
    println!(
        "I {} {} {routed} {duplicates} {} {} {} {}",
        metadata[0],
        metadata[1],
        done.files.len(),
        count(),
        s.list(&b, Slot::One).len(),
        s.list(&b, Slot::Two).len()
    );
}
