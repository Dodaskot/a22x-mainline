#![allow(dead_code)]
//! All observations and both port receipts are generated in memory.
use a22x_ussd_service::*;

pub const A: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
pub const B: Binding = Binding {
    slot: Slot::Two,
    generation: 8,
};
pub const MODEM_REFUSAL: &[u8] = b"1 1 ipc0 8001/2 0c08012481\n2 2 ipc0 0c08/3 050f00\n";
pub const MENU: &[u8] = b"1 1 ipc0 0c08/3 0244044d656e75ffff\n";
pub const DONE: &[u8] = b"2 2 ipc0 0c08/3 0144024f4b\n";
pub const EPOCH: u64 = 3;
pub const COOKIE: u64 = 1;
pub const TOKEN: u64 = 2;
pub const ONLINE: Availability = Availability {
    registered: true,
    worker_available: true,
    connected: true,
    switching: false,
    act: Some(33),
    in_call: false,
};

pub fn at(ms: u64) -> Clock {
    (ms * 1_000_000).into()
}

#[derive(Default)]
pub struct Memory {
    pub frames: Vec<(Binding, core::codec::Frame)>,
    pub commands: Vec<(Binding, &'static str)>,
    pub failed: bool,
    pub unknown: bool,
    pub bad_receipt: bool,
}

impl Ports for Memory {
    fn n084(
        &mut self,
        a: Attempt,
        now: Clock,
        deadline_ns: u64,
        command: n084::Command<'_>,
    ) -> Result<n084::Delivery, Error> {
        assert!(now.boot_ns < deadline_ns && matches!(a.route, Route::Cs { .. }));
        assert!(a.io_serial.is_some());
        if self.failed {
            return Err(Error::Rejected);
        }
        let n084::Command::Ussd(frame) = command else {
            panic!("unexpected command family")
        };
        self.frames.push((a.owner, *frame));
        Ok(if self.unknown {
            n084::Delivery::Unknown
        } else {
            n084::Delivery::Written
        })
    }
    fn ims(
        &mut self,
        a: Attempt,
        now: Clock,
        deadline_ns: u64,
        command: ims::Command<'_>,
    ) -> Result<ims::Receipt, Error> {
        assert!(now.boot_ns < deadline_ns && matches!(a.route, Route::Ussi { .. }));
        assert!(a.io_serial.is_some());
        if self.failed {
            return Err(Error::WrongState);
        }
        let ims::Command::Ussi(cmd) = command else {
            panic!("unexpected command family")
        };
        self.commands.push((
            a.owner,
            match cmd {
                UssiCommand::Start {
                    cookie: COOKIE,
                    token: TOKEN,
                    ..
                } => "start",
                UssiCommand::Reply {
                    cookie: COOKIE,
                    token: TOKEN,
                    ..
                } => "reply",
                UssiCommand::Cancel {
                    cookie: COOKIE,
                    token: TOKEN,
                } => "cancel",
                _ => panic!("unexpected identity"),
            },
        ));
        Ok(ims::Receipt {
            key: ims::Key {
                binding: a.owner,
                serial: self.commands.len() as u64,
            },
            serial: if self.bad_receipt { None } else { a.io_serial },
            delivery: if self.unknown {
                ims::Delivery::Unknown
            } else {
                ims::Delivery::Written
            },
        })
    }
}

pub fn pair() -> State {
    let mut s = State::new();
    s.bind_at(A, 0, at(0)).unwrap();
    s.bind_at(B, 0, at(0)).unwrap();
    s
}

pub fn permit(a: Attempt, io_serial: u64) -> Permit {
    Permit {
        owner: a.owner,
        serial: a.serial,
        io_serial,
        route: a.route,
    }
}

pub fn ready(s: &mut State) {
    let _u = s
        .registration_at(
            A,
            at(0),
            Some(Registration {
                owner: A,
                epoch: EPOCH,
                availability: ONLINE,
            }),
        )
        .unwrap();
    let _u = s
        .ims_notice_at(
            EPOCH,
            at(0),
            notice(
                None,
                UssiEvent::Ready {
                    cookie: COOKIE,
                    mode: Mode::Online,
                },
            ),
        )
        .unwrap();
}

pub fn notice(serial: Option<u64>, e: UssiEvent) -> ims::Notice {
    ims::Notice {
        binding: A,
        serial,
        operation: None,
        kind: ims::NoticeKind::Ussi(e),
    }
}

pub fn begin(s: &mut State, p: &mut impl Ports, owner: Binding) {
    s.boundary(owner, 0, 0).unwrap();
    let intent = s
        .prepare_mm(owner, 1, at(0), Request::Initiate("*00#"), false, true)
        .unwrap();
    let permit = permit(s.pending().unwrap(), 101);
    assert!(matches!(
        s.submit_at(intent, permit, at(0), p).unwrap(),
        Submission::Pending(_)
    ));
    let u = s.receipt_at(owner, 101, at(0), Outcome::Confirmed).unwrap();
    assert!(u.completed.is_none() && u.changed.state && s.bound(owner));
}

pub fn selected(p: &mut impl Ports) -> State {
    let mut s = pair();
    ready(&mut s);
    begin(&mut s, p, A);
    let mut batch = s.poll_at(at(2), Ok(MODEM_REFUSAL));
    assert_eq!(batch.fault, None);
    assert_eq!(batch.changes.len(), 1);
    let completion = batch.changes.pop().unwrap().1.completed.unwrap();
    assert_eq!(
        (completion.owner, completion.serial, completion.result),
        (A, 1, Err(Failure::Unsupported))
    );
    assert!(s.ussi_selected() && s.active().is_none());
    s
}

pub fn start_ims(s: &mut State, p: &mut impl Ports) -> Submission {
    s.ussi_token(A, TOKEN).unwrap();
    let req = Request::Initiate("*00#");
    assert!(!s.needs_boundary(A, &req));
    let intent = s.prepare_mm(A, 2, at(3), req, true, true).unwrap();
    let permit = permit(s.pending().unwrap(), 102);
    s.submit_at(intent, permit, at(3), p).unwrap()
}

pub fn active(p: &mut impl Ports) -> State {
    let mut s = selected(p);
    let Submission::Resolved {
        attempt,
        update,
        fault,
    } = start_ims(&mut s, p)
    else {
        panic!()
    };
    assert_eq!(fault, None);
    assert_eq!(
        (attempt.owner, attempt.serial, attempt.io_serial),
        (A, 2, Some(102))
    );
    assert!(update.completed.is_none() && s.bound(A));
    s
}
