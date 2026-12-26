// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic netlink rows, CID receipts and counting port only.
use super::*;

fn kernel_row(index: u32, ip: Ipv6Addr, created: u32, updated: u32) -> Vec<u8> {
    fn append(row: &mut Vec<u8>, kind: u16, bytes: &[u8]) {
        row.extend_from_slice(&((bytes.len() + 4) as u16).to_ne_bytes());
        row.extend_from_slice(&kind.to_ne_bytes());
        row.extend_from_slice(bytes);
        row.resize(row.len().next_multiple_of(4), 0);
    }
    let link = ip.is_unicast_link_local();
    let mut row = vec![
        libc::AF_INET6 as u8,
        64,
        if link { 128 } else { 0 },
        if link {
            libc::RT_SCOPE_LINK
        } else {
            libc::RT_SCOPE_UNIVERSE
        },
    ];
    row.extend_from_slice(&index.to_ne_bytes());
    append(&mut row, libc::IFA_ADDRESS, &ip.octets());
    append(
        &mut row,
        8,
        &(if link { 128u32 } else { 256u32 }).to_ne_bytes(),
    );
    append(&mut row, 11, &[if link { 3 } else { 2 }]);
    let cache = [u32::MAX, u32::MAX, created, updated]
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect::<Vec<_>>();
    append(&mut row, libc::IFA_CACHEINFO, &cache);
    row
}
fn dump(owner: &Binding, rows: &[&Vec<u8>]) -> Option<Lease> {
    let mut selection = netlink::Selection::default();
    for row in rows {
        selection.inspect(owner, row).unwrap();
    }
    selection.finish()
}
const FIRST:&str="version=1 channel=193 cid=3 ifindex=3 run_ns=1000000 owner=3 epoch=1 card_event=3 opens=1 configs=1 published=1 losses=0 closed_cs=0 act_cs=2700 config_cs=2730 now_cs=3400\n";
const SECOND:&str="version=1 channel=193 cid=3 ifindex=3 run_ns=1000000 owner=3 epoch=1 card_event=3 opens=2 configs=2 published=2 losses=1 closed_cs=4442 act_cs=5102 config_cs=5133 now_cs=5500\n";
const THIRD:&str="version=1 channel=193 cid=3 ifindex=3 run_ns=1000000 owner=3 epoch=1 card_event=3 opens=3 configs=3 published=3 losses=2 closed_cs=47669 act_cs=47820 config_cs=47836 now_cs=50000\n";

#[derive(Default)]
pub(super) struct Evidence {
    receipt: String,
    rows: Vec<Vec<u8>>,
    reads: Cell<usize>,
    interrupt: Option<usize>,
    eagain: usize,
    retired: Vec<Source>,
}

impl Evidence {
    pub(super) fn multiple(&self, owner: &Binding) -> bool {
        let mut selected = netlink::Selection::default();
        for row in &self.rows {
            if selected.inspect(owner, row).is_err() {
                return false;
            }
        }
        selected.multiple
    }
    pub(super) fn capture(&self, owner: &Binding) -> Result<cid3::Snapshot> {
        let result = self.snapshot(owner);
        if self.reads.get() <= self.eagain {
            Err(Fault::ReceiptPending)
        } else {
            result.ok_or(Fault::Invalid)
        }
    }
    fn snapshot(&self, owner: &Binding) -> Option<cid3::Snapshot> {
        self.reads.set(self.reads.get() + 1);
        if self.interrupt == Some(self.reads.get()) || self.reads.get() <= self.eagain {
            return None;
        }
        let v = cid3::Receipt::parse(self.receipt.as_bytes(), owner.iface.index)?;
        let mut rows = cid3::Addresses::default();
        for row in &self.rows {
            rows.read(owner, row).ok()?;
        }
        cid3::Snapshot::new(v, rows, v)
    }
    pub(super) fn retire(&mut self, owner: &Binding, old: Source) -> Option<Lease> {
        self.retired.push(old);
        let before = self.rows.len();
        self.rows.retain(|row| {
            row[4..8] != owner.iface.index.to_ne_bytes() || row[12..28] != old.address.octets()
        });
        assert_eq!(self.rows.len() + 1, before);
        dump(owner, &self.rows.iter().collect::<Vec<_>>())
    }
}
fn local_parent() -> Vec<u8> {
    kernel_row(3, local(3), 2670, 2670)
}
fn old() -> Vec<u8> {
    kernel_row(3, global(1, 3), 3080, 3080)
}
fn new() -> Vec<u8> {
    kernel_row(3, global(2, 3), 5128, 5382)
}
fn extra() -> Vec<u8> {
    kernel_row(3, global(3, 3), 47864, 49196)
}
fn initialize(mode: Mode, receipt: &str) -> (Controller, Fake) {
    with_delay(mode, receipt, 0)
}
fn with_delay(mode: Mode, receipt: &str, eagain: usize) -> (Controller, Fake) {
    let mut c = Controller::new(mode);
    let mut p = Fake::default();
    p.owner.alias =
        Alias::parse(alias_text(local(99), global(4, 4), global(4, 5)).as_bytes()).unwrap();
    p.evidence.receipt = receipt.into();
    p.evidence.eagain = eagain;
    p.evidence.rows = vec![
        local_parent(),
        old(),
        kernel_row(9, local(7), 3300, 3300),
        kernel_row(9, global(9, 7), 3700, 3700),
    ];
    p.lease = dump(&p.owner, &p.evidence.rows.iter().collect::<Vec<_>>());
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.routes.len(), 2);
    (c, p)
}
fn conflict(p: &mut Fake) {
    p.evidence.receipt = SECOND.into();
    p.evidence.rows.push(new());
    p.lease = dump(&p.owner, &p.evidence.rows.iter().collect::<Vec<_>>());
    assert!(p.lease.is_none());
}
fn wait(c: &mut Controller, p: &mut Fake) {
    assert_eq!(c.tick(p), Ok(Waiting));
    assert!(p.routes.is_empty());
}
fn advance(p: &mut Fake, from: &str, to: &str) {
    p.evidence.receipt = p.evidence.receipt.replace(from, to);
}
#[test]
fn gk1_transition_requires_retiring_exact_historic_parent() {
    for changed in [false, true] {
        for flip in [false, true] {
            let (mut c, mut p) = initialize(Mode::Service, FIRST);
            let at = p.log.len();
            let foreign = p.evidence.rows[2..].to_vec();
            conflict(&mut p);
            if changed {
                p.owner.alias =
                    Alias::parse(alias_text(local(98), global(5, 4), global(5, 5)).as_bytes())
                        .unwrap();
            }
            if flip {
                p.evidence.rows.reverse();
            }
            wait(&mut c, &mut p);
            assert_eq!(p.log[at..], [Action::Remove, Action::Remove]);
            advance(&mut p, "5500", "6000");
            assert_eq!(c.tick(&mut p), Ok(Ready));
            assert_eq!(
                p.log[at..],
                [
                    Action::Remove,
                    Action::Remove,
                    Action::Retire,
                    Action::Add(3600),
                    Action::Add(3600)
                ]
            );
            assert_eq!(p.routes.len(), 2);
            assert!(p
                .routes
                .iter()
                .all(|r| r.iface == p.owner.iface && r.source.address == global(2, 3)));
            assert_eq!(p.evidence.retired.len(), 1);
            assert!(p.evidence.retired[0].address == global(1, 3));
            assert!(
                p.evidence.rows.contains(&local_parent())
                    && foreign.iter().all(|row| p.evidence.rows.contains(row))
            );
            let stable = p.log.len();
            let before = p.evidence.reads.get();
            for _ in 0..10 {
                assert_eq!(c.tick(&mut p), Ok(Ready));
            }
            assert_eq!(before, p.evidence.reads.get());
            assert_eq!(p.log.len(), stable);
            p.evidence.rows.push(extra());
            p.evidence.receipt = THIRD.into();
            p.lease = None;
            wait(&mut c, &mut p);
            advance(&mut p, "50000", "50500");
            assert_eq!(c.tick(&mut p), Ok(Ready));
            assert_eq!(p.evidence.retired.len(), 2);
            assert!(p.evidence.retired[1].address == global(2, 3));
            assert!(p.routes.iter().all(|r| r.source.address == global(3, 3)));
            assert!(foreign.iter().all(|row| p.evidence.rows.contains(row)));
        }
    }
}

#[test]
fn no_adoption_or_fallback_for_service_restart_missing_clock_or_other_lane() {
    for mode in [Mode::Service, Mode::Sim2Once] {
        for option in 0..4 {
            let (mut c, mut p) = initialize(mode, if option == 0 { "" } else { FIRST });
            conflict(&mut p);
            if option == 1 {
                c = Controller::new(mode);
                p.routes.clear();
            }
            if option == 2 {
                p.evidence.receipt.clear();
            }
            if option == 3 {
                p.owner.iface.inode += 1;
                p.routes.clear();
            }
            for i in 0..3 {
                let _ = c.tick(&mut p);
                advance(
                    &mut p,
                    &format!("now_cs={}", 5500 + 500 * i),
                    &format!("now_cs={}", 6000 + 500 * i),
                );
                assert!(p.evidence.retired.is_empty());
            }
            if mode == Mode::Sim2Once {
                assert_eq!(p.evidence.reads.get(), 0);
            }
        }
    }
}

#[test]
fn malformed_partial_or_cross_generation_proof_cannot_remove_an_address() {
    for (from, to) in [
        ("version=1", "version=2"),
        ("channel=193", "channel=195"),
        ("cid=3", "cid=6"),
        ("ifindex=3", "ifindex=9"),
        ("run_ns=1000000", "run_ns=1000001"),
        ("owner=3", "owner=4"),
        ("epoch=1", "epoch=2"),
        ("card_event=3", "card_event=4"),
        ("opens=2", "opens=1"),
        ("configs=2", "configs=1"),
        ("published=2", "published=1"),
        ("losses=1", "losses=0"),
        ("closed_cs=4442", "closed_cs=3000"),
        ("closed_cs=4442", "closed_cs=3400"),
        ("act_cs=5102", "act_cs=5128"),
        ("config_cs=5133", "config_cs=5101"),
        ("config_cs=5133", "config_cs=99999"),
        ("now_cs=5500", "now_cs=0"),
        ("now_cs=5500", "now_cs=550000"),
        ("owner=3", "owner=03"),
        ("owner=3", "owner=+3"),
        ("owner=3", "owner=0"),
        ("owner=3", "owner=3 owner=3"),
        ("owner=3", "owner=4294967295"),
        ("run_ns=1000000", "run_ns=18446744073709551615"),
        ("epoch=1", "epoch=0"),
        ("epoch=1", "epoch=4"),
        ("act_cs=5102", "act_cs=4294967296"),
        ("\n", ""),
        ("\n", " x=0\n"),
        ("cid=3", "cid=3 "),
    ] {
        let (mut c, mut p) = initialize(Mode::Service, FIRST);
        conflict(&mut p);
        advance(&mut p, from, to);
        assert!(p.evidence.receipt != SECOND);
        wait(&mut c, &mut p);
        advance(&mut p, "now_cs=5500\n", "now_cs=6000\n");
        wait(&mut c, &mut p);
        assert!(p.evidence.retired.is_empty());
    }
}

#[test]
fn no_tiebreak_for_reused_changed_or_extra_addresses() {
    for case in 0..28 {
        let (mut c, mut p) = initialize(Mode::Service, FIRST);
        conflict(&mut p);
        let rows = &mut p.evidence.rows;
        match case {
            0 => rows[0] = kernel_row(3, local(3), 2671, 2671),
            1 => rows[0] = kernel_row(3, local(9), 2670, 2670),
            2 => rows[1] = kernel_row(3, global(1, 3), 3080, 4442),
            3 => rows[1] = kernel_row(3, global(1, 3), 3080, 5342),
            4 => rows[1] = kernel_row(3, global(1, 3), 3081, 3081),
            5 => rows[1] = kernel_row(3, global(1, 3), 3080, 3079),
            6 => rows[4] = kernel_row(3, global(2, 3), 5102, 5382),
            7 => rows[4] = kernel_row(3, global(2, 7), 5128, 5382),
            8 => rows[4] = kernel_row(3, global(2, 3), 5128, 6001),
            9 => rows[4] = kernel_row(3, global(1, 3), 5128, 5382),
            10 => rows[4] = kernel_row(3, global(2, 3), 5128, 0),
            11 => rows.push(old()),
            12 => rows.push(local_parent()),
            13 => rows.push(kernel_row(3, global(7, 3), 5230, 5382)),
            14 => {
                let mut temp = old();
                temp[2] = 1;
                rows.push(temp);
            }
            15 => rows[4][1] = 128,
            16 => rows[4][2] = 128,
            17 => rows[4][3] = libc::RT_SCOPE_LINK,
            18 => rows[4][32] = 1,
            19 => rows[4][40] = 1,
            20 => rows[4][48] = 1,
            21 => rows[4][52] = 1,
            22 => rows[4].truncate(63),
            23 => rows[0][40] = 2,
            24 => rows[0][3] = libc::RT_SCOPE_UNIVERSE,
            25 => {
                let item = rows[1][36..44].to_vec();
                rows[1].extend(item);
            }
            26 => rows[4][4] = 9,
            27 => rows[1] = kernel_row(3, global(8, 3), 3080, 3080),
            _ => unreachable!(),
        }
        wait(&mut c, &mut p);
        advance(&mut p, "5500", "6000");
        wait(&mut c, &mut p);
        assert!(p.evidence.retired.is_empty(), "case {case}");
    }
}

#[test]
fn two_matching_observations_and_last_read_are_required() {
    for case in 0..8 {
        let (mut c, mut p) = initialize(Mode::Service, FIRST);
        conflict(&mut p);
        wait(&mut c, &mut p);
        if case != 0 {
            advance(&mut p, "5500", "6000");
        }
        match case {
            0 => (),
            1 => p.evidence.interrupt = Some(p.evidence.reads.get() + 1),
            2 => p.evidence.interrupt = Some(p.evidence.reads.get() + 2),
            3 => p.evidence.rows[4] = kernel_row(3, global(2, 3), 5128, 5800),
            4 => p.foreign = Some(global(4, 4)),
            5 => p.evidence.rows[1] = kernel_row(3, global(1, 3), 3080, 5888),
            6 => p.owner.alias = owner(7).alias,
            7 => p.evidence.receipt = THIRD.into(),
            _ => unreachable!(),
        }
        wait(&mut c, &mut p);
        assert!(p.evidence.retired.is_empty());
    }
}

#[test]
fn unknown_prune_or_readback_is_latched_and_never_resent() {
    for case in 0..6 {
        let (mut c, mut p) = initialize(Mode::Service, FIRST);
        conflict(&mut p);
        wait(&mut c, &mut p);
        advance(&mut p, "5500", "6000");
        if case == 5 {
            p.evidence.interrupt = Some(p.evidence.reads.get() + 3);
        } else {
            p.failure = Some((
                p.log.len() + 1,
                [
                    Damage::LostAck,
                    Damage::MissingReadback,
                    Damage::Alias,
                    Damage::Index,
                    Damage::Inode,
                ][case],
            ));
        }
        assert_eq!(c.tick(&mut p), Err(Fault::Unknown));
        assert!(p.routes.is_empty());
        let after = p.log.len();
        for _ in 0..4 {
            assert_eq!(c.tick(&mut p), Err(Fault::Unknown));
            assert_eq!(c.stop(&mut p), Err(Fault::Unknown));
        }
        assert_eq!(after, p.log.len());
        assert_eq!(p.log.iter().filter(|v| **v == Action::Retire).count(), 1);
    }
}

#[test]
fn no_extra_reads_during_missing_or_lone_stale_source_and_error_breaks_pair() {
    let (mut c, mut p) = initialize(Mode::Service, FIRST);
    let at = p.evidence.reads.get();
    p.lease = None;
    let previous = p.evidence.rows.remove(1);
    for _ in 0..100 {
        wait(&mut c, &mut p);
    }
    p.evidence.rows.insert(1, previous);
    p.lease = dump(&p.owner, &p.evidence.rows.iter().collect::<Vec<_>>());
    for _ in 0..100 {
        wait(&mut c, &mut p);
    }
    assert_eq!(p.evidence.reads.get(), at);
    conflict(&mut p);
    wait(&mut c, &mut p);
    p.replace_before = Some(p.reads.get() + 2);
    assert_eq!(c.tick(&mut p), Err(Fault::Stale));
    advance(&mut p, "5500", "6000");
    wait(&mut c, &mut p);
    assert!(p.evidence.retired.is_empty());
    advance(&mut p, "6000", "6500");
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.evidence.retired.len(), 1);
}

#[test]
fn startup_requires_owned_dual_routes_and_previous_confirmed_parent() {
    for which in 0..5 {
        let mut p = Fake::default();
        p.evidence.receipt = FIRST.into();
        p.evidence.rows = vec![
            local_parent(),
            old(),
            kernel_row(9, local(7), 3300, 3300),
            kernel_row(9, global(9, 7), 3700, 3700),
        ];
        p.lease = dump(&p.owner, &p.evidence.rows.iter().collect::<Vec<_>>());
        match which {
            0 => p.owner.alias.as_mut().unwrap().peers[1] = None,
            1 => p.lease.as_mut().unwrap().valid_s = 3600,
            2 => p.evidence.rows[1] = kernel_row(3, global(1, 3), 3081, 3081),
            3 => p.evidence.receipt = SECOND.into(),
            4 => p.evidence.rows.push(new()),
            _ => unreachable!(),
        }
        let mut c = Controller::new(Mode::Service);
        assert_eq!(c.tick(&mut p), Ok(Ready));
        p.evidence.rows.truncate(4);
        p.evidence.rows[1] = old();
        p.owner = owner(1);
        conflict(&mut p);
        wait(&mut c, &mut p);
        advance(&mut p, "5500", "6000");
        wait(&mut c, &mut p);
        assert!(p.evidence.retired.is_empty());
    }
}

#[test]
fn ready_before_open_rechecks_at_most_twice_without_repeating_an_effect() {
    // Primary source created at 30.80, healthy turns at 34, 39 and 44,
    // established loss at 44.42. All timestamps are synthetic.
    for missing in 1..=3 {
        let (mut c, mut p) = with_delay(Mode::Service, FIRST, missing);
        let at = p.log.len();
        for (old, new) in [("3400", "3900"), ("3900", "4400")] {
            advance(&mut p, old, new);
            assert_eq!(c.tick(&mut p), Ok(Ready));
            assert_eq!(p.log.len(), at);
        }
        let attempts = p.evidence.reads.get();
        conflict(&mut p);
        wait(&mut c, &mut p);
        advance(&mut p, "5500", "6000");
        if missing < 3 {
            assert_eq!(c.tick(&mut p), Ok(Ready));
            assert_eq!(p.evidence.retired.len(), 1);
        } else {
            wait(&mut c, &mut p);
            assert!(p.evidence.retired.is_empty());
        }
        assert_eq!(attempts, (missing + 1).min(3));
    }
}

#[test]
fn passive_budget_stops_even_when_reader_remains_unavailable() {
    for (mode, receipt, missing, expected) in [
        (Mode::Service, FIRST, usize::MAX, 3),
        (Mode::Service, "", 0, 1),
        (Mode::Service, "malformed", 0, 1),
        (Mode::Sim2Once, FIRST, usize::MAX, 0),
    ] {
        let (mut c, mut p) = with_delay(mode, receipt, missing);
        let at = p.log.len();
        for _ in 0..100 {
            assert_eq!(c.tick(&mut p), Ok(Ready));
        }
        assert_eq!(p.log.len(), at);
        assert_eq!(p.evidence.reads.get(), expected);
        assert!(p.evidence.retired.is_empty());
    }
}

#[test]
fn no_receipt_retry_across_owner_loss_route_work_or_invalid_sample() {
    for case in 0..6 {
        let (mut c, mut p) = with_delay(Mode::Service, FIRST, 1);
        let at = p.evidence.reads.get();
        match case {
            0 => p.replace_before = Some(p.reads.get() + 2),
            1 => p.owner.alias = owner(7).alias,
            2 => {
                p.routes.pop();
            }
            3 => {
                p.left.insert(p.routes[0].peer, 1);
            }
            4 => p.lease = None,
            5 => p.stopped = true,
            _ => unreachable!(),
        }
        let _ = c.tick(&mut p);
        p.stopped = false;
        for _ in 0..3 {
            let _ = c.tick(&mut p);
        }
        assert_eq!(p.evidence.reads.get(), at, "case {case}");
        conflict(&mut p);
        wait(&mut c, &mut p);
        advance(&mut p, "5500", "6000");
        wait(&mut c, &mut p);
        assert!(p.evidence.retired.is_empty());
    }
}

#[test]
fn a_new_cid_receipt_cannot_establish_the_old_source_after_a_gap() {
    let (mut c, mut p) = with_delay(Mode::Service, FIRST, 1);
    p.evidence.receipt = SECOND.into();
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.evidence.reads.get(), 2);
    p.evidence.receipt = THIRD.into();
    p.evidence.rows.push(extra());
    p.lease = None;
    wait(&mut c, &mut p);
    advance(&mut p, "50000", "50500");
    wait(&mut c, &mut p);
    assert!(p.evidence.retired.is_empty());
}
