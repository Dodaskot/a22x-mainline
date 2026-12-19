//! Synthetic differential harness. This example has no production entry point.
#![forbid(unsafe_code)]
#[path = "oracle/links.rs"]
mod links;
use a22x_ussd_service::*;
use std::io::{self, BufRead, Write};

const A: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 8,
};

struct Case<'a> {
    s: State,
    links: links::Links<'a>,
    replies: Vec<Option<Vec<u8>>>,
    rows: Vec<u8>,
}

fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u16::try_from(bytes.len()).unwrap().to_le_bytes());
    out.extend_from_slice(bytes);
}

impl Case<'_> {
    fn reply(&mut self, serial: u64, result: Result<String, Failure>) {
        let target = &mut self.replies[serial as usize - 1];
        assert!(target.is_none());
        *target = Some(
            match result {
                Ok(value) => format!("O{value}"),
                Err(reason) => format!("E{}", reason.message()),
            }
            .into_bytes(),
        );
    }

    fn apply(&mut self, now: Clock, u: Update) {
        if let Some(c) = u.completed {
            self.reply(c.serial, c.result);
        }
        if let Some(c) = u.cancel_reply {
            self.reply(c.serial, c.result.map(|()| String::new()));
        }
        if let Some(c) = u.cleanup {
            let permit = self.links.permit(self.s.cleanup_due().unwrap());
            let receipt = self.s.cleanup_at(c, permit, now, &mut self.links).unwrap();
            assert_eq!(receipt.outcome, Outcome::Confirmed);
        }
    }

    fn call(&mut self, owner: Binding, now: Clock, req: Request<'_>) {
        if matches!(req, Request::Initiate(_)) && owner == A && self.s.ussi_selected() {
            self.s.ussi_token(A, 2).unwrap();
        }
        if self.s.needs_boundary(owner, &req) {
            let snap = Snapshot::parse(&self.rows).unwrap();
            self.s
                .boundary_snapshot(owner, &snap, Floors::default(), now)
                .unwrap();
        }
        self.replies.push(None);
        let serial = self.replies.len() as u64;
        let intent = match self.s.prepare_mm(owner, serial, now, req, false, true) {
            Ok(i) => i,
            Err(Error::InvalidArgs) => {
                self.replies[serial as usize - 1] =
                    Some(b"EInvalid USSD text or dial string".to_vec());
                return;
            }
            Err(_) => panic!("unexpected rejected input"),
        };
        if matches!(intent.action, Action::Noop) {
            self.reply(serial, Ok(String::new()));
            return;
        }
        let permit = self.links.permit(self.s.pending().unwrap());
        let u = match self
            .s
            .submit_at(intent, permit, now, &mut self.links)
            .unwrap()
        {
            Submission::Resolved {
                fault: None,
                update,
                ..
            } => update,
            Submission::Pending(a) => self
                .s
                .receipt_at(owner, a.io_serial.unwrap(), now, Outcome::Confirmed)
                .unwrap(),
            _ => panic!("transport failed"),
        };
        self.apply(now, u);
    }

    fn step(&mut self, owner: Binding, now: Clock, action: &str) {
        let (op, value) = action.split_at(1);
        match op {
            "I" => self.call(owner, now, Request::Initiate(value)),
            "R" => self.call(owner, now, Request::Respond(value)),
            "C" => self.call(owner, now, Request::Cancel),
            "B" => self.call(if owner == A { B } else { A }, now, Request::Cancel),
            "S" => {
                self.rows.extend_from_slice(value.as_bytes());
                self.rows.push(b'\n');
                let batch = self.s.poll_at(now, Ok(&self.rows));
                assert_eq!(batch.fault, None);
                for (_, u) in batch.changes {
                    self.apply(now, u)
                }
            }
            "T" => {
                let u = self.s.tick(now).unwrap();
                self.apply(now, u);
            }
            "A" | "E" => {
                if op == "A" {
                    self.links.online();
                    let reg = Registration {
                        owner: A,
                        epoch: 1,
                        availability: Availability {
                            registered: true,
                            worker_available: true,
                            connected: true,
                            switching: false,
                            act: Some(33),
                            in_call: false,
                        },
                    };
                    let u = self.s.registration_at(A, now, Some(reg)).unwrap();
                    self.apply(now, u);
                }
                if let Some(n) = self.links.notice(now, value, self.s.active()) {
                    let u = self.s.ims_notice_at(1, now, n).unwrap();
                    self.apply(now, u);
                }
            }
            "L" => {
                let u = self.s.registration_at(A, now, None).unwrap();
                self.apply(now, u);
            }
            "X" => {
                let u = self.s.interrupt_at(owner, now).unwrap();
                self.apply(now, u);
            }
            _ => panic!("unknown test action"),
        }
    }

    fn snapshot(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.s.ussi_selected()));
        for owner in [A, B] {
            let p = self.s.properties(owner.slot);
            out.push(p.state.mm() as u8);
            out.push(u8::from(self.s.bound(owner)));
            field(out, p.network_request.as_bytes());
            field(out, p.network_notification.as_bytes());
        }
        out.push(self.replies.len() as u8);
        for r in &self.replies {
            field(out, r.as_deref().unwrap_or_default());
        }
        out.push(self.links.writes.len() as u8);
        for w in &self.links.writes {
            field(out, w);
        }
    }
}

fn main() {
    let mut fixture = links::Fixture::new();
    let mut output = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        assert!(line.len() <= 16_384);
        let mut fields = line.split('\t');
        let owner = match fields.next() {
            Some("0") => A,
            Some("1") => B,
            _ => panic!("unknown slot"),
        };
        let mut case = Case {
            s: State::new(),
            links: fixture.links(),
            replies: vec![],
            rows: vec![],
        };
        for id in [A, B] {
            case.s.bind_at(id, 0, Clock::default()).unwrap();
        }
        let mut result = vec![];
        for (i, step) in fields.enumerate() {
            assert!(i < 16);
            let (time, action) = step.split_once(':').unwrap();
            let ms = time.parse::<u64>().unwrap();
            assert!(ms < 1_000_000);
            case.step(owner, (ms * 1_000_000).into(), action);
            case.snapshot(&mut result);
        }
        output
            .write_all(&u32::try_from(result.len()).unwrap().to_le_bytes())
            .unwrap();
        output.write_all(&result).unwrap();
    }
}
