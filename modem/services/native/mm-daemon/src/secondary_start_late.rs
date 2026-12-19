//! A delayed owner and an independent synthetic inspection. None of the
//! scripted replies are inferred from READY or from a missing CS/PS event.
use super::*;
use a22x_profile_service::{Diagnosis, Evidence, Gate, Registration};

const RUN: u64 = 8_000_000;
const FIRST: u64 = 685_000_000_000;
const LATE: u64 = 1_527_000_000_000;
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

fn at(ns: u64) -> Clocks {
    Clocks {
        boottime_ns: ns,
        monotonic_ns: ns,
    }
}

fn snapshot() -> Snapshot {
    let current = Observation::parse(b"version=2 run_ns=8000000 channel=195 boundary=3 card_event=5 cs_event=0 ps_event=0 epoch=3 events=5 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n").unwrap();
    Snapshot {
        current,
        evidence: Evidence {
            current_line: true,
            same_bus_owned: true,
            no_flight: true,
            awake: true,
            idle: true,
            objects: true,
            query_idle: true,
            mms_idle: true,
            port_ready: true,
            observed_generation: Some(8),
            line_generation: Some(8),
            registration_count: Some(0),
            lost: Some(0),
            crosscheck: Some(current),
            ..Default::default()
        },
    }
}

#[derive(Clone, Copy)]
enum Failure {
    Check,
    LostPeer,
    Settlement,
}

struct Deferred {
    failure: Failure,
    now: u64,
    reserved: usize,
    settled: Vec<Option<u8>>,
    claims: Vec<(u64, Option<u64>)>,
    pending: Option<Query>,
}

impl Port for Deferred {
    type Record = usize;
    fn switched(&self) -> bool {
        self.claims.iter().any(|(_, epoch)| epoch.is_none())
    }
    fn observe(&mut self, writing: bool) -> Result<Tick> {
        let mut primary = PEER;
        if writing && self.reserved == 4 {
            match self.failure {
                Failure::Check => return Err(Error::Aborted),
                Failure::LostPeer | Failure::Settlement => primary.owner.generation += 1,
            }
        }
        Ok(Tick {
            primary,
            owner: OWNER,
            epoch: 3,
            now: at(self.now),
            snapshot: snapshot(),
        })
    }

    fn claim(&mut self, token: (u64, Option<u64>)) -> Result<()> {
        assert!(!self.claims.contains(&token));
        self.claims.push(token);
        Ok(())
    }

    fn receive(&mut self) -> Result<Vec<u8>> {
        let q = self.pending.take().unwrap();
        let op = q.op().unwrap();
        let (en, reg, act) = if op == 1 { (0, -1, -1) } else { (-1, 1, 255) };
        Ok(format!("version=1 channel=195 run_ns={RUN} epoch=3 card_event=5 issued={} op={op} phase=2 observed={} enabled={en} reg={reg} act={act} fenced=0\n", q.issued_ns, q.issued_ns + 1).into_bytes())
    }

    fn reserve(&mut self) -> Result<usize> {
        assert_eq!(self.reserved, self.settled.len());
        self.reserved += 1;
        Ok(self.reserved)
    }

    fn finish(&mut self, record: usize, cmd: Option<Secondary>) -> Result<bool> {
        assert_eq!(record, self.settled.len() + 1);
        match cmd {
            Some(Secondary::Inspect(r, _)) => {
                assert!(self.pending.replace(r.query).is_none());
                self.settled.push(r.query.op());
                Ok(true)
            }
            Some(Secondary::Normal(..)) => panic!("a failed final check cannot send Normal"),
            None => {
                self.settled.push(None);
                if matches!(self.failure, Failure::Settlement) {
                    return Err(Error::Stale);
                }
                Ok(false)
            }
        }
    }

    fn check(&mut self) -> Result<()> {
        Ok(())
    }
}

#[test]
fn late_peer_and_failed_final_check_settle_once_without_normal() {
    for fault in [Failure::Check, Failure::LostPeer, Failure::Settlement] {
        let (mut startup, mut service) = Startup::configured().unwrap();
        let mut primary = Primary::default();
        let _ = service.bind(OWNER).unwrap();
        let mut s = snapshot();
        let key = s.current.key();
        let waiting = primary
            .advance_secondary(&mut service, OWNER, at(FIRST), Some(s))
            .unwrap();
        assert!(waiting.after.track.is_none() && waiting.profile.ticket.is_none());
        let quiet = at(FIRST + 2_000_000_000);
        let early = primary
            .advance_secondary(&mut service, OWNER, quiet, Some(s))
            .unwrap();
        let line = primary.secondary_line(&service).unwrap();
        let first = early.after.track.unwrap();
        assert_eq!(
            service.why(OWNER, key, quiet, first, false),
            Diagnosis::Reason(Gate::PrimaryQuery)
        );
        assert!(Contact::first(OWNER, None, 3, quiet, first, line).is_none());
        assert!(!startup.busy() && startup.spent.is_none());

        // The peer is now available. The card and both domains have stayed
        // unchanged. There is still no HOME or registration to publish.
        s.evidence.primary_query_done = true;
        let late = primary
            .advance_secondary(&mut service, OWNER, at(LATE), Some(s))
            .unwrap();
        let line = primary.secondary_line(&service).unwrap();
        let seen = late.after.track.unwrap();
        assert_eq!(
            service.why(OWNER, key, at(LATE), seen, false),
            Diagnosis::Reason(Gate::Reg1)
        );
        assert!(late.profile.ticket.is_none() && service.home().is_none());
        let contact = Contact::first(OWNER, Some(PEER), 3, at(LATE), seen, line).unwrap();
        let mut port = Deferred {
            failure: fault,
            now: LATE,
            reserved: 0,
            settled: vec![],
            claims: vec![],
            pending: None,
        };
        let mut job = Inspection::open(&mut port, line, contact, 11, false).unwrap();
        contact
            .report(&mut primary, &service, Settings::Started)
            .unwrap();
        for _ in 0..2 {
            port.now += 60_000_001;
            assert!(job
                .poll(
                    at(port.now),
                    &mut port,
                    &mut startup.normal,
                    &mut primary,
                    &service
                )
                .unwrap());
        }
        port.now += 60_000_001;
        let terminal = job.poll(
            at(port.now),
            &mut port,
            &mut startup.normal,
            &mut primary,
            &service,
        );
        if matches!(fault, Failure::LostPeer) {
            assert_eq!(terminal, Ok(false));
        } else {
            assert_eq!(terminal, Err(Error::Aborted));
        }
        assert!(job.start.into_facility().is_none());
        assert_eq!(port.claims, [(RUN, Some(3)), (RUN, None)]);
        assert_eq!(port.settled, [Some(3), Some(2), Some(1), None]);
        assert_eq!(port.reserved, 4);
        assert!(primary.secondary_line(&service).unwrap().closed);
        assert_eq!(service.registration(), Registration::Wait);
        assert!(service.pending().is_none() && service.home().is_none());
    }
}
