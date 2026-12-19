//! Synthetic lifecycle ports, no file descriptors or radio operations.
use super::*;
use crate::{
    marker::{Bound, Store},
    service::{Intent, Service},
    wire::{Command, Commands, Word},
    Clock, Error, SECOND,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn owners() -> [Binding; 2] {
    Slot::ALL.map(|slot| Binding {
        slot,
        generation: 7,
    })
}

struct Memory(Binding, Bound, bool);
impl Store for Memory {
    fn load(&self, slot: Slot, now: u64) -> io::Result<Bound> {
        assert_eq!((slot, now), (self.0.slot, SECOND));
        if self.2 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(self.1)
    }
    fn write(&mut self, _: Slot, _: u64, _: Bound) -> io::Result<()> {
        panic!("no write before admission")
    }
}

#[test]
fn cold_start_loads_only_the_slot_bound_and_reserves_nothing() {
    let now = Clock {
        boot_ns: SECOND,
        mono_ns: 17,
    };
    for owner in owners() {
        for prior in [Bound::Clear, Bound::Unknown, Bound::Until(2 * SECOND)] {
            let mut s = Service::new(owner, now, Memory(owner, prior, false)).unwrap();
            let reg = s.registration();
            assert_eq!(reg.owner(), owner);
            assert_eq!(reg.marker().prior(), prior);
            assert_eq!(reg.marker().current(), Bound::Clear);
            assert_eq!((reg.epoch(), reg.pending(), s.voice()), (0, None, None));
            assert_eq!(
                (reg.alarm_ns(), reg.binding_loss(), reg.valid_until()),
                (None, None, None)
            );
            assert!(!reg.usable() && !reg.online() && !reg.stopped() && !reg.stopping());
            assert_eq!(s.deadline_ns(), Some(now.boot_ns));
            let stale = Binding {
                generation: owner.generation + 1,
                ..owner
            };
            let mut out = Vec::new();
            assert_eq!(
                s.commands(stale, now, vec![Command::Quit], &mut out),
                Err(Error::Stale)
            );
            assert!(out.is_empty());
            s.commands(
                owner,
                now,
                vec![Command::EnableMulti, Command::Quit],
                &mut out,
            )
            .unwrap();
            assert!(s.registration().stopped());
            assert!(out.is_empty() && s.deadline_ns().is_none());
        }
        let failure = Service::new(owner, now, Memory(owner, Bound::Clear, true));
        assert!(matches!(failure, Err(e) if e.kind()==io::ErrorKind::PermissionDenied));
        assert!(Service::new(
            Binding {
                generation: 0,
                ..owner
            },
            now,
            Memory(owner, Bound::Clear, false)
        )
        .is_err());
    }
}

#[test]
fn command_filters_preserve_the_first_match_and_unrelated_frames_at_every_split() {
    let bytes =
        b"multi stale\nmulti enable\nanswer\ncall @3 123\nbusy\ncall @4 456\nhangup\nussi test\n";
    for split in 0..=bytes.len() {
        let mut q = Commands::new();
        assert!(!q.closed() && q.take_first(&[Word::Quit]).is_none());
        q.feed(&bytes[..split]).unwrap();
        q.feed(&bytes[split..]).unwrap();
        assert!(matches!(
            q.take_first(&[Word::Multi]),
            Some(Command::UnsupportedMulti)
        ));
        assert!(q.take_first(&[]).is_none());
        let first = q
            .take_first(&[Word::Busy, Word::Hangup, Word::Answer])
            .unwrap();
        assert_eq!(first.word(), Word::Answer);
        q.discard(&[Word::Busy, Word::Multi]);
        assert!(matches!(q.take().as_slice(),
            [Command::Call{id:Some(3),number:a},Command::Call{id:Some(4),number:b},
            Command::Control(crate::wire::Control::Hangup),Command::Ussi(value)]
            if a=="123" && b=="456" && value=="test"));
        q.feed(b"call @9 444\ncall @10").unwrap();
        q.close();
        q.discard(&[Word::Quit, Word::Call]);
        assert!(matches!(q.take_first(&[Word::Quit]), Some(Command::Quit)));
        assert!(q.take().is_empty());
    }
}

#[test]
fn idle_rejects_stale_multi_without_enabling_the_next_extension() {
    let now = Clock {
        boot_ns: SECOND,
        mono_ns: 17,
    };
    for owner in owners() {
        let mut svc = Service::new(owner, now, Memory(owner, Bound::Clear, false)).unwrap();
        let mut q = Commands::new();
        q.feed(b"multi obsolete\nmulti enable\ncall @1 555\n")
            .unwrap();
        let mut out = Vec::new();
        svc.commands(owner, now, q.take(), &mut out).unwrap();
        assert!(matches!(out.as_slice(),[Intent::Line(v)] if v=="out 1 fallback not-registered"));
        out.clear();
        q.feed(b"multi enable\nmulti enable\n").unwrap();
        svc.commands(owner, now, q.take(), &mut out).unwrap();
        assert!(matches!(out.as_slice(),[Intent::Line(v)] if v=="multi ready"));
    }
}

#[derive(Default, Clone)]
struct Sink {
    lines: Rc<RefCell<Vec<Vec<u8>>>>,
    flushes: Rc<Cell<usize>>,
    fail: &'static str,
}

impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.lines.borrow_mut().push(data.to_vec());
        match self.fail {
            "short" => Ok(data.len() - 1),
            "write" => Err(io::ErrorKind::BrokenPipe.into()),
            _ => Ok(data.len()),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.flushes.set(self.flushes.get() + 1);
        if self.fail == "flush" {
            Err(io::ErrorKind::BrokenPipe.into())
        } else {
            Ok(())
        }
    }
}
struct Destination {
    slot: Slot,
    size: Option<u64>,
    rotations: usize,
    fail_open: bool,
    sink: Sink,
}
impl LogPort for Destination {
    type Sink = Sink;
    fn size(&mut self, slot: Slot) -> io::Result<u64> {
        assert_eq!(slot, self.slot);
        self.size.ok_or(io::ErrorKind::NotFound.into())
    }
    fn rotate(&mut self, slot: Slot) -> io::Result<()> {
        assert_eq!(slot, self.slot);
        self.rotations += 1;
        Err(io::ErrorKind::PermissionDenied.into())
    }
    fn open_append(&mut self, slot: Slot, mode: u32) -> io::Result<Sink> {
        assert_eq!((slot, mode), (self.slot, 0o600));
        if self.fail_open {
            Err(io::ErrorKind::PermissionDenied.into())
        } else {
            Ok(self.sink.clone())
        }
    }
}

#[test]
fn wake_observations_are_closed_labels_without_payload_or_addresses() {
    let mut trace = Vec::new();
    for event in [
        Notice::WakeArmed,
        Notice::WakeElapsed,
        Notice::WakeLeaseUnavailable,
        Notice::WakeExpiryPending,
    ] {
        event.write(0, &mut trace).unwrap();
    }
    assert_eq!(
        trace,
        concat!(
            "00:00:00 IMS wake timer set\n",
            "00:00:00 IMS wake timer elapsed\n",
            "00:00:00 IMS wake lease unavailable\n",
            "00:00:00 IMS wake lease expiry pending\n",
        )
        .as_bytes()
    );
}

#[test]
fn journal_is_scoped_rotated_and_flushed_separately_from_control() {
    for owner in owners() {
        for size in [None, Some(1 << 20), Some((1 << 20) + 1)] {
            let mut destination = Destination {
                slot: owner.slot,
                size,
                rotations: 0,
                fail_open: false,
                sink: Sink::default(),
            };
            let mut log = Journal::open(owner, &mut destination, || Ok(86_399)).unwrap();
            assert_eq!(
                destination.rotations,
                usize::from(size == Some((1 << 20) + 1))
            );
            let stale = Binding {
                generation: 8,
                ..owner
            };
            assert_eq!(log.idle(stale, Notice::Started), Err(Fault::Runtime));
            let mut control = Sink::default();
            let result = supervise(
                owner,
                || Ok(&mut control),
                Some(&mut log),
                |out| {
                    out.say("registered");
                    out.idle(Notice::WakeUnavailable)?;
                    Err(Fault::Invalid)
                },
            );
            assert_eq!(result, Err(Fault::Invalid));
            assert_eq!(
                *control.lines.borrow(),
                [b"registered\n".to_vec(), b"unregistered crashed\n".to_vec()]
            );
            assert_eq!(control.flushes.get(), 2);
            assert_eq!(
                *destination.sink.lines.borrow(),
                [
                    b"23:59:59 a22x-ims started\n".to_vec(),
                    b"23:59:59 IMS wake timer unavailable\n".to_vec(),
                    b"23:59:59 service error: ValueError\n".to_vec()
                ]
            );
            assert_eq!(destination.sink.flushes.get(), 3);
            destination.fail_open = true;
            assert!(Journal::open(owner, &mut destination, || Ok(0)).is_err());
        }
    }
}

#[test]
fn failed_control_or_partial_submission_cannot_trigger_another_write() {
    for owner in owners() {
        let result = supervise::<Sink>(
            owner,
            || Err(io::ErrorKind::BrokenPipe.into()),
            None,
            |_| panic!("not opened"),
        );
        assert_eq!(result, Err(Fault::Io));
        for fail in ["short", "write", "flush"] {
            let mut control = Sink {
                fail,
                ..Sink::default()
            };
            let result = supervise(
                owner,
                || Ok(&mut control),
                None,
                |out| {
                    out.say("registered");
                    assert!(!out.open());
                    out.say("active");
                    Err(Fault::Io)
                },
            );
            assert_eq!(result, Err(Fault::Io));
            assert_eq!(*control.lines.borrow(), [b"registered\n".to_vec()]);
            assert_eq!(control.flushes.get(), usize::from(fail == "flush"));
        }
        let mut destination = Sink::default();
        for bad in ["x\nx", "x\rx", "x\0x", &"x".repeat(crate::wire::MAX_LINE)] {
            assert!(wire::send(&mut destination, bad).is_err());
        }
        assert!(destination.lines.borrow().is_empty());
        supervise(
            owner,
            || Ok(&mut destination),
            None,
            |out| {
                out.say("registered");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(*destination.lines.borrow(), [b"registered\n".to_vec()]);
    }
}

#[test]
fn idle_observation_swallows_only_value_and_os_failures() {
    struct Fails(Fault);
    impl Observer for Fails {
        fn observe(&mut self, _: Binding, _: Notice) -> Result<(), Fault> {
            Err(self.0)
        }
    }
    for owner in owners() {
        for error in [
            Fault::Io,
            Fault::Timeout,
            Fault::Invalid,
            Fault::Runtime,
            Fault::SessionLost,
        ] {
            let mut log = Fails(error);
            assert_eq!(log.observe(owner, Notice::Started), Err(error));
            let result = log.idle(owner, Notice::Started);
            if matches!(error, Fault::Runtime | Fault::SessionLost) {
                assert_eq!(result, Err(error));
            } else {
                assert_eq!(result, Ok(()));
            }
        }
        let mut bytes = Vec::new();
        Notice::VoicePolicy { from_profile: true }
            .write(0, &mut bytes)
            .unwrap();
        Notice::Registered {
            lifetime_secs: 7200,
        }
        .write(3723, &mut bytes)
        .unwrap();
        assert!(Notice::Started.write(86_400, &mut bytes).is_err());
        assert_eq!(bytes,b"00:00:00 registration voice policy profile\n01:02:03 1608 accepted; registered for 7200 s\n");
    }
}
