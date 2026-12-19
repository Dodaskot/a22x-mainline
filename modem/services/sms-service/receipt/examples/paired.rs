//! Test-only synthetic records. No transport, filesystem or owner discovery.
#![forbid(unsafe_code)]
use a22x_sms_receipt::*;
use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::Write;
use std::io::{self, BufRead};

fn number<T: std::str::FromStr>(field: &str) -> T {
    field.parse().ok().expect("invalid synthetic fixture")
}
fn unhex(data: &str) -> Vec<u8> {
    (0..data.len())
        .step_by(2)
        .map(|p| u8::from_str_radix(&data[p..p + 2], 16).unwrap())
        .collect()
}
fn token(n: &str) -> Token {
    thread_local! {static TOKENS:std::cell::RefCell<HashMap<String,Token>>=Default::default();}
    TOKENS.with(|store| {
        store
            .borrow_mut()
            .entry(n.into())
            .or_insert_with(|| Shared::new(()))
            .clone()
    })
}

struct Feed<'a> {
    proof: Shared<Receipt>,
    fault: &'a str,
    reads: Cell<u32>,
}
impl Feed<'_> {
    fn changed(&self, which: &str) -> bool {
        if self.fault != which {
            return false;
        }
        let n = self.reads.get();
        self.reads.set(n + 1);
        n != 0
    }
}
impl Source for Feed<'_> {
    fn receipt(&self) -> Option<Shared<Receipt>> {
        Some(if self.changed("race-receipt") {
            Shared::new((*self.proof).clone())
        } else {
            self.proof.clone()
        })
    }
    fn completed(&self) -> Option<Shared<Capture>> {
        Some(if self.fault == "race-capture" {
            Shared::new((*self.proof.capture).clone())
        } else {
            self.proof.capture.clone()
        })
    }
    fn owners(&self) -> Option<Shared<Leases>> {
        Some(if self.changed("race-owners") {
            Shared::new((*self.proof.leases).clone())
        } else {
            self.proof.leases.clone()
        })
    }
    fn parts(&self) -> Option<Shared<Parts>> {
        Some(if self.changed("race-parts") {
            Shared::new((*self.proof.decoded).clone())
        } else {
            self.proof.decoded.clone()
        })
    }
    fn baseline(&self) -> u64 {
        if self.fault == "floor" {
            1
        } else {
            0
        }
    }
}
impl Witness for Feed<'_> {
    fn matches(&self, _: &Shared<Transfer>) -> bool {
        self.fault != "authority"
    }
    fn excluded(&self, a: u64, b: u64, mask: u8) -> bool {
        self.fault == "excluded" && a == 1 && b == 3 && mask == 1
    }
    fn sender(&self, s: &str) -> Option<Token> {
        (s == "00" && self.fault != "sender").then(|| token("sender"))
    }
}

struct Record {
    arrival: Shared<Arrival>,
    part: Shared<Part>,
    unit: Shared<Unit>,
}
struct Trial {
    ctx: Context,
    leases: Shared<Leases>,
    records: HashMap<String, Record>,
    confirmed: Option<Confirmed>,
    old: Option<Materialized>,
}

impl Trial {
    fn new(row: &[&str]) -> Self {
        let lease = |channel| {
            Shared::new(Lease {
                channel,
                run_ns: 7,
                epoch: 1,
                boundary: 2,
                first: 3,
            })
        };
        let secondary_only = row[1] == "1";
        let ctx = Context {
            lease: lease(195),
            mask: number(row[2]),
            floor: number(row[3]),
            secondary_only,
        };
        let primary = (!secondary_only).then(|| lease(193));
        let leases = Shared::new([primary, Some(ctx.lease.clone())]);
        Self {
            ctx,
            leases,
            records: HashMap::new(),
            confirmed: None,
            old: None,
        }
    }

    fn record(&mut self, row: &[&str]) {
        let [_, name, slot, id, series, copy, reference, total, index, pid, dcs, ports, ticket, count, packet, fault] =
            *row
        else {
            panic!()
        };
        let lease = self.leases[number::<usize>(slot)].clone().unwrap();
        let same = || Shared::new(*lease);
        let arrival = Shared::new(Arrival {
            token: token(id),
            lease: if fault == "lease" {
                same()
            } else {
                lease.clone()
            },
            owner_epoch: if fault == "arrival-epoch" { 2 } else { 1 },
            series: token(series),
            equivalent: token(copy),
        });
        let part = Shared::new(Part {
            token: if fault == "token" {
                token("other")
            } else {
                token(id)
            },
            lease: if matches!(fault, "lease" | "part-lease") {
                same()
            } else {
                lease.clone()
            },
            owner_epoch: if fault == "part-epoch" { 2 } else { 1 },
            sender: token("sender"),
            group: (reference != "-").then(|| (number(reference), number(total), number(index))),
            pid: number(pid),
            dcs: number(dcs),
            has_ports: ports == "1",
        });
        let unit = Shared::new(Unit {
            token: if fault == "unit-token" {
                token("other")
            } else {
                token(id)
            },
            origin: Origin {
                lease: *lease,
                count: number(count),
                owner_epoch: if fault == "origin-epoch" { 2 } else { 1 },
            },
            ticket: number(ticket),
            packet: unhex(packet),
        });
        self.records.insert(
            name.into(),
            Record {
                arrival,
                part,
                unit,
            },
        );
    }
    fn cut(&mut self, row: &[&str]) -> Result<String, Error> {
        let [_, revision, mask, ids, a, b, first, second, fault] = *row else {
            panic!()
        };
        let records: Vec<_> = ids
            .split(',')
            .filter(|id| *id != "-")
            .map(|id| &self.records[id])
            .collect();
        let deliveries = [first, second].map(|lane| {
            lane.split(';')
                .filter(|s| *s != "-")
                .map(|group| group.split(',').map(token).collect::<Vec<_>>())
                .collect::<Vec<_>>()
        });
        let markers = std::array::from_fn(|i| {
            let count = number([a, b][i]);
            (count != 0).then(|| Origin {
                lease: **self.leases[i].as_ref().unwrap(),
                count,
                owner_epoch: if fault == "marker" { 2 } else { 1 },
            })
        });
        let rows = (1..=deliveries[1].len())
            .map(|n| {
                Shared::new(Completed {
                    lease: self.ctx.lease.clone(),
                    ordinal: if fault == "row-ordinal" { 0 } else { n as u64 },
                })
            })
            .collect();
        let batch = Shared::new(Capture {
            source: token("source"),
            lease: self.ctx.lease.clone(),
            event: 3,
            revision: number(revision),
            rows,
        });
        let leases = if fault == "new-owners" {
            Shared::new((*self.leases).clone())
        } else {
            self.leases.clone()
        };
        let proof = if fault == "same" {
            self.confirmed.as_ref().unwrap().receipt().clone()
        } else {
            Shared::new(Receipt {
                capture: batch.clone(),
                leases,
                owner_epoch: if fault == "owner" { 0 } else { 1 },
                markers,
                arrivals: records.iter().map(|r| r.arrival.clone()).collect(),
                decoded: Shared::new(records.iter().map(|r| r.part.clone()).collect()),
                deliveries,
                mask: number(mask),
            })
        };
        let batch = if fault == "same" {
            proof.capture.clone()
        } else {
            batch
        };
        let feed = Feed {
            proof: proof.clone(),
            fault,
            reads: Cell::new(0),
        };
        let checked = confirm(&self.ctx, &feed, &batch, self.confirmed.as_ref())?;
        let transfer = Shared::new(Transfer {
            receipt: if fault == "transfer" {
                Shared::new((*proof).clone())
            } else {
                proof
            },
            units: records
                .iter()
                .map(|r| {
                    if fault == "new-units" {
                        Shared::new((*r.unit).clone())
                    } else {
                        r.unit.clone()
                    }
                })
                .collect(),
        });
        let Ok(next) = materialize(&checked, &transfer, self.old.as_ref(), &feed) else {
            return Ok("unmatched".into());
        };
        let mut result = String::from("accepted");
        for msg in &next.pending {
            assert_eq!(msg.number, "00");
            assert_eq!(msg.timestamp, "2026-12-15T12:34:56+00:00");
            let p = msg.staged();
            assert!(p.data.is_empty());
            write!(
                result,
                " {}:{},{},{},{},,{},{},{},{},{},{},{},{},{},{},{},{}",
                msg.slot as u8,
                p.state,
                p.pdu_type,
                p.number,
                p.text,
                p.smsc,
                p.validity.0,
                p.validity.1,
                p.class,
                p.teleservice_id,
                p.service_category,
                u8::from(p.delivery_report_request),
                p.message_reference,
                p.timestamp,
                p.discharge_timestamp,
                p.delivery_state,
                p.storage
            )
            .unwrap();
        }
        self.confirmed = Some(checked);
        self.old = Some(next);
        Ok(result)
    }
}
fn main() {
    let mut trial = None;
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let row: Vec<_> = line.split_ascii_whitespace().collect();
        match row[0] {
            "begin" => trial = Some(Trial::new(&row)),
            "record" => trial.as_mut().unwrap().record(&row),
            "cut" => println!(
                "{}",
                trial
                    .as_mut()
                    .unwrap()
                    .cut(&row)
                    .unwrap_or_else(|_| "rejected".into())
            ),
            _ => panic!(),
        }
    }
}
