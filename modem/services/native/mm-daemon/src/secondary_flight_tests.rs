//! D18 AutomaticSecond.emit, via the admitted Normal path only. Inspection
//! owns the reads and the final check. No fixture supplies a flight grant.
use super::*;
use a22x_n084_io::{Command, Delivery, Io, Power};
use a22x_profile_service::Evidence;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;

const OWNER: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const PEER: PrimaryWitness = PrimaryWitness {
    owner: Binding {
        slot: Slot::One,
        generation: 2,
    },
    event: 3,
};
const READY: &[u8] = b"version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=0 epoch=1 events=2 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Normal,
    BusyAfterReserve,
    Expired,
    WrongTarget,
    Truncated(u8),
    LostReceipt,
}

struct Fixture {
    case: Case,
    now: u64,
    pending: Option<Query>,
    claimed: Vec<(u64, Option<u64>)>,
    issued: Vec<u8>,
    reserved: u64,
    finished: u64,
    reads: usize,
    bytes: Vec<u8>,
}

impl Port for Fixture {
    type Record = u64;

    fn observe(&mut self, writing: bool) -> Result<Tick> {
        let current = Observation::parse(READY)?;
        let evidence = Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            query_idle: true,
            objects: true,
            idle: !(writing && self.reserved == 4 && self.case == Case::BusyAfterReserve),
            mms_idle: true,
            port_ready: true,
            observed_generation: Some(8),
            line_generation: Some(8),
            registration_count: Some(0),
            lost: Some(0),
            crosscheck: Some(current),
            wake_offset_ns: Some(0),
            quiet_since_monotonic_ns: Some(10_000_000_000),
            ..Default::default()
        };
        Ok(Tick {
            snapshot: Snapshot { current, evidence },
            now: Clocks {
                boottime_ns: self.now,
                monotonic_ns: self.now,
            },
            epoch: 9,
            owner: OWNER,
            primary: PEER,
        })
    }

    fn claim(&mut self, key: (u64, Option<u64>)) -> Result<()> {
        assert!(!self.claimed.contains(&key));
        self.claimed.push(key);
        Ok(())
    }

    fn receive(&mut self) -> Result<Vec<u8>> {
        let q = self.pending.take().unwrap();
        let op = q.op().unwrap();
        self.reads += 1;
        let (en, reg, act) = if op == 1 { (1, -1, -1) } else { (-1, 1, 255) };
        let mut row = format!(
            "version=1 channel=195 run_ns=8000000 epoch=1 card_event=2 issued={} op={op} \
             phase=2 observed={} enabled={en} reg={reg} act={act} fenced=0\n",
            q.issued_ns,
            q.issued_ns + 1
        )
        .into_bytes();
        if self.case == Case::Truncated(op) {
            row.truncate(row.len() - 2);
        }
        Ok(row)
    }

    fn reserve(&mut self) -> Result<u64> {
        assert_eq!(self.reserved, self.finished);
        self.reserved += 1;
        Ok(self.reserved)
    }

    fn finish(&mut self, record: u64, cmd: Option<Secondary>) -> Result<bool> {
        self.finished += 1;
        assert_eq!((record, self.finished), (self.reserved, self.reserved));
        let (grant, event) = match cmd {
            None => return Ok(false),
            Some(Secondary::Inspect(r, _)) => {
                self.issued.push(r.query.op().unwrap());
                assert!(self.pending.replace(r.query).is_none());
                return Ok(true);
            }
            Some(Secondary::Normal(g, event)) => (g, event),
        };
        assert_eq!(self.claimed, [(8_000_000, Some(1)), (8_000_000, None)]);
        assert_eq!(record, 4);
        assert_eq!(grant.binding, OWNER);
        assert_eq!((grant.owner_epoch, grant.generation), (9, 8));
        assert_eq!(grant.key, event.key());
        assert_eq!(grant.observed_at_ns, self.now);
        self.issued.push(0);

        // Capture the real n084 encoder and its deadline check in a new,
        // private regular file. The journal fixture has no device endpoint.
        let (_journal, root) = crate::transport::Transport::interface_fixture(OWNER);
        let create = |name: &str| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(root.join(name))
                .unwrap()
        };
        let file = create("frame");
        let target = if self.case == Case::WrongTarget {
            create("foreign")
        } else {
            file.try_clone().unwrap()
        };
        let mut io = Io::new(create("lease"), file)?;
        io.bind(grant.binding)?;
        let deadline = grant.observed_at_ns + 100_000_000;
        let now = if self.case == Case::Expired {
            deadline
        } else {
            self.now + 1
        };
        let sent = io.submit_on(
            grant.binding,
            record,
            now,
            deadline,
            target,
            Command::Radio(Power::On),
        );
        self.bytes = fs::read(root.join("frame")).unwrap();
        if self.case == Case::WrongTarget {
            assert_eq!(sent, Err(Error::Stale));
            assert!(fs::read(root.join("foreign")).unwrap().is_empty());
            return Ok(false);
        }
        if self.case == Case::Expired {
            assert_eq!(sent, Err(Error::Timeout));
            return Ok(false);
        }
        assert_eq!(sent, Ok(Delivery::Written));
        if self.case == Case::LostReceipt {
            // A complete local frame does not establish the journal outcome.
            return Err(Error::Timeout);
        }
        Ok(true)
    }

    fn check(&mut self) -> Result<()> {
        Ok(())
    }
}

fn exercise(case: Case, expected: Result<bool>) -> Fixture {
    let mut port = Fixture {
        case,
        now: 30_000_000_000,
        pending: None,
        claimed: vec![],
        issued: vec![],
        reserved: 0,
        finished: 0,
        reads: 0,
        bytes: vec![],
    };
    let first = port.observe(true).unwrap();
    let line = Line {
        selection: first.snapshot.current.key(),
        last: Some(first.snapshot.current),
        closed: false,
        contact: false,
        spent: false,
        dormant: None,
    };
    let contact = Contact::first(OWNER, Some(PEER), 9, first.now, first.snapshot, line).unwrap();
    let mut normal = Normal::default();
    let mut job = Inspection::open(&mut port, line, contact, 11, false).unwrap();
    let mut result = Ok(true);
    for _ in 0..3 {
        port.now += 60_000_001;
        result = job.advance(&mut port, &mut normal);
        if result != Ok(true) {
            break;
        }
    }
    assert_eq!(result, expected);
    assert!(job.pending.is_none() && port.pending.is_none());
    assert_eq!(port.reserved, port.finished);
    let before = (port.reserved, port.finished, port.reads);
    // A late duplicate wake cannot read another result or reserve a write.
    assert_eq!(job.advance(&mut port, &mut normal), Err(Error::Stale));
    assert_eq!((port.reserved, port.finished, port.reads), before);
    port
}

#[test]
fn normal_emits_the_exact_secondary_frame_once_even_if_local_receipt_is_lost() {
    for (case, expected) in [
        (Case::Normal, Ok(false)),
        (Case::LostReceipt, Err(Error::Aborted)),
    ] {
        let port = exercise(case, expected);
        assert_eq!(port.issued, [3, 2, 1, 0]);
        assert_eq!(port.bytes, b"raw1 0107010202");
    }
}

#[test]
fn late_busy_expiry_or_foreign_descriptor_stops_before_writing() {
    for (case, cause) in [
        (Case::BusyAfterReserve, Error::Stale),
        (Case::Expired, Error::Rejected),
        (Case::WrongTarget, Error::Rejected),
    ] {
        let port = exercise(case, Err(cause));
        assert_eq!(port.finished, 4);
        assert_eq!(port.issued.contains(&0), case != Case::BusyAfterReserve);
        assert!(port.bytes.is_empty());
    }
}

#[test]
fn truncated_inspection_neither_reissues_nor_advances_to_normal() {
    for (i, op) in [3, 2, 1].into_iter().enumerate() {
        let port = exercise(Case::Truncated(op), Err(Error::Protocol));
        assert_eq!(port.claimed, [(8_000_000, Some(1))]);
        assert_eq!(port.issued, [3, 2, 1][..=i]);
        assert_eq!(port.reads, i + 1);
        assert!(port.bytes.is_empty());
    }
}
