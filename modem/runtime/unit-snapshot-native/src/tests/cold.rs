// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic PID 1 on an in-memory transport. Never connects to a bus.
use super::*;
use crate::bus::{Transport, UNIT};
use a22x_admission_native::Result;
use std::time::Duration;

struct Queue {
    mock: Mock,
    fault: &'static str,
    job_id: u32,
}

impl Transport for Queue {
    fn exchange(&self, mut m: Message, timeout: Duration) -> Result<Message> {
        m.set_serial(42);
        assert!(!m.get_auto_start());
        let n = self.job_id;
        let object = format!("/org/freedesktop/systemd1/job/{n}");
        let f = self.fault;
        if m.path().as_deref() == Some(&object) {
            assert!(!self.mock.launching);
            assert_eq!(m.destination().as_deref(), Some(OWNER));
            assert_eq!(m.member().as_deref(), Some("Get"));
            assert_eq!(
                m.interface().as_deref(),
                Some("org.freedesktop.DBus.Properties")
            );
            let (iface, field) = m.read2::<&str, &str>().unwrap();
            assert_eq!(iface, "org.freedesktop.systemd1.Job");
            return Ok(match (field, f) {
                ("Id", "disappeared") => return Err("unit-bus-reply"),
                ("Id", "type") => prop(&m, n as u64),
                ("Id", "changed") => prop(&m, n + 1),
                ("Id", _) => prop(&m, n),
                ("Unit", "name") => prop(&m, (MM, path(STORE))),
                ("Unit", "path") => prop(&m, (STORE, path(OFONO))),
                ("Unit", _) => prop(&m, (STORE, path(STORE))),
                ("JobType", "restart" | "stop" | "reload") => prop(&m, f),
                ("JobType", _) => prop(&m, "start"),
                ("State", "running") => prop(&m, f),
                ("State", _) => prop(&m, "waiting"),
                _ => panic!("unexpected field"),
            });
        }
        if m.path().unwrap() == path(STORE) {
            match m.read2::<&str, &str>().unwrap() {
                (UNIT, "Job") => {
                    let p = if f == "foreign" {
                        path(MM)
                    } else {
                        Path::new(object).unwrap()
                    };
                    return Ok(prop(&m, (n, p)));
                }
                (UNIT, "Conditions") if f == "skipped" => {
                    return Ok(prop(&m, vec![test_row(true)]));
                }
                _ => {}
            }
        }
        self.mock.exchange(m, timeout)
    }
}

fn read(job_id: u32, fault: &'static str) -> Result<Services> {
    let q = Queue {
        mock: Mock {
            launching: fault == "launch",
            ..Mock::default()
        },
        fault,
        job_id,
    };
    let bus = Bus::new(&q);
    Services::read(&bus, &bus.peer()?)
}

#[test]
fn cold_queue_only_allows_an_exact_stable_waiting_start_before_selection() {
    let observed = read(42, "").unwrap();
    assert_eq!(observed.job.0, 42);
    assert!(observed.waiting_start.is_some());
    assert!(observed == read(42, "").unwrap());
    assert!(observed != read(43, "").unwrap());
    assert!(read(0, "").is_err());
    for fault in [
        "launch",
        "disappeared",
        "type",
        "changed",
        "foreign",
        "name",
        "path",
        "restart",
        "stop",
        "reload",
        "running",
        "skipped",
    ] {
        assert!(read(42, fault).is_err(), "{fault}");
    }
}

#[test]
fn cold_review_and_publish_must_bind_the_same_pid1_job() {
    let tree = Tree::populated();
    let sample = |job_id| {
        let queue = Queue {
            mock: Mock::default(),
            fault: "",
            job_id,
        };
        let observed = Snapshot::sample(&Bus::new(&queue), tree.files()).unwrap();
        let m = observed.manager();
        let a = observed.adapter();
        let h = R1Host {
            manager: m,
            adapter: a,
            store: observed.store(),
            condition: observed.condition(),
            prevent_exit: observed.prevent_exit(),
            ..reference::r1(false)
        };
        // The writer's bytes are not pinned (W07/W10): the fixture's inert
        // writer is accepted as it is.
        h.before_selection(m.dispatch_hash, a.ready_hash).unwrap()
    };
    let review = sample(42);
    assert_eq!(review, sample(42));
    assert_ne!(review, sample(43));
}
