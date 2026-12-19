// SPDX-License-Identifier: GPL-2.0-or-later
//! One equipment identity query per new registration (ims.py
//! equipment_instance). Every step returns at once. The caller comes back
//! after TICK_NS, so no wait blocks the scheduler.
use crate::{
    agent::{Clock, Modem, Query},
    secret::Sensitive,
    Fault,
};
use a22x_ims_worker::session::{
    equipment_quiet, EquipmentError, QuietSource, QuietWindow, RadioGeneration, Terminal,
};

pub(crate) const TICK_NS: u64 = 10_000_000;
const LIMIT_NS: u64 = 1_000_000_000;

/// Fixed labels only. The value itself is never part of an observation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Equipment {
    Ready,
    Recovered,
    Occupied,
    Changed,
    Late,
    Invalid,
    Ambiguous,
    Unconfirmed,
    Unsupported,
    Unavailable,
}

impl Equipment {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Recovered => "recovered",
            Self::Occupied => "occupied",
            Self::Changed => "changed",
            Self::Late => "late",
            Self::Invalid => "invalid",
            Self::Ambiguous => "ambiguous",
            Self::Unconfirmed => "unconfirmed",
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
        }
    }
}

struct Sample<'a, M: ?Sized> {
    modem: &'a mut M,
    clock: Clock,
    before: u64,
}

impl<M: Modem + ?Sized> QuietSource for Sample<'_, M> {
    fn radio(&mut self) -> Result<RadioGeneration, EquipmentError> {
        self.modem.radio()
    }
    fn boot_ns(&mut self) -> u64 {
        self.clock.boot_ns
    }
    fn mono_ns(&mut self) -> u64 {
        self.clock.mono_ns
    }
    fn terminal(&mut self) -> Result<Terminal, EquipmentError> {
        let r = self
            .modem
            .equipment()
            .map_err(|_| EquipmentError::Unavailable)?;
        Ok(Terminal {
            unchanged: r.id == self.before,
            phase: r.phase.into(),
            empty: r.digits.is_none(),
        })
    }
}

#[derive(Clone, Copy)]
struct Query1 {
    before: u64,
    phase: u8,
    started_ns: u64,
    radio: Option<RadioGeneration>,
}

enum Step {
    Start,
    Quiet {
        before: u64,
        window: Option<QuietWindow>,
        until_ns: u64,
    },
    Submit(Query1),
    Wait {
        query: Query1,
        advanced: bool,
    },
}

pub(crate) struct Reader(Step);

pub(crate) enum Progress {
    Until(u64),
    Done(Equipment, Option<Sensitive>),
}

impl Reader {
    pub(crate) fn new() -> Self {
        Self(Step::Start)
    }

    pub(crate) fn poll<M: Modem + ?Sized>(&mut self, modem: &mut M, clock: Clock) -> Progress {
        let now = clock.boot_ns;
        loop {
            match &mut self.0 {
                Step::Start => {
                    let receipt = match modem.equipment() {
                        Ok(r) => r,
                        Err(Fault::Missing) => return done(Equipment::Unsupported),
                        Err(_) => return done(Equipment::Unavailable),
                    };
                    let before = receipt.id;
                    let query = Query1 {
                        before,
                        phase: receipt.phase,
                        started_ns: now,
                        radio: None,
                    };
                    self.0 = match receipt.phase {
                        4 if before < u64::MAX => {
                            let mut source = Sample {
                                modem,
                                clock,
                                before,
                            };
                            let Some(window) = equipment_quiet(&mut source) else {
                                return done(Equipment::Occupied);
                            };
                            Step::Quiet {
                                before,
                                window: Some(window),
                                until_ns: now.saturating_add(QuietWindow::WAIT_NS),
                            }
                        }
                        0 | 3 | 6 => Step::Submit(query),
                        _ => return done(Equipment::Occupied),
                    };
                }
                Step::Quiet {
                    before,
                    window,
                    until_ns,
                } => {
                    if now < *until_ns {
                        return Progress::Until(*until_ns);
                    }
                    let (before, Some(window)) = (*before, window.take()) else {
                        return done(Equipment::Changed);
                    };
                    let mut source = Sample {
                        modem,
                        clock,
                        before,
                    };
                    let Ok(Some(radio)) = window.finish(&mut source) else {
                        return done(Equipment::Changed);
                    };
                    self.0 = Step::Submit(Query1 {
                        before,
                        phase: 4,
                        started_ns: now,
                        radio: Some(radio),
                    });
                }
                Step::Submit(query) => match modem.submit(&Query::Equipment) {
                    Ok(true) => {
                        self.0 = Step::Wait {
                            query: Query1 {
                                started_ns: now,
                                ..*query
                            },
                            advanced: false,
                        };
                        return Progress::Until(now.saturating_add(TICK_NS));
                    }
                    // Another command is still on its way to the modem.
                    Ok(false) if now.saturating_sub(query.started_ns) < LIMIT_NS => {
                        return Progress::Until(now.saturating_add(TICK_NS))
                    }
                    _ => return done(Equipment::Unavailable),
                },
                Step::Wait { query, advanced } => {
                    let Ok(r) = modem.equipment() else {
                        return done(Equipment::Unavailable);
                    };
                    if now.saturating_sub(query.started_ns) >= LIMIT_NS {
                        return done(Equipment::Late);
                    }
                    let next = r.id == query.before + 1;
                    if let Some(digits) = r.digits.filter(|_| next) {
                        if digits.starts_with(b"00000000") {
                            return done(Equipment::Invalid);
                        }
                        let Some(radio) = query.radio else {
                            return Progress::Done(Equipment::Ready, Some(digits));
                        };
                        if modem.radio() != Ok(radio) {
                            return done(Equipment::Changed);
                        }
                        return Progress::Done(Equipment::Recovered, Some(digits));
                    }
                    // Until the modem worker publishes this command, the old
                    // terminal receipt is still visible. Only wait on that
                    // exact receipt. A new ambiguous result is final.
                    *advanced |= next;
                    let pending = if next {
                        matches!(r.phase, 1 | 5)
                    } else {
                        !*advanced && (r.id, r.phase) == (query.before, query.phase)
                    };
                    return if pending {
                        Progress::Until(now.saturating_add(TICK_NS))
                    } else if next && r.phase == 4 {
                        done(Equipment::Ambiguous)
                    } else {
                        done(Equipment::Unconfirmed)
                    };
                }
            }
        }
    }
}

fn done(result: Equipment) -> Progress {
    Progress::Done(result, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agent::Reply, identity::Receipt};
    use std::collections::VecDeque;

    const SECOND: u64 = 1_000_000_000;

    fn radio(events: u32) -> RadioGeneration {
        a22x_ims_worker::session::equipment_radio(
            Some(&format!(
                "SIM1 READY events={events} latest=READY query=NONE"
            )),
            || {
                Some(
                    "blocked=0 stop=0 finished=0 error=0 registered=8 act=33 state=2 pdn=5 \
                     t_first=1 t_cfg=2 t_up=3",
                )
            },
        )
        .unwrap()
    }

    #[derive(Default)]
    struct Script {
        receipts: VecDeque<Result<&'static str, Fault>>,
        radios: VecDeque<Option<u32>>,
        busy: u32,
        sent: u32,
        lost: bool,
    }

    impl Modem for Script {
        fn submit(&mut self, query: &Query<'_>) -> Result<bool, Fault> {
            assert!(matches!(query, Query::Equipment));
            if self.lost {
                return Err(Fault::Lost);
            }
            if self.busy > 0 {
                self.busy -= 1;
                return Ok(false);
            }
            self.sent += 1;
            Ok(true)
        }
        fn reply(&mut self, _: Reply) -> Option<Sensitive> {
            None
        }
        fn equipment(&mut self) -> Result<Receipt, Fault> {
            // The last receipt remains visible, as it does in the module.
            let next = if self.receipts.len() > 1 {
                self.receipts.pop_front()
            } else {
                self.receipts.front().copied()
            };
            next.unwrap_or(Err(Fault::Lost))
                .and_then(|s| Receipt::parse(s.as_bytes()).map_err(|_| Fault::Lost))
        }
        fn radio(&mut self) -> Result<RadioGeneration, EquipmentError> {
            self.radios
                .pop_front()
                .flatten()
                .map(radio)
                .ok_or(EquipmentError::Unstable)
        }
    }

    fn run(mut script: Script) -> (Equipment, Option<String>, Script, u64) {
        let mut reader = Reader::new();
        let mut now = SECOND;
        for _ in 0..1000 {
            let clock = Clock {
                boot_ns: now,
                mono_ns: now,
            };
            match reader.poll(&mut script, clock) {
                Progress::Until(t) => {
                    assert!(t > now);
                    now = t;
                }
                Progress::Done(e, v) => {
                    return (e, v.map(|v| v.text().to_owned()), script, now - SECOND)
                }
            }
        }
        panic!("no bound")
    }

    fn script(list: &[&'static str]) -> Script {
        Script {
            receipts: list.iter().map(|s| Ok(*s)).collect(),
            ..Script::default()
        }
    }

    #[test]
    fn every_result_of_the_python_function() {
        use Equipment::*;
        const OK: &str = "v1 8 2 35000000000001\n";
        for (list, expected) in [
            (&["v1 7 3\n", "v1 7 3\n", "v1 8 1\n", OK][..], Ready),
            (&["v1 0 0\n", "v1 1 2 35000000000001\n"], Ready),
            (&["v1 7 6\n", OK], Ready),
            (&["v1 7 1\n"], Occupied),
            (&["v1 7 5\n"], Occupied),
            (&["v1 7 2 35000000000001\n"], Occupied),
            (&["v1 7 3\n", "v1 8 2 00000000000001\n"], Invalid),
            (&["v1 7 3\n", "v1 8 4\n"], Ambiguous),
            (&["v1 7 3\n", "v1 8 3\n"], Unconfirmed),
            (&["v1 7 3\n", "v1 9 1\n"], Unconfirmed),
            (&["v1 7 3\n", "v1 8 1\n", "v1 7 3\n"], Unconfirmed),
            (&["v1 7 3\n", "v1 8 1\n"], Late),
            (&["v1 7 3\n"], Late),
            (&["broken"], Unavailable),
            (&["v1 7 3\n", "broken"], Unavailable),
        ] {
            let (result, value, _, elapsed) = run(script(list));
            assert_eq!(result, expected, "{list:?}");
            assert_eq!(value.is_some(), expected == Ready);
            assert!(elapsed <= SECOND);
        }
        let missing = Script {
            receipts: [Err(Fault::Missing)].into(),
            ..Script::default()
        };
        assert_eq!(run(missing).0, Unsupported);
        let mut lost = script(&["v1 7 3\n"]);
        lost.lost = true;
        assert_eq!(run(lost).0, Unavailable);
    }

    #[test]
    fn a_busy_port_is_retried_but_never_after_a_second() {
        let mut s = script(&["v1 7 3\n", "v1 8 2 35000000000001\n"]);
        s.busy = 5;
        let (result, _, s, _) = run(s);
        assert_eq!((result, s.sent), (Equipment::Ready, 1));
        let mut s = script(&["v1 7 3\n"]);
        s.busy = u32::MAX;
        let (result, _, s, elapsed) = run(s);
        assert_eq!((result, s.sent), (Equipment::Unavailable, 0));
        assert_eq!(elapsed, SECOND);
    }

    #[test]
    fn an_ambiguous_receipt_needs_an_unchanged_radio_for_five_seconds() {
        use Equipment::*;
        let list = ["v1 7 4\n", "v1 7 4\n", "v1 8 2 35000000000001\n"];
        for (radios, expected, sent) in [
            (vec![Some(1), Some(1), Some(1)], Recovered, 1),
            (vec![Some(1), Some(1), Some(2)], Changed, 1),
            (vec![Some(1), Some(2)], Changed, 0),
            (vec![Some(1), None], Changed, 0),
            (vec![None], Occupied, 0),
        ] {
            let mut s = script(&list);
            s.radios = radios.into();
            let (result, value, s, elapsed) = run(s);
            assert_eq!((result, s.sent), (expected, sent));
            assert_eq!(value.is_some(), expected == Recovered);
            assert_eq!(elapsed >= QuietWindow::WAIT_NS, expected != Occupied);
        }
        let mut s = script(&["v1 7 4\n", "v1 8 4\n"]);
        s.radios = vec![Some(1); 3].into();
        assert_eq!(run(s).0, Changed);
    }
}
