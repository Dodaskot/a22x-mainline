// SPDX-License-Identifier: MIT
//! Synthetic ports only. No credentials, real state files, bus or transport.
use a22x_sim_observation::*;
use std::collections::VecDeque;
use std::num::NonZeroU32;

const HEALTH: Health = Health {
    first_ms: 8,
    blocked: Some(0),
    error: 0,
    stop: 0,
    finished: 0,
};
const OK: &[u8] = b"t_first=8 error=0 stop=0 finished=0 blocked=0";
const READY: &[u8] = b"version=1 epoch=1 events=2 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
const REGISTERED: &[u8] =
    b"version=1 epoch=1 events=3 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33\n";
const PIN:&[u8]=b"version=2 run_ns=8000000 channel=195 boundary=1 card_event=1 cs_event=0 ps_event=0 epoch=1 events=2 status=PIN_REQUIRED cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
const INDEPENDENT:&[u8]=b"SIM1 READY events=2 latest=READY query=NOT_SENT\nSIM2 PIN_REQUIRED events=3 latest=PIN_REQUIRED query=NOT_SENT\n";

#[derive(Default)]
struct Input {
    rows: VecDeque<&'static [u8]>,
    calls: u8,
}
impl Input {
    fn append(&mut self, row: &'static [u8]) {
        self.rows.extend([row, OK]);
    }
    fn bracket(&mut self) {
        self.append(PIN);
        self.rows.push_back(INDEPENDENT);
        self.append(PIN);
    }
}
impl Source for Input {
    fn read(&mut self, node: Node, dst: &mut [u8]) -> Result<Option<usize>, Fault> {
        assert_eq!(dst.len(), if node == Node::Guard { 4097 } else { 513 });
        let row = self.rows.pop_front().unwrap();
        dst[..row.len()].copy_from_slice(row);
        Ok(Some(row.len()))
    }
}

#[derive(Default)]
struct Events {
    handles: u32,
    fail: u32,
    fail_removed: bool,
    log: Vec<String>,
}
impl Publisher for Events {
    fn register(
        &mut self,
        bus: u64,
        i: &Interface,
        xml: &str,
        _layers: Layers,
    ) -> Result<NonZeroU32, Error> {
        assert_eq!(bus, 1);
        assert!(xml.contains("access=\"read\""));
        self.handles += 1;
        self.log.push(format!("+{}", i.name));
        if self.handles == self.fail {
            return Err(Error::Rejected);
        }
        Ok(NonZeroU32::new(self.handles).unwrap())
    }
    fn unregister(&mut self, bus: u64, id: NonZeroU32) {
        assert_eq!(bus, 1);
        self.log.push(format!("-{id}"));
    }
    fn emit(&mut self, _: u64, signal: Signal<'_>) -> Result<(), Error> {
        match signal {
            Signal::Added(interfaces) => {
                assert_eq!(interfaces.len(), 2);
                assert!(interfaces.iter().all(|i| i.path == MODEM2));
                self.log.push("added".into());
            }
            Signal::Removed(interfaces) => {
                assert_eq!(interfaces, [MM_MODEM, MM_3GPP]);
                self.log.push("removed".into());
                if self.fail_removed {
                    return Err(Error::Rejected);
                }
            }
            Signal::Changed {
                name, properties, ..
            } => {
                let fields = properties.iter().map(|p| p.0).collect::<Vec<_>>().join(",");
                self.log.push(format!("{name}/{fields}"));
            }
            Signal::StateChanged {
                before,
                after,
                reason,
            } => self.log.push(format!("{before}>{after}/{reason}")),
        }
        Ok(())
    }
    fn has_authority(&self) -> bool {
        true
    }
    fn withdraw_authority(&mut self) {
        self.log.push("revoke".into());
    }
    fn owns_preparation(&self) -> bool {
        true
    }
    fn cancel_preparation(&mut self) {
        self.log.push("cancel".into());
    }
    fn warning(&mut self) {
        self.log.push("warning".into());
    }
}

#[test]
fn card_errors_remain_distinguishable_but_neither_grants_service() {
    for name in ["INSIDE_PF_ERROR", "CARD_ERROR"] {
        let row=format!("SIM1 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\nSIM2 {name} events=8 latest=INIT_COMPLETE query=NOT_SENT\n");
        let exact = slot2_card_exact(row.as_bytes()).unwrap();
        assert_eq!(exact.label(), name);
        assert_eq!(exact.sample().status, Status::Error);
        assert!(Objects::for_sample(exact.sample()).interfaces().is_empty());
    }
}

#[test]
fn ordered_deltas_and_revocation_survive_a_lost_signal() {
    let mut sc = Sidecar::legacy("v1").unwrap();
    let mut sink = Events::default();
    let mut feed = Input::default();
    feed.append(READY);
    feed.append(REGISTERED);
    sc.poll(1, HEALTH, &mut feed, &mut sink);
    assert_eq!(
        sc.get(MODEM2, MM_MODEM, "Ports"),
        Some(Value::Empty("a(su)"))
    );
    assert_eq!(sc.get(SIM2, MM_SIM, "SimIdentifier"), Some(Value::Text("")));
    assert_eq!(
        sink.log,
        [
            format!("+{MM_SIM}"),
            format!("+{MM_MODEM}"),
            format!("+{MM_3GPP}"),
            "added".into()
        ]
    );
    sc.poll(1, HEALTH, &mut feed, &mut sink);
    assert_eq!(
        sink.log[4..],
        [
            format!("{MM_MODEM}/State,AccessTechnologies"),
            format!("{MM_3GPP}/RegistrationState"),
            format!("{MM_SIM}/Active"),
            "0>8/0".into()
        ]
    );
    sink.fail_removed = true;
    assert_eq!(sc.interrupt(&mut sink), Err(Error::Rejected));
    assert_eq!(
        sink.log[8..],
        ["-3", "-2", "-1", "removed", "cancel", "revoke"]
    );
    assert!(!sc.output().published());
    assert_eq!(sc.get(MODEM2, MM_MODEM, "State"), None);
    assert!(sc.interrupt(&mut sink).is_ok());
    assert_eq!(sink.log.len(), 14);
}

#[test]
fn partial_registration_unwinds_without_announcement() {
    let mut sc = Sidecar::legacy("v1").unwrap();
    let mut sink = Events {
        fail: 3,
        ..Default::default()
    };
    let mut feed = Input::default();
    feed.append(READY);
    sc.poll(1, HEALTH, &mut feed, &mut sink);
    assert_eq!(sink.log[3..], ["-2", "-1", "warning"]);
    assert!(!sc.output().published());
    assert!(sc.warned());
}

#[test]
fn generation_guard_checks_all_fields_and_never_wraps() {
    assert_eq!(guard(OK, true), Ok(Some(8)));
    assert_eq!(
        guard(b"t_first=0x8 error=0 finished=0 stop=0", false),
        Ok(Some(8))
    );
    assert_eq!(
        guard(b"t_first=0x8 error=0 finished=0 stop=0", true),
        Ok(None)
    );
    assert_eq!(
        guard(
            b"t_first=8 error=0 error=0 finished=0 stop=0 blocked=0",
            true
        ),
        Ok(None)
    );
    assert_eq!(
        guard(
            b"t_first=4294967304 error=0 finished=0 stop=0 blocked=0",
            true
        ),
        Ok(None)
    );
    assert_eq!(guard(&[255], true), Err(Fault::InvalidText));
    assert_eq!(guard(b"t_first=008", true), Err(Fault::InvalidNumber));
    assert_eq!(guard(&[b'a'; 4097], true), Ok(None));
}

impl Desktop for Input {
    fn peer(&mut self, _: &str) -> Result<Peer, Error> {
        Ok(Peer { uid: 7, pid: 8 })
    }
    fn active_session(&mut self) -> Result<String, Error> {
        Ok("test1".into())
    }
    fn session(&mut self, _: &str) -> Result<String, Error> {
        Ok("Active=yes\nRemote=no\nUser=7\nType=wayland\nLockedHint=no\nSeat=seat0".into())
    }
    fn owner(&mut self, _: u32) -> Result<u32, Error> {
        Ok(7)
    }
    fn native_settings(&mut self, _: u32) -> Result<bool, Error> {
        Ok(true)
    }
}
impl LocalPort for Input {
    fn radio_off(&mut self) -> Result<bool, Error> {
        Ok(false)
    }
    fn argument_shape(&mut self) -> Result<ArgumentShape, Error> {
        Ok(ArgumentShape {
            length: 5,
            ascii_digits: true,
        })
    }
    fn receipt(&mut self, _: CardKey) -> Receipt {
        self.calls += 1;
        Receipt::Failed
    }
    fn boottime_ns(&mut self) -> u64 {
        0
    }
}
#[test]
fn uncertain_receipt_is_terminal_even_with_the_same_card() {
    let mut sc = Sidecar::new(Mode::Local, "8000000,1,1");
    let mut sink = Events::default();
    let mut feed = Input::default();
    feed.bracket();
    feed.bracket();
    sc.poll(1, HEALTH, &mut feed, &mut sink);
    let request = Invocation {
        bus: 1,
        path: SIM2,
        interface: MM_SIM,
        method: "SendPin",
        sender: ":fixture",
    };
    assert_eq!(sc.local_decision(request, &mut feed), Decision::Failed);
    assert!(sc.spent());
    assert_eq!(sc.local_decision(request, &mut feed), Decision::WrongState);
    assert_eq!(sc.verify(&mut feed, &mut sink), Decision::Failed);
    assert_eq!(feed.calls, 1);
    assert!(feed.rows.is_empty());
}

#[test]
fn argument_shape_is_independent_of_any_secret() {
    for length in 0..=10 {
        for ascii_digits in [true, false] {
            let shape = ArgumentShape {
                length,
                ascii_digits,
            };
            assert_eq!(shape.valid(), ascii_digits && (4..=8).contains(&length));
        }
    }
}
