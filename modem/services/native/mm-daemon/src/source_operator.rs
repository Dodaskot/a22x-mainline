//! Public operator evidence from n086 channel 193 only. Reports describe
//! failures. Require independent registration and a subsequent report
//! consistent with that same HOME or visited network observation.
use super::{
    clock, healthy_run, primary, state_field, Clock, Node, Radio, Slot, Source, Status, Witness,
};
use a22x_network_core::serving::{Checkpoint, Region};
use a22x_profile_home::{primary_serving_registration, PrimaryRegistration};
use a22x_profile_service::Home;
use a22x_telephony::subscription::Binding;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Request {
    pub owner: Binding,
    pub epoch: u64,
    pub radio: Radio,
    pub home: Home,
}

// Do not make signal strength or a bearer state part of a registration.
fn registration(mut radio: Radio) -> Radio {
    radio.quality = (0, false);
    radio.modem_state = None;
    radio
}

// sim-card-status events and dual_v1 events are independent counters.
// Match each in its own namespace. Do not equate the two sequence numbers.
fn proof(run: u64, mono: u64, state: &str, dual: &[u8]) -> Option<PrimaryRegistration> {
    let domain = state_field(state, "domain")?.parse().ok()?;
    let act = state_field(state, "act")?.parse().ok()?;
    let code = state_field(state, "state")?.parse().ok()?;
    primary_serving_registration(dual, run, mono, domain, act, code).ok()
}

impl Request {
    fn region(self) -> Option<Region> {
        if !matches!(self.radio.owner, Witness::Primary(n) if (1..u32::MAX).contains(&n))
            || self.radio.card != Status::Ready
            || self.radio.unlock != 1
        {
            return None;
        }
        Region::confirmed(
            Slot::One,
            self.owner,
            self.epoch,
            self.radio.status,
            self.radio.registration,
        )
    }
}

// Only the head and a confirmed public code may outlive the read.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Ring {
    seq: u32,
    ms: u32,
    command: u8,
    code: Option<Home>,
}

fn decimal(word: &str) -> Option<u32> {
    if word.len() > 10
        || !word.bytes().all(|b| b.is_ascii_digit())
        || word.len() > 1 && word.starts_with('0')
    {
        return None;
    }
    word.parse().ok()
}

impl Ring {
    pub(crate) fn parse(home: Home, card: &str, state: &str, bytes: &[u8]) -> Option<Self> {
        let reports = std::str::from_utf8(bytes).ok()?;
        let mut head = Self::default();
        let mut rows = 0;
        let mut payload = "";
        for row in reports.split_inclusive('\n') {
            let row = row.strip_suffix('\n')?;
            if !row.bytes().all(|b| (32..127).contains(&b)) {
                return None;
            }
            let mut fields = row.splitn(4, ' ');
            let seq = decimal(fields.next()?)?;
            let ms = decimal(fields.next()?)?;
            let cmd = fields.next()?.strip_prefix("0b")?;
            payload = fields.next()?;
            if rows == 8
                || payload.len() > 3 * 700
                || !(1..u32::MAX).contains(&seq)
                || rows != 0 && (seq != head.seq + 1 || ms.wrapping_sub(head.ms) >= 1 << 31)
                || cmd.len() != 2
                || !cmd
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            {
                return None;
            }
            head.seq = seq;
            head.ms = ms;
            head.command = u8::from_str_radix(cmd, 16).ok()?;
            rows += 1;
        }
        // reports_show prints exactly the retained suffix, not a cursor delta.
        if rows != head.seq.min(8) {
            return None;
        }
        if matches!(head.command, 0x0a | 0x0d) {
            head.code = confirmed(home, card, state, reports, payload);
        }
        Some(head)
    }
}

fn confirmed(home: Home, card: &str, state: &str, reports: &str, last: &str) -> Option<Home> {
    // cb_context requires all retained PLMN values to be complete and
    // unambiguous. Require the key on the newest row itself as well.
    let (left, right) = last.split_once("\"PLMN\"")?;
    let (_, tail) = right
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?
        .split_once('"')?;
    if !left.trim_end().ends_with(['{', ','])
        || right.contains("\"PLMN\"")
        || !tail.trim_start().starts_with([',', '}'])
        || !tail.trim_end().ends_with('}')
    {
        return None;
    }
    let ctx = a22x_cb_watcher::cb_context(home.as_str(), card, state, reports)?;
    if ctx.roaming == (ctx.serving == ctx.home) {
        return None;
    }
    Home::new(ctx.serving.digits()).ok()
}

fn checkpoint(time: Clock) -> Checkpoint {
    Checkpoint {
        boot_ns: time.boot_ns,
        monotonic_ns: time.monotonic_ns,
    }
}

#[derive(Clone, Copy)]
pub(super) struct Window {
    request: Request,
    registered: PrimaryRegistration,
    head: Ring,
    seen: Checkpoint,
    // Preserve the time of the prior independent checkpoint. Reading the
    // same report again is never another five seconds of evidence.
    since: Option<Checkpoint>,
}

impl Window {
    pub(super) fn matches(self, radio: Option<Radio>) -> bool {
        radio.map(registration) == Some(self.request.radio)
    }

    fn observe(
        previous: Option<Self>,
        mut request: Request,
        registered: PrimaryRegistration,
        head: Ring,
        seen: Clock,
    ) -> Self {
        request.radio = registration(request.radio);
        let seen = checkpoint(seen);
        let prior = previous.filter(|old| {
            old.registered == registered
                && old.request == request
                && old.seen.current_at(seen)
                && request
                    .region()
                    .zip(head.code)
                    .is_some_and(|(zone, code)| zone.accepts(request.home == code))
        });
        let since = prior.and_then(|old| {
            if old.head == head {
                return old.since.filter(|first| first.current_at(seen));
            }
            // The ring clock is absolute ktime_get_ns() in low u32 ms.
            // A sequence advance and a timestamp strictly newer than the
            // last registration check are both mandatory, including at wrap.
            old.seen
                .new_report(seen, old.head.seq, head.seq, head.ms)
                .then_some(old.seen)
        });
        Self {
            request,
            registered,
            head,
            seen,
            since,
        }
    }
}

impl Source {
    fn registered(&self, radio: Radio, mono: u64) -> Option<(Vec<u8>, PrimaryRegistration)> {
        let state = self.read(Node::State).ok()?;
        if healthy_run(&state, self.first).ok()? != self.run? {
            return None;
        }
        let live = primary(&state, self.last_primary?).ok()??;
        if registration(live) != registration(radio) {
            return None;
        }
        let confirmed = proof(
            self.run?,
            mono,
            std::str::from_utf8(&state).ok()?,
            &self.read(Node::Dual).ok()?,
        )?;
        Some((state, confirmed))
    }

    fn sample_operator(&self, request: Request) -> Option<Window> {
        if request.region().is_none() || !self.nodes.has_reports() {
            return None;
        }
        let run = self.run?;
        let start = clock().ok()?;
        if start.boot_ns < run {
            return None;
        }
        let (state, registered) = self.registered(request.radio, start.monotonic_ns)?;
        let card = self.recovery_cards()?;
        let head =
            self.nodes
                .operator_report(request.home, card, std::str::from_utf8(&state).ok()?)?;
        // recovery_cards checks both the exact event and the original row.
        self.recovery_cards()?;
        if self.registered(request.radio, start.monotonic_ns)?.1 != registered {
            return None;
        }
        let seen = clock().ok()?;
        if !checkpoint(start).current_at(checkpoint(seen)) {
            return None;
        }
        Some(Window::observe(
            self.operator,
            request,
            registered,
            head,
            seen,
        ))
    }

    pub(crate) fn primary_operator(&mut self, request: Option<Request>) -> Option<Home> {
        self.operator = request.and_then(|r| self.sample_operator(r));
        let current = self.operator?;
        current.since?;
        current.head.code
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::primary_card;
    use a22x_telephony::subscription::LineState;
    const MS: u64 = 1_000_000;
    const ROW: &str = "SIM1 READY events=2 latest=INIT_COMPLETE query=READY\n";
    const STATE: &str = "stop=0 finished=0 error=0 blocked=0 t_first=10\nd17q_v=1 d17d_v=1 d17e_run=10000000 d17d_run=10000000\nregistered=8 domain=3 state=2 act=33 scg=0\n";
    const KNOWN: &str = "1 102 0b0a {\"PLMN\":\"001010\"}\n";

    fn read(value: &str) -> Option<Ring> {
        Ring::parse(Home::new("001010").ok()?, ROW, STATE, value.as_bytes())
    }

    fn request() -> Request {
        let card = format!("{ROW}SIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n");
        Request {
            owner: Binding {
                slot: Slot::One,
                generation: 1,
            },
            epoch: 5,
            radio: primary(STATE.as_bytes(), primary_card(card.as_bytes()).unwrap())
                .unwrap()
                .unwrap(),
            home: Home::new("001010").unwrap(),
        }
    }

    fn now(ms: u64) -> Clock {
        Clock {
            boot_ns: ms * MS,
            monotonic_ns: ms * MS,
            realtime_ns: 0,
        }
    }

    #[test]
    fn exact_home_token_must_be_on_the_latest_known_record() {
        for cmd in ["0b0a", "0b0d"] {
            let code = read(&KNOWN.replace("0b0a", cmd)).unwrap().code.unwrap();
            assert_eq!(code.as_str(), "001010");
        }
        let five = Home::new("00101").unwrap();
        let other = KNOWN.replace("001010", "00101");
        assert!(
            Ring::parse(five, ROW, STATE, other.as_bytes())
                .unwrap()
                .code
                == Some(five)
        );
        for value in [
            other,
            KNOWN.replace("0b0a", "0b00"),
            KNOWN.replace("001010", "0010100"),
            KNOWN.replace('}', "0}"),
            KNOWN.replace('}', ",\"PLMN\":\"001010\"}"),
            KNOWN.replace('}', ""),
            format!("{KNOWN}2 103 0b0d {{}}\n"),
            format!(
                "1 101 0b0d {{\"PLMN\":\"00101\"}}\n{}",
                KNOWN.replacen('1', "2", 1)
            ),
        ] {
            assert!(read(&value).unwrap().code.is_none());
        }
        for state in [
            STATE.replace("state=2", "state=6"),
            STATE.replace("registered=8", "registered=0"),
            STATE.replace("blocked=0", "blocked=1"),
        ] {
            assert!(Ring::parse(request().home, ROW, &state, KNOWN.as_bytes())
                .unwrap()
                .code
                .is_none());
        }
    }

    #[test]
    fn reject_gaps_duplicates_truncation_and_noncanonical_abi() {
        assert!(read("").is_some());
        for malformed in [
            "0 1 0b0a {}\n",
            "01 1 0b0d {}\n",
            "2 1 0b0a {}\n",
            "1 +2 0b0d {}\n",
            "1 1 0B0a {}\n",
            "1 1 0b0A {}\n",
            "1 2 0b0a {}\n1 2 0b0d {}\n",
            "1 1 0b0a {}\n2 0 0b0d {}\n",
            "1 2 0b0a {}\n3 2 0b0d {}\n",
            "1 2 0b0a {}\r\n",
            "1 2 0b0a {}",
            "1 2 0b0a \t\n",
        ] {
            assert!(read(malformed).is_none());
        }
        let eight: String = (2..=9).map(|i| format!("{i} 2 0b0a {{}}\n")).collect();
        assert_eq!(read(&eight).unwrap().seq, 9);
        assert!(read(&format!("1 1 0b0a {{}}\n{eight}")).is_none());
        assert!(read(&format!("1 1 0b0d {}\n", "x".repeat(2101))).is_none());
    }

    #[test]
    fn registration_uses_one_precise_owner_and_never_uses_a_peer_or_ambiguous_state() {
        let r = request();
        assert!(r.region() == Some(Region::Home));
        for i in 0..7 {
            let mut other = r;
            match i {
                0 => other.owner.slot = Slot::Two,
                1 => other.owner.generation = 0,
                2 => other.epoch = 0,
                3 => other.radio.owner = Witness::Primary(0),
                4 => other.radio.status = LineState::Roaming,
                5 => other.radio.registration = 5,
                _ => other.radio.card = Status::Absent,
            }
            assert!(other.region().is_none());
        }
    }

    fn dual() -> String {
        [193, 195].into_iter().map(|channel| {
            format!("version=1 run_ns=10000000 channel={channel} boundary=2 card_event=3 cs_event=0 ps_event=4 epoch=1 events=4 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33 gaps=0 card_ns=30000000 cs_ns=0 ps_ns=40000000\n")
        }).collect()
    }

    fn registered() -> PrimaryRegistration {
        proof(10 * MS, 101 * MS, STATE, dual().as_bytes()).unwrap()
    }

    #[test]
    fn visited_network_requires_its_own_new_report_inside_the_same_event() {
        let state = STATE.replace("state=2", "state=6");
        let rows = dual().replacen("ps=2", "ps=6", 1);
        let witness = proof(10 * MS, 101 * MS, &state, rows.as_bytes()).unwrap();
        assert!(proof(10 * MS, 101 * MS, &state, dual().as_bytes()).is_none());
        assert!(proof(10 * MS, 101 * MS, STATE, rows.as_bytes()).is_none());
        let mut r = request();
        r.radio.status = LineState::Roaming;
        r.radio.registration = 5;
        r.radio.packet_code = Some(6);
        assert!(r.region() == Some(Region::Visited));
        let sample = |s: &str| Ring::parse(r.home, ROW, &state, s.as_bytes()).unwrap();
        assert!(sample(KNOWN).code.is_none());
        let report = KNOWN.replace("001010", "00101");
        let head = sample(&report);
        assert_eq!(head.code.unwrap().as_str(), "00101");
        let first = Window::observe(None, r, witness, Ring::default(), now(101));
        let current = Window::observe(Some(first), r, witness, head, now(104));
        assert!(current.since.is_some());
        assert!(Window::observe(Some(current), r, witness, head, now(5101))
            .since
            .is_none());
        let next = rows.replacen(
            "ps_event=4 epoch=1 events=4",
            "ps_event=5 epoch=1 events=5",
            1,
        );
        let other = proof(10 * MS, 101 * MS, &state, next.as_bytes()).unwrap();
        assert!(Window::observe(Some(first), r, other, head, now(104))
            .since
            .is_none());
        for stale in [
            Request {
                owner: Binding {
                    slot: Slot::Two,
                    ..r.owner
                },
                ..r
            },
            Request {
                owner: Binding {
                    generation: 2,
                    ..r.owner
                },
                ..r
            },
            Request {
                epoch: r.epoch + 1,
                ..r
            },
            request(),
        ] {
            assert!(Window::observe(Some(first), stale, witness, head, now(104))
                .since
                .is_none());
        }
    }

    #[test]
    fn last_primary_check_can_remove_nsa_but_cannot_promote_a_later_event() {
        use a22x_radio_core::access::{LTE, NR};
        let card = super::super::Primary {
            event: 2,
            card: Status::Ready,
        };
        let before = Ok(card);
        let checked = |first: &str, last: &str| {
            Source::primary_at_publish(first.as_bytes(), last.as_bytes(), None, before, before)
        };
        let nsa = STATE.replace("scg=0", "scg=1");
        assert_eq!(checked(&nsa, &nsa).unwrap().access, LTE | NR);
        assert_eq!(checked(&nsa, STATE).unwrap().access, LTE);
        assert_eq!(checked(STATE, &nsa).unwrap().access, LTE);
        let edge = STATE.replace("act=33", "act=3");
        assert_eq!(checked(&nsa, &edge).unwrap().access, 0);
        assert_eq!(checked(&edge, &edge).unwrap().access, 1 << 4);
        for stale in [
            STATE.replace("registered=8", "registered=0"),
            STATE.replace("state=2", "state=6"),
        ] {
            let line = checked(&nsa, &stale).unwrap();
            assert_eq!(line.owner, Witness::Primary(2));
            assert_eq!(
                (line.status, line.registration, line.access),
                (LineState::Searching, 4, 0)
            );
            assert_eq!((line.packet_code, line.quality), (None, (0, false)));
        }
        let next = super::super::Primary { event: 3, ..card };
        let observe = |prior, first| {
            Source::primary_at_publish(nsa.as_bytes(), nsa.as_bytes(), Some(prior), first, Ok(next))
        };
        assert!(observe(card, before).is_none());
        let replacing = observe(card, Ok(next)).unwrap();
        assert_eq!(
            (replacing.owner, replacing.access),
            (Witness::Primary(3), LTE)
        );
        assert_eq!(observe(next, Ok(next)).unwrap().access, LTE | NR);
    }

    #[test]
    fn primary_operator_accepts_only_matching_packet_sa_reports() {
        use a22x_radio_core::access::NR;
        let observe = |state: &str, rows: &str| proof(10 * MS, 101 * MS, state, rows.as_bytes());
        let rows = dual().replacen("ps_act=33", "ps_act=36", 1);
        let sa = STATE.replace("act=33", "act=36");
        let nr = observe(&sa, &rows).expect("current PS NR");
        assert!(nr != registered());
        let visited = sa.replace("state=2", "state=6");
        let roaming = rows.replacen("ps=2", "ps=6", 1);
        assert!(observe(&visited, &roaming).is_some());
        assert!(observe(&visited, &rows).is_none());
        assert!(observe(&sa, &roaming).is_none());
        assert!(observe(&sa, &dual()).is_none());
        assert!(observe(&STATE.replace("scg=0", "scg=1"), &rows).is_none());
        assert!(observe(&sa, &rows.replacen("ps_event=4", "ps_event=3", 1)).is_none());
        let cs = sa.replace("registered=8 domain=3", "registered=4 domain=2");
        let circuit = rows
            .replacen("cs_event=0 ps_event=4", "cs_event=4 ps_event=0", 1)
            .replacen(
                "cs=-1 ps=2 cs_act=-1 ps_act=36",
                "cs=2 ps=-1 cs_act=36 ps_act=-1",
                1,
            )
            .replacen("cs_ns=0 ps_ns=40000000", "cs_ns=40000000 ps_ns=0", 1);
        assert!(observe(&cs, &circuit).is_none());

        // The first operator report after a new technology still needs a
        // new observation window. Never reuse the previous LTE proof.
        let card = super::super::Primary {
            event: 2,
            card: Status::Ready,
        };
        let mut current = request();
        current.radio = primary(sa.as_bytes(), card).unwrap().unwrap();
        assert_eq!(current.radio.access, NR);
        let first = Window::observe(None, current, nr, Ring::default(), now(101));
        let head = read(KNOWN).unwrap();
        assert!(Window::observe(Some(first), current, nr, head, now(104))
            .since
            .is_some());
        let lte = Window::observe(None, request(), registered(), Ring::default(), now(101));
        assert!(Window::observe(Some(lte), current, nr, head, now(104))
            .since
            .is_none());
    }

    #[test]
    fn exact_primary_domain_and_event_are_independent_of_the_card_counter() {
        let rows = dual();
        let first = Window::observe(None, request(), registered(), Ring::default(), now(101));
        let head = read(KNOWN).unwrap();
        let circuit = rows
            .replace("cs_event=0 ps_event=4", "cs_event=4 ps_event=0")
            .replace(
                "cs=-1 ps=2 cs_act=-1 ps_act=33",
                "cs=2 ps=-1 cs_act=1 ps_act=-1",
            )
            .replace("cs_ns=0 ps_ns=40000000", "cs_ns=40000000 ps_ns=0");
        let cs = STATE.replace(
            "registered=8 domain=3 state=2 act=33",
            "registered=4 domain=2 state=2 act=1",
        );
        let registered_cs = proof(10 * MS, 101 * MS, &cs, circuit.as_bytes()).unwrap();
        assert!(registered_cs != registered());
        for state in [
            STATE.replace("domain=3", "domain=2"),
            STATE.replace("act=33", "act=1"),
        ] {
            assert!(proof(10 * MS, 101 * MS, &state, rows.as_bytes()).is_none());
        }
        for (from, to) in [
            ("epoch=1", "epoch=2"),
            ("card_ns=30000000", "card_ns=31000000"),
            ("ps_ns=40000000", "ps_ns=41000000"),
            ("ps_event=4 epoch=1 events=4", "ps_event=5 epoch=1 events=5"),
        ] {
            let other = rows.replacen(from, to, 1);
            let changed = proof(10 * MS, 101 * MS, STATE, other.as_bytes()).unwrap();
            assert!(
                Window::observe(Some(first), request(), changed, head, now(104))
                    .since
                    .is_none()
            );
        }
    }

    #[test]
    fn first_sample_never_licenses_a_retained_or_future_report() {
        let r = request();
        let h = read(KNOWN).unwrap();
        let old = Window::observe(None, r, registered(), h, now(104));
        assert!(old.since.is_none());
        assert!(Window::observe(Some(old), r, registered(), h, now(105))
            .since
            .is_none());
        let checkpoint = Window::observe(None, r, registered(), Ring::default(), now(101));
        for ms in [0, 100, 101, 105] {
            let other = Ring { ms, ..h };
            assert!(
                Window::observe(Some(checkpoint), r, registered(), other, now(104))
                    .since
                    .is_none()
            );
        }
        let current = Window::observe(Some(checkpoint), r, registered(), h, now(104));
        assert!(current.since.is_some());
        let same = Window::observe(Some(current), r, registered(), h, now(5100));
        assert!(same.since.is_some());
        assert!(Window::observe(Some(same), r, registered(), h, now(5101))
            .since
            .is_none());
    }

    #[test]
    fn new_epoch_event_or_clock_discontinuity_needs_a_new_window() {
        let r = request();
        let h = read(KNOWN).unwrap();
        let before = Window::observe(None, r, registered(), Ring::default(), now(101));
        for i in 0..7 {
            let mut other = r;
            let mut tick = now(103);
            match i {
                0 => other.owner.generation += 1,
                1 => other.epoch += 1,
                2 => other.radio.owner = Witness::Primary(3),
                3 => other.radio.access = 0,
                4 => other.home = Home::new("00101").unwrap(),
                5 => tick.boot_ns += 500 * MS,
                _ => tick = now(99),
            }
            assert!(Window::observe(Some(before), other, registered(), h, tick)
                .since
                .is_none());
        }
        assert!(!before.matches(None));
        let mut line = r.radio;
        line.quality = (20, true);
        assert!(before.matches(Some(line)));
        line.registration = 2;
        assert!(!before.matches(Some(line)));
        let edge = u64::from(u32::MAX);
        let near = Window::observe(None, r, registered(), Ring::default(), now(edge - 1));
        let wrap = Ring { ms: 1, ..h };
        assert!(
            Window::observe(Some(near), r, registered(), wrap, now(edge + 3))
                .since
                .is_some()
        );
    }
}
