//! Optional in-memory, typed service port. Work::request_ussd is CS-only.
//! Never silently route its Unsupported result here.
use super::*;
use crate::support::{A, EPOCH, ONLINE, TOKEN};
use ims::client;
use ussd::{ims, Ports, Request, Submission};

#[derive(Default)]
pub struct Worker {
    client: Option<client::State>,
    pipe: u64,
    pub typed: bool,
}
impl Worker {
    pub fn setup(&mut self, work: &mut Work, typed: bool) -> Result<()> {
        self.typed = typed;
        self.pipe = 2;
        use client::{Grant, Kind, Observation, ResultOf, Ticket};
        let mut c = client::State::new(A, 0).unwrap();
        let registered = ResultOf::Granted(Grant {
            lifetime: 60,
            peer: "2001:db8::2".parse().unwrap(),
            sole_aor: true,
            subscribe: true,
        });
        c.action(A, 0, "1 7 ready 1").unwrap();
        c.action(
            A,
            0,
            "1 7 exchange 1 initial 7200 9000000000 2001:db8::1 2001:db8::2 -",
        )
        .unwrap();
        for (serial, kind, result) in [
            (1, Kind::Initial, registered),
            (2, Kind::Confirm, ResultOf::Confirmed),
        ] {
            if serial == 2 {
                c.action(A, 0, "1 7 subscribe 1").unwrap();
                c.action(A, 0, "1 7 confirm 2 8000000000").unwrap();
            }
            c.observe(
                A,
                serial,
                0,
                Observation::Complete {
                    ticket: Ticket {
                        owner: A,
                        serial,
                        kind,
                    },
                    result,
                },
                |line| Ok(line.len()),
            )
            .unwrap();
        }
        c.action(A, 0, "1 7 registered 1").unwrap();
        c.legacy(A, 0, "registered").unwrap();
        assert!(c.registered());
        self.client = Some(c);
        let u = work.ussd.registration_at(
            A,
            clocks()?,
            Some(ussd::Registration {
                owner: A,
                epoch: EPOCH,
                availability: ONLINE,
            }),
        )?;
        work.ussd_update(A, u);
        self.event(work, "ready 0000000000000001 online")
    }
    pub fn event(&mut self, work: &mut Work, detail: &str) -> Result<()> {
        let now = clocks()?;
        let line = format!("ussi {detail}");
        let Some(e) = self
            .client
            .as_mut()
            .unwrap()
            .legacy(A, now.boot_ns, &line)?
        else {
            return Ok(());
        };
        let ims::EventKind::Ussi(value) = e.kind else {
            panic!("unexpected family")
        };
        let serial = e.serial.map(|pipe| {
            let a = work.ussd.active().unwrap();
            assert_eq!(a.pipe_serial, Some(pipe));
            a.io_serial.unwrap()
        });
        let update = work
            .ussd
            .ims_notice_at(EPOCH, now, crate::support::notice(serial, value))?;
        assert!(update.cleanup.is_none());
        work.ussd_update(A, update);
        Ok(())
    }
    pub fn admit(&mut self, work: &mut Work, serial: u64, action: &Op) -> Result<Admission> {
        assert!(self.typed && work.ussd.ussi_selected());
        let request = match action {
            Op::Initiate(v) => Request::Initiate(v),
            Op::Respond(v) => Request::Respond(v),
            Op::Cancel => Request::Cancel,
            _ => panic!(),
        };
        let now = clocks()?;
        assert!(!work.ussd.needs_boundary(A, &request));
        let intent = work.ussd.prepare_mm(A, serial, now, request, false, true)?;
        assert!(matches!(intent.action, ussd::Action::Ussi(_)));
        let ticket = work.ussd.pending().unwrap();
        let marker = work.io()?.reserve_op(A, serial, 0, crate::transport::OpKind::Ussd)?;
        let grant = crate::support::permit(ticket, marker.tag);
        let Submission::Resolved {
            attempt,
            update,
            fault,
        } = work.ussd.submit_at(intent, grant, now, self)?
        else {
            panic!()
        };
        assert!(fault.is_none() && work.ussd.uncertain().is_none());
        assert_eq!(attempt.io_serial, Some(marker.tag));
        assert_eq!(attempt.pipe_serial, Some(self.pipe));
        work.ussd_update(A, update);
        work.io()?.settle(marker)?;
        Ok(Admission::Await(serial))
    }
    pub fn token(&self, work: &mut Work) -> Result<()> {
        work.ussd.ussi_token(A, TOKEN)
    }
}
impl Ports for Worker {
    fn n084(
        &mut self,
        _: ussd::Attempt,
        _: ussd::Clock,
        _: u64,
        _: ussd::n084::Command<'_>,
    ) -> Result<Delivery> {
        panic!("typed IMS port cannot retry via CS")
    }
    fn ims(
        &mut self,
        a: ussd::Attempt,
        now: ussd::Clock,
        deadline_ns: u64,
        command: ims::Command<'_>,
    ) -> Result<ims::Receipt> {
        assert!(
            a.owner == A && now.boot_ns < deadline_ns && matches!(command, ims::Command::Ussi(_))
        );
        self.pipe += 1;
        let delivery =
            self.client
                .as_mut()
                .unwrap()
                .send(A, self.pipe, now.boot_ns, command, |line| {
                    mark(format!("ims:{}", hex(line.strip_suffix(b"\n").unwrap())));
                    Ok(line.len())
                })?;
        Ok(ims::Receipt {
            key: ims::Key {
                binding: A,
                serial: self.pipe,
            },
            serial: a.io_serial,
            delivery,
        })
    }
}
