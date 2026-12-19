//! Synthetic MM messages and fresh 0700 fixture spools only. No connection.
//! Keep the fixture tree for inspection. Report aggregate outcomes only.
use super::{api, bus::*, child, signals, sms_publication as publication};
use a22x_inbox_service::{Clock, Inbox};
use a22x_sms_core::{Event, Request, State, Step, TIMEOUT_NS};
use a22x_telephony::{
    backend::{Action, Backend, Direction, Id, SmsState, MAX_OBJECTS},
    sms_store::file_name,
    subscription::{Binding, Line, LineState, Selection, Slot},
    Error,
};
use dbus::{arg::Variant, Message};
use std::{
    fs::{DirBuilder, File, OpenOptions},
    io::Write,
    num::NonZeroU32,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    time::{Duration, Instant},
};

fn cold() -> Backend {
    let mut b = Backend::new(NonZeroU32::MIN);
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        b.update_line(Line {
            owner,
            state: LineState::Searching,
        })
        .unwrap();
    }
    b
}

fn register(b: &mut Backend, owner: Binding) {
    let state = match owner.slot {
        Slot::One => LineState::Home,
        Slot::Two => LineState::Roaming,
    };
    b.update_line(Line { owner, state }).unwrap();
}

fn create(b: &mut Backend, owner: Binding, wrapped: bool) -> Result<Id, Error> {
    let p = modem(owner.slot);
    let fields = properties! {"number"=>"00".to_owned(), "text"=>"x".to_owned()};
    let cmd = if wrapped {
        let msg = Message::new_method_call(MM, ROOT, EXT, "Invoke")
            .unwrap()
            .append3(&p, owner.generation, &p)
            .append2("Create", vec![Variant(fields)]);
        super::decode_public(b, ROOT, EXT, "Invoke", &msg)?
    } else {
        let msg = Message::new_method_call(MM, &p, MESSAGING, "Create")
            .unwrap()
            .append1(fields);
        super::decode_public(b, &p, MESSAGING, "Create", &msg)?
    };
    assert_eq!(cmd.owner, owner);
    let api::Action::Create(number, text, options) = cmd.action else {
        panic!()
    };
    b.draft_sms(cmd.owner, number, text, options)
}

fn send(
    b: &mut Backend,
    q: &mut State,
    owner: Binding,
    id: Id,
    wrapped: bool,
) -> Result<(), Error> {
    let target = api::child(id, b.object(id)?.state);
    let cmd = if wrapped {
        let msg = Message::new_method_call(MM, ROOT, EXT, "Invoke")
            .unwrap()
            .append3(modem(owner.slot), owner.generation, &target)
            .append2("Send", Vec::<Variant<u32>>::new());
        super::decode_public(b, ROOT, EXT, "Invoke", &msg)?
    } else {
        let msg = Message::new_method_call(MM, &target, SMS, "Send").unwrap();
        super::decode_public(b, &target, SMS, "Send", &msg)?
    };
    assert_eq!(cmd.owner, owner);
    assert!(matches!(cmd.action, api::Action::Send(candidate) if candidate == id));
    api::require_unsent(b, owner, id, q.state(b, id)?)?;
    q.prepare(b, owner, 1, 0, id).map(|_| ())
}

fn outgoing(slot: Slot, wrapped: bool) {
    let mut b = cold();
    let owner = b.line(slot).owner;
    let mut q = State::default();
    let mut published = publication::Published::default();
    // Ordinary subscription selection retains its registration requirement.
    assert_eq!(
        b.create_sms(Selection::Explicit(slot), "00".into(), "x".into()),
        Err(Error::WrongState)
    );
    let id = create(&mut b, owner, wrapped).unwrap();
    assert_eq!(
        signals::membership(&mut published, &b, owner, id, Some(Direction::Outgoing)),
        "d"
    );
    assert_eq!(
        send(&mut b, &mut q, owner, id, wrapped),
        Err(Error::WrongState)
    );
    assert_eq!(q.state(&b, id), Ok(SmsState::Draft));
    assert!(q.head().is_none() && b.unresolved().is_none());
    assert_eq!(b.needs_submission(id, Action::Send), Err(Error::WrongState));
    register(&mut b, owner);
    assert!(q.next(&mut b, 0).unwrap().is_none());
    send(&mut b, &mut q, owner, id, wrapped).unwrap();
    let ticket = q.next(&mut b, 1).unwrap().unwrap();
    assert_eq!(ticket.owner(), owner);
    assert!(matches!(
        q.request(&mut b, ticket, 0, 1),
        Ok(Request::Lookup { .. })
    ));
    let centre = Event {
        slot,
        sequence: Some(1),
        command: 0x040a,
        kind: 2,
        data: &[3, 0x91, 0x21, 0xf3, 0, 0, 0, 0, 0, 0, 0, 0],
    };
    assert_eq!(q.observe(&mut b, owner, 2, centre), Ok(Step::Ready));
    assert!(matches!(
        q.request(&mut b, ticket, 1, 3),
        Ok(Request::Submit { .. })
    ));
    assert_eq!(q.next(&mut b, 4), Ok(None));
    assert_eq!(q.expire(&mut b, TIMEOUT_NS), Ok(Step::Timeout));
    assert_eq!(q.uncertain_ticket(slot), Some(ticket));
    assert!(q.pop_completion().unwrap().uncertain && q.pop_completion().is_none());
    assert_eq!(
        send(&mut b, &mut q, owner, id, wrapped),
        Err(Error::WrongState)
    );
    assert_eq!(q.next(&mut b, TIMEOUT_NS), Ok(None));
    assert_eq!(q.delete(&mut b, owner, id), Err(Error::InProgress));
}

fn fences(slot: Slot) {
    let owner = Binding {
        slot,
        generation: 1,
    };
    let mut sender = String::new();
    let mut text = String::from("x");
    for state in [
        LineState::Absent,
        LineState::Pin,
        LineState::Puk,
        LineState::Offline,
    ] {
        let mut b = Backend::new(NonZeroU32::MIN);
        let missing = b.line(slot).owner;
        assert_eq!(
            b.draft_sms(missing, "00".into(), "x".into(), Default::default()),
            Err(Error::Stale)
        );
        b.update_line(Line { owner, state }).unwrap();
        assert_eq!(
            b.draft_sms(owner, "00".into(), "x".into(), Default::default()),
            Err(Error::WrongState)
        );
        assert_eq!(
            b.publish_stored_sms(owner, 1, &mut sender, &mut text),
            Err(Error::WrongState)
        );
        assert_eq!(b.objects().count(), 0);
    }
    let mut b = cold();
    assert_eq!(
        b.draft_sms(owner, String::new(), "x".into(), Default::default()),
        Err(Error::InvalidArgs)
    );
    // Unverified incoming objects, including calls, retain the original gate.
    assert_eq!(
        b.incoming(owner, 1, String::new(), None),
        Err(Error::WrongState)
    );
    assert_eq!(
        b.incoming(owner, 1, String::new(), Some("x".into())),
        Err(Error::WrongState)
    );
    let first = create(&mut b, owner, false).unwrap();
    for _ in 1..MAX_OBJECTS {
        b.draft_sms(owner, "00".into(), "x".into(), Default::default())
            .unwrap();
    }
    let ptr = text.as_ptr();
    assert_eq!(
        b.publish_stored_sms(owner, 1, &mut sender, &mut text),
        Err(Error::TooMany)
    );
    assert!(text == "x" && text.as_ptr() == ptr);
    b.delete(owner, first).unwrap();
    let received = b
        .publish_stored_sms(owner, 1, &mut sender, &mut text)
        .unwrap();
    assert!(text.is_empty() && b.object(received).unwrap().text.as_ref().unwrap().as_ptr() == ptr);
    register(&mut b, owner);
    assert_eq!(
        b.incoming(owner, 1, String::new(), Some("x".into())),
        Err(Error::Stale)
    );
    let replacement = Binding {
        slot,
        generation: 2,
    };
    b.update_line(Line {
        owner: replacement,
        state: LineState::Home,
    })
    .unwrap();
    assert_eq!(b.objects().count(), 0);
    assert_eq!(
        b.draft_sms(owner, "00".into(), "x".into(), Default::default()),
        Err(Error::Stale)
    );
    assert_eq!(
        b.publish_stored_sms(owner, 2, &mut sender, &mut text),
        Err(Error::Stale)
    );
    assert_eq!(create(&mut b, owner, true), Err(Error::WrongState));
    assert!(b.unresolved().is_none());
}

const NOW: Clock = Clock {
    boottime_ns: 7_000_000_000,
    realtime_ns: 1_800_000_000_000_000_000,
};
// The originating address has zero digits. No SIM subscriber number is supplied.
const FRESH: &str = "02010000001000000081000862215121436500020041";
const HISTORY: &str = "02010000001000000081000862215121436500020042";

fn attach(b: &mut Backend, mm: bool, replace: Option<Slot>) -> Inbox {
    let root = std::env::temp_dir().join(format!(
        "sms-cold-{}-{mm}-{}",
        std::process::id(),
        replace.map_or(0, Slot::number)
    ));
    for sub in ["", "spool", "spool/inbox", "journal"] {
        DirBuilder::new()
            .mode(0o700)
            .create(root.join(sub))
            .unwrap();
    }
    for suffix in [None, Some(Slot::One), Some(Slot::Two)] {
        let path = root
            .join("spool/inbox")
            .join(file_name(suffix, HISTORY).unwrap());
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        writeln!(file, "{HISTORY}").unwrap();
    }
    let open = |sub| File::open(root.join(sub)).unwrap();
    let attach = if mm { Inbox::attach_mm } else { Inbox::attach };
    let mut inbox = attach(b, open("spool"), open("journal"), NOW).unwrap();
    assert_eq!(inbox.existing().len(), 3);
    assert_eq!(b.objects().count(), 0);
    let source = format!("1 0 {FRESH}\n2 1 {FRESH}\n");
    inbox.queue(b, NOW, source.as_bytes()).unwrap();
    let mut ack = [false; 2];
    let begin = Instant::now();
    while !inbox
        .poll_writer(b, |owner, seq| {
            assert_eq!(owner.generation, 1);
            assert_eq!(seq, u32::from(owner.slot.number()));
            assert!(!std::mem::replace(&mut ack[owner.slot as usize], true));
            Ok(())
        })
        .unwrap()
    {
        assert!(begin.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_micros(150));
    }
    assert_eq!(ack, [true; 2]);
    assert_eq!(inbox.existing().len(), 5);
    inbox
}

fn incoming(mm: bool, replace: Option<Slot>) {
    let mut b = cold();
    let mut inbox = attach(&mut b, mm, replace);
    let mut published = publication::Published::default();
    if let Some(slot) = replace {
        let old = b.line(slot).owner;
        inbox.interrupt(old).unwrap();
        register(
            &mut b,
            Binding {
                slot,
                generation: 2,
            },
        );
        assert!(matches!(inbox.snapshot(&b, old), Err(Error::Stale)));
    }
    let poll = |b: &mut Backend, inbox: &mut Inbox| {
        inbox
            .poll(b, NOW, &mut || panic!("unexpected archive"))
            .unwrap()
            .added
    };
    let mut added = poll(&mut b, &mut inbox);
    if !mm {
        assert!(added.is_empty());
        for slot in Slot::ALL {
            let owner = b.line(slot).owner;
            register(&mut b, owner);
            let fresh = poll(&mut b, &mut inbox);
            assert_eq!(fresh.len(), 1);
            assert_eq!(b.object(fresh[0]).unwrap().owner, owner);
            added.extend(fresh);
        }
    }
    assert_eq!(added.len(), 2 - usize::from(replace.is_some()));
    for slot in Slot::ALL {
        let owner = b.line(slot).owner;
        let view = inbox.snapshot(&b, owner).unwrap();
        if replace == Some(slot) {
            assert!(view.is_empty());
            continue;
        }
        let [row] = &view[..] else {
            panic!("unexpected row count")
        };
        let o = row.object;
        assert!(added.contains(&o.id) && inbox.owns(o.id));
        assert!(row.files.len() == 1 && !row.pending && row.data.is_none());
        assert!(o.owner == owner && o.number.is_empty() && o.text.as_deref() == Some("A"));
        assert_eq!(
            signals::membership(&mut published, &b, owner, o.id, Some(Direction::Incoming)),
            "+"
        );
        let (_, mut fields) = child::mm_child(o);
        publication::project(
            &mut fields,
            o.direction,
            SmsState::Received,
            Some(publication::Stored {
                timestamp: inbox.timestamp(o.id),
                data: inbox.data(o.id),
            }),
        );
        assert_eq!(fields["State"].0.as_u64(), Some(3));
        assert_eq!(fields["Storage"].0.as_u64(), Some(2));
        assert!(!row.timestamp.is_empty() && fields["Timestamp"].0.as_str() == Some(row.timestamp));
        assert_eq!(
            api::require_unsent(&b, owner, o.id, SmsState::Received),
            Err(Error::WrongState)
        );
        register(&mut b, owner);
    }
    assert!(poll(&mut b, &mut inbox).is_empty());
    assert_eq!(b.objects().count(), added.len());
    assert!(b.unresolved().is_none());
}

pub(super) fn run() {
    for slot in Slot::ALL {
        for wrapped in [false, true] {
            outgoing(slot, wrapped);
        }
        fences(slot);
        incoming(true, Some(slot));
    }
    incoming(false, None);
    incoming(true, None);
    println!("PASS slots=2 direct=2 wrapped=2 timeout_fences=4 store_batches=4 receipts=8");
}
