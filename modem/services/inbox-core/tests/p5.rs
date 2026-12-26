//! P5: status reports, dispositions, SMSC, SIM SMS, IMS readiness. Synthetic only.
use a22x_inbox_core::{
    centre::{Centre, Centres, Right},
    disposition::{classify, message_class, Kind, Replacements},
    ims_ready::{combine, submission, Ready, Submission, Tracker},
    report::*,
    sim_sms::{self, SimWrite, Status},
    *,
};

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const ONE2: Binding = Binding {
    slot: Slot::One,
    generation: 2,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const NUM: &str = "+4917012345678";
const S: u64 = 1_000_000_000;

fn bcd(n: &str) -> Vec<u8> {
    let d: Vec<u8> = n
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| b - b'0')
        .collect();
    d.chunks(2)
        .map(|c| c[0] | c.get(1).map_or(0xf0, |h| h << 4))
        .collect()
}

fn wrap(tpdu: Vec<u8>) -> Vec<u8> {
    let mut f = vec![2, 0, 0, 0, 0, 0, 0];
    f.extend(tpdu);
    f[5] = (f.len() - 6) as u8;
    f
}

fn status_report(mr: u8, to: &str, st: u8) -> Vec<u8> {
    let d = to.trim_start_matches('+');
    let mut t = vec![0x06, mr, d.len() as u8, 0x91];
    t.extend(bcd(d));
    t.extend([0x62, 0x21, 0x51, 0x21, 0x43, 0x65, 0x8a]);
    t.extend([0x62, 0x21, 0x51, 0x21, 0x44, 0x65, 0x8a]);
    t.push(st);
    wrap(t)
}

fn deliver(pid: u8, dcs: u8, text: &str) -> Decoded {
    let mut t = vec![0x00, 3, 0x91, 0x00, 0xf1, pid, dcs];
    t.extend([0x62, 0x21, 0x51, 0x21, 0x43, 0x65, 0x8a]);
    let body: Vec<u8> = text.bytes().collect();
    t.push(body.len() as u8);
    t.extend(body);
    // 8-bit data DCS in tests below keeps the septet packer out of the way.
    decode(&wrap(t)).unwrap().unwrap()
}

fn rep(mr: u8, to: &str, st: u8) -> Report {
    decode_report(&status_report(mr, to, st)).unwrap().unwrap()
}

fn ledger() -> Ledger {
    let mut l = Ledger::default();
    l.bind(ONE).unwrap();
    l.bind(TWO).unwrap();
    l
}

#[test]
fn status_report_is_not_a_deliver_and_deliver_is_not_a_report() {
    // The lost-report cause: decode() answers Ok(None) for MTI=2.
    assert!(decode(&status_report(7, NUM, 0)).unwrap().is_none());
    assert!(decode_report(&status_report(7, NUM, 0)).unwrap().is_some());
    let d = wrap(vec![
        0, 3, 0x91, 0, 0xf1, 0, 0xf4, 0x62, 0x21, 0x51, 0x21, 0x43, 0x65, 0x8a, 1, b'a',
    ]);
    assert!(decode_report(&d).unwrap().is_none());
    let mut cut = status_report(7, NUM, 0);
    cut.truncate(cut.len() - 3);
    cut[5] = (cut.len() - 6) as u8;
    assert!(decode_report(&cut).is_err());
}

#[test]
fn submitted_is_not_delivered_until_a_matching_report() {
    let mut l = ledger();
    l.submitted(ONE, 1, NUM, &[Some(9)], 0, None).unwrap();
    assert_eq!(l.summary(ONE, 1), Some(Summary::Submitted));
    let v = l.report(ONE, S, &rep(9, NUM, 0));
    assert_eq!(
        v,
        Verdict::Update {
            id: 1,
            summary: Summary::Delivered,
            mm_state: 0
        }
    );
    assert_eq!(l.report(ONE, 2 * S, &rep(9, NUM, 0)), Verdict::Duplicate);
}

#[test]
fn intermediate_status_keeps_waiting_and_final_still_lands() {
    let mut l = ledger();
    l.submitted(ONE, 1, NUM, &[Some(9)], 0, None).unwrap();
    let v = l.report(ONE, S, &rep(9, NUM, 0x20));
    assert_eq!(
        v,
        Verdict::Update {
            id: 1,
            summary: Summary::InProgress,
            mm_state: 0x20
        }
    );
    let v = l.report(ONE, 2 * S, &rep(9, NUM, 0x00));
    assert!(matches!(
        v,
        Verdict::Update {
            summary: Summary::Delivered,
            ..
        }
    ));
    // 0x01 forwarded-unconfirmed is never "delivered".
    l.submitted(ONE, 2, NUM, &[Some(10)], 0, None).unwrap();
    assert!(matches!(
        l.report(ONE, S, &rep(10, NUM, 0x01)),
        Verdict::Update {
            summary: Summary::InProgress,
            ..
        }
    ));
    // Failure ranges.
    for st in [0x40u8, 0x46, 0x60] {
        let mut l = ledger();
        l.submitted(ONE, 3, NUM, &[Some(11)], 0, None).unwrap();
        assert!(matches!(
            l.report(ONE, S, &rep(11, NUM, st)),
            Verdict::Update {
                summary: Summary::Failed,
                ..
            }
        ));
    }
    // Reserved value claims nothing.
    let mut l = ledger();
    l.submitted(ONE, 4, NUM, &[Some(12)], 0, None).unwrap();
    assert_eq!(l.report(ONE, S, &rep(12, NUM, 0x0a)), Verdict::Unmatched);
    assert_eq!(l.summary(ONE, 4), Some(Summary::Submitted));
    assert_eq!(mm_delivery_state(0x0a), 0x100);
}

#[test]
fn reused_reference_never_marks_the_older_message_delivered() {
    let mut l = ledger();
    l.submitted(ONE, 1, NUM, &[Some(5)], 0, None).unwrap();
    l.submitted(ONE, 2, NUM, &[Some(5)], 10 * S, None).unwrap();
    let v = l.report(ONE, 11 * S, &rep(5, NUM, 0));
    assert_eq!(
        v,
        Verdict::Update {
            id: 2,
            summary: Summary::Delivered,
            mm_state: 0
        }
    );
    assert_eq!(l.summary(ONE, 1), Some(Summary::Submitted));
}

#[test]
fn reference_zero_without_proof_and_wrong_recipient_or_lane_do_not_match() {
    let mut l = ledger();
    l.submitted(ONE, 1, NUM, &[None], 0, None).unwrap();
    assert_eq!(l.report(ONE, S, &rep(0, NUM, 0)), Verdict::Unmatched);
    l.submitted(ONE, 2, NUM, &[Some(0)], 0, None).unwrap();
    assert_eq!(
        l.report(ONE, S, &rep(0, "+4915199999999", 0)),
        Verdict::Unmatched
    );
    assert_eq!(l.report(TWO, S, &rep(0, NUM, 0)), Verdict::Unmatched);
    assert!(matches!(
        l.report(ONE, S, &rep(0, NUM, 0)),
        Verdict::Update { id: 2, .. }
    ));
}

#[test]
fn late_report_after_card_change_is_dropped_and_creates_nothing() {
    let mut l = ledger();
    l.submitted(ONE, 1, NUM, &[Some(3)], 0, None).unwrap();
    l.bind(ONE2).unwrap();
    assert_eq!(l.report(ONE, S, &rep(3, NUM, 0)), Verdict::Stale);
    assert_eq!(l.report(ONE2, S, &rep(3, NUM, 0)), Verdict::Unmatched);
    assert_eq!(l.summary(ONE, 1), None);
    // Interrupted lane is fenced until a higher generation binds.
    l.interrupt(ONE2);
    assert_eq!(l.report(ONE2, S, &rep(3, NUM, 0)), Verdict::Stale);
    assert!(l.bind(ONE2).is_err());
}

#[test]
fn composite_message_needs_every_part_and_one_failure_wins() {
    let mut l = ledger();
    l.submitted(ONE, 1, NUM, &[Some(20), Some(21), Some(22)], 0, None)
        .unwrap();
    l.report(ONE, S, &rep(20, NUM, 0));
    // First part delivered: the message is not yet delivered.
    assert_eq!(l.summary(ONE, 1), Some(Summary::Submitted));
    l.report(ONE, S, &rep(21, NUM, 0));
    assert!(matches!(
        l.report(ONE, S, &rep(22, NUM, 0)),
        Verdict::Update {
            summary: Summary::Delivered,
            ..
        }
    ));
    let mut l = ledger();
    l.submitted(ONE, 2, NUM, &[Some(30), Some(31)], 0, None)
        .unwrap();
    l.report(ONE, S, &rep(30, NUM, 0x41));
    l.report(ONE, S, &rep(31, NUM, 0));
    assert_eq!(l.summary(ONE, 2), Some(Summary::Failed));
}

#[test]
fn validity_elapsing_is_lapsed_not_delivered_and_a_late_report_still_lands() {
    let mut l = ledger();
    l.submitted(ONE, 1, NUM, &[Some(8)], 0, Some(60)).unwrap();
    assert!(l.expire(30 * S).is_empty());
    assert_eq!(l.expire(61 * S), vec![1]);
    assert!(l.expire(62 * S).is_empty());
    assert_eq!(l.summary(ONE, 1), Some(Summary::Lapsed));
    let v = l.report(ONE, 100 * S, &rep(8, NUM, 0x46));
    assert!(matches!(
        v,
        Verdict::Update {
            summary: Summary::Failed,
            mm_state: 0x46,
            ..
        }
    ));
    // Nothing matches after the retention window.
    l.submitted(ONE, 2, NUM, &[Some(9)], 0, None).unwrap();
    assert_eq!(
        l.report(ONE, RETAIN_NS + S, &rep(9, NUM, 0)),
        Verdict::Unmatched
    );
}

#[test]
fn address_matching_is_country_neutral() {
    assert!(same_address("+49 170 1234567", "+491701234567"));
    assert!(same_address("01701234567", "+491701234567"));
    assert!(!same_address("12345", "+4912345"));
    assert!(!same_address("", ""));
    assert!(!same_address("+4917012345678", "+4917012345679"));
}

#[test]
fn classes_type0_and_replace() {
    assert_eq!(message_class(0x00), None);
    assert_eq!(message_class(0x10), Some(0));
    assert_eq!(message_class(0x11), Some(1));
    assert_eq!(message_class(0x12), Some(2));
    assert_eq!(message_class(0xf3), Some(3));
    assert_eq!(message_class(0xc0), None);
    assert_eq!(message_class(0x40), None);
    assert_eq!(message_class(0x13), Some(3));
    let c0 = classify(&deliver(0, 0x14, "x"));
    assert_eq!((c0.kind, c0.show, c0.store), (Kind::Flash, true, false));
    let c1 = classify(&deliver(0, 0x15, "x"));
    assert_eq!((c1.kind, c1.show, c1.store), (Kind::Normal, true, true));
    let c2 = classify(&deliver(0, 0xf6, "x"));
    assert_eq!(c2.kind, Kind::SimStore);
    let c3 = classify(&deliver(0, 0xf7, "x"));
    assert_eq!((c3.kind, c3.show, c3.store), (Kind::Terminal, false, false));
    let t0 = classify(&deliver(0x40, 0, "x"));
    assert_eq!(
        (t0.kind, t0.show, t0.store, t0.replace),
        (Kind::Silent, false, false, None)
    );
}

#[test]
fn replace_by_pid_and_sender_not_by_text() {
    let mut r = Replacements::default();
    let a = deliver(0x41, 0xf4, "one");
    let b = deliver(0x41, 0xf4, "completely different");
    let other_pid = deliver(0x42, 0xf4, "one");
    assert_eq!(r.insert(ONE, &a, 1).unwrap(), None);
    assert_eq!(r.insert(ONE, &other_pid, 2).unwrap(), None);
    assert_eq!(r.insert(TWO, &b, 3).unwrap(), None);
    assert_eq!(r.insert(ONE, &b, 4).unwrap(), Some(1));
    assert_eq!(r.insert(ONE, &deliver(0, 0xf4, "n"), 5).unwrap(), None);
    r.retire(ONE);
    assert_eq!(r.insert(ONE, &b, 6).unwrap(), None);
}

#[test]
fn centre_read_is_separate_from_change_and_never_inherited() {
    let mut c = Centres::default();
    let right = Right::granted_by_user();
    assert!(c.plan_change(ONE, "+491710000", &right).is_err());
    assert!(c.get(ONE) == Centre::Unknown);
    c.observe(ONE, Some("+491760000")).unwrap();
    assert!(c.get(ONE) == Centre::Known("+491760000".into()));
    assert!(c.get(TWO) == Centre::Unknown);
    assert!(c.get(ONE2) == Centre::Unknown);
    assert!(c.plan_change(ONE, "+491760000", &right).is_err());
    assert!(c.plan_change(ONE, "12ab", &right).is_err());
    assert_eq!(
        c.plan_change(ONE, "+491710000", &right).unwrap().number,
        "+491710000"
    );
    c.observe(ONE, None).unwrap();
    assert!(c.get(ONE) == Centre::Unknown);
}

fn record(status: u8, pdu: &[u8]) -> Vec<u8> {
    let mut r = vec![status, 0];
    r.extend(pdu);
    r.resize(sim_sms::RECORD, 0xff);
    r
}

#[derive(Default)]
struct Card(Vec<u8>);
impl SimWrite for Card {
    fn erase(&mut self, _: Binding, i: u8) -> Result<(), Error> {
        self.0.push(i);
        Ok(())
    }
}

#[test]
fn sim_sms_view_copy_and_guarded_delete() {
    let rx = [
        0x00, 3, 0x91, 0x00, 0xf1, 0, 0xf4, 0x62, 0x21, 0x51, 0x21, 0x43, 0x65, 0x8a, 2, b'h', b'i',
    ];
    let recs = [
        record(1, &rx),
        record(0, &[]),
        record(5, &[0x01, 0x00]),
        record(3, &[0xff; 4]),
    ];
    let refs: Vec<&[u8]> = recs.iter().map(Vec::as_slice).collect();
    let items = sim_sms::view(&refs);
    assert_eq!(items.iter().map(|i| i.index).collect::<Vec<_>>(), [1, 3, 4]);
    assert_eq!(items[1].status, Status::Sent);
    assert!(sim_sms::copy_to_phone(&items[0]).is_some());
    assert!(sim_sms::copy_to_phone(&items[1]).is_none());
    assert!(sim_sms::copy_to_phone(&items[2]).is_none());
    assert!(sim_sms::parse(1, &[0; 10]).is_err());
    let mut card = Card::default();
    let plan = sim_sms::plan_delete(ONE, &items[0]).unwrap();
    assert!(plan.execute(false, &mut card).is_err());
    assert!(card.0.is_empty());
    sim_sms::plan_delete(ONE, &items[0])
        .unwrap()
        .execute(true, &mut card)
        .unwrap();
    assert_eq!(card.0, [1]);
}

#[test]
fn ims_readiness_ignores_voice_and_data_and_flags_conflicts() {
    assert_eq!(combine(None, None), Ready::Unknown);
    assert_eq!(combine(Some(true), None), Ready::Unknown);
    assert_eq!(combine(Some(true), Some(true)), Ready::Yes);
    assert_eq!(combine(Some(true), Some(false)), Ready::Conflict);
    assert_eq!(combine(None, Some(false)), Ready::No);
    let mut t = Tracker::default();
    t.event(ONE, true).unwrap();
    t.query(ONE, true).unwrap();
    assert_eq!(t.ready(ONE), Ready::Yes);
    assert_eq!(t.ready(TWO), Ready::Unknown);
    t.network_changed(ONE).unwrap();
    assert_eq!(t.ready(ONE), Ready::Unknown);
    t.query(ONE, true).unwrap();
    assert_eq!(t.ready(ONE2), Ready::Unknown);
    t.query(ONE2, false).unwrap();
    assert!(t.query(ONE, true).is_err());
    assert_eq!(submission(None), Submission::Unknown);
    assert_eq!(submission(Some(true)), Submission::Accepted);
    assert_eq!(submission(Some(false)), Submission::Rejected);
}

#[test]
fn pdu_counter_line_is_rate_limited_and_content_free() {
    let mut log = CountLog::default();
    let mut n = PduCounts::default();
    assert_eq!(log.due(0, 0, n), None, "nothing seen, nothing logged");
    n.status_report = 2;
    n.matched = 1;
    n.unmatched = 1;
    let line = log.due(0, 5 * S, n).unwrap();
    assert_eq!(
        line,
        "a22x-modemd: sms pdus sim1 deliver=0 status_report=2 other=0 matched=1 unmatched=1"
    );
    assert_eq!(log.due(0, 6 * S, n), None, "unchanged");
    n.deliver = 1;
    assert_eq!(log.due(0, 30 * S, n), None, "changed but under a minute");
    assert!(log.due(0, 65 * S, n).unwrap().contains("deliver=1"));
    assert!(log
        .due(
            1,
            66 * S,
            PduCounts {
                other: 1,
                ..Default::default()
            }
        )
        .unwrap()
        .contains("sim2"));
}
