//! Optional host-only synthetic worker test. The existing IMS fixture
//! manages two local child pipes and only in-memory signaling adapters.
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../ims-service/tests/synthetic/mod.rs"]
mod synthetic;
use a22x_ussd_service::*;

struct Adapter<'a>(&'a mut ims::Service);

impl Ports for Adapter<'_> {
    fn n084(
        &mut self,
        _: Attempt,
        _: Clock,
        _: u64,
        command: n084::Command<'_>,
    ) -> Result<n084::Delivery, Error> {
        assert!(matches!(command, n084::Command::Ussd(_)));
        Ok(n084::Delivery::Written)
    }
    fn ims(
        &mut self,
        attempt: Attempt,
        now: Clock,
        _: u64,
        command: ims::Command<'_>,
    ) -> Result<ims::Receipt, Error> {
        self.0.submit(
            attempt.owner,
            attempt.io_serial.unwrap(),
            now.boot_ns,
            command,
        )
    }
}

fn now() -> Clock {
    let c = n084::clock().unwrap();
    Clock {
        boot_ns: c.boot_ns,
        monotonic_ns: c.monotonic_ns,
    }
}

fn send(
    s: &mut State,
    service: &mut ims::Service,
    owner: Binding,
    request: Request<'_>,
    serial: u64,
    io_serial: u64,
) -> Submission {
    let intent = s.prepare_at(owner, serial, now(), request).unwrap();
    let route = s.pending().unwrap().route;
    let permit = Permit {
        owner,
        serial,
        io_serial,
        route,
    };
    s.submit_at(intent, permit, now(), &mut Adapter(service))
        .unwrap()
}

fn main() {
    let mut pair = synthetic::Pair::new();
    pair.online();
    let mut s = State::new();
    let [a, b] = pair.owners;
    for owner in [a, b] {
        s.bind_at(owner, 0, now()).unwrap();
    }
    let policy = Policy {
        present: true,
        enabled: true,
        connected: true,
        act: Some(33),
        ..Policy::default()
    };
    let reg = Registration::from_service(&pair.service, a, policy).unwrap();
    assert!(Registration::from_service(&pair.service, b, policy).is_none());
    let _u = s.refresh_ims(a, now(), &pair.service, policy).unwrap();
    // Pair::online already consumed and verified the worker Ready notice.
    // Reconstruct that one notice from its checked synthetic policy.
    assert!(pair.t[0].has("ussi"));
    let ready = ims::Notice {
        binding: a,
        serial: None,
        operation: None,
        kind: ims::NoticeKind::Ussi(UssiEvent::Ready {
            cookie: 9,
            mode: Mode::Online,
        }),
    };
    let _u = s.ims_notice_at(reg.epoch, now(), ready).unwrap();
    let t = (now().monotonic_ns / 1_000_000) as u32;
    s.boundary(a, 0, t).unwrap();
    let submission = send(
        &mut s,
        &mut pair.service,
        a,
        Request::Initiate("*00#"),
        1,
        110,
    );
    assert!(matches!(submission, Submission::Pending(_)));
    let _u = s.receipt_at(a, 110, now(), Outcome::Confirmed).unwrap();
    let rows = format!("1 {t} ipc0 8001/2 0c08012481\n2 {t} ipc0 0c08/3 050f00\n");
    let completed = s.poll_at(now(), Ok(rows.as_bytes()));
    assert_eq!(
        completed.changes[0].1.completed.as_ref().unwrap().result,
        Err(Failure::Unsupported)
    );
    assert!(s.ussi_selected() && s.owner().is_none());
    s.ussi_token(a, 20).unwrap();
    let submission = send(
        &mut s,
        &mut pair.service,
        a,
        Request::Initiate("*00#"),
        2,
        114,
    );
    let Submission::Resolved {
        attempt,
        update,
        fault,
    } = submission
    else {
        panic!()
    };
    assert_eq!(fault, None);
    assert!(attempt.pipe_serial.is_some() && update.completed.is_none() && s.bound(a));
    let submission = send(&mut s, &mut pair.service, a, Request::Cancel, 3, 121);
    let Submission::Resolved { update, fault, .. } = submission else {
        panic!()
    };
    assert_eq!(fault, None);
    assert_eq!(update.completed.unwrap().result, Err(Failure::Cancelled));
    assert_eq!(update.cancel_reply.unwrap().result, Ok(()));
    pair.until(|p| p.t[0].has("ussi-121"));
    assert!(!pair.t[1].has("ussi-121"));
    assert!(s.uncertain().is_none() && s.owner().is_none());
    pair.finish();
    println!("OFFLINE_PASS paired_workers=2 ussi_start=1 ussi_cancel=1 other_sim_writes=0");
}
