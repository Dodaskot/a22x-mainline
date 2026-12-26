//! Admission of the existing primary lookup. The private adapter and a live
//! paired R1 owner are distinct build paths. A read grants no write rights.
use super::{clock, home, Binding, Context, Error, HomeClaim, Node, Result, Slot, Witness, Work};
use a22x_data_files as files;
use a22x_mm_sim_state::PrimaryPair;
use a22x_profile_native::CardKey;

#[cfg(test)]
#[path = "primary_pair_tests.rs"]
mod tests;

/// A previously completed, paired lookup. This is intentionally separate
/// from Access: it cannot admit a request, a voice call or a data operation.
pub(super) struct DisplayHome {
    epoch: u32,
    proof: super::io::HomeBinding,
}

impl DisplayHome {
    pub(super) fn resolved(
        owner: Binding,
        epoch: u32,
        home: home::Home,
        cut: home::Cut,
    ) -> Option<Self> {
        if epoch == 0 || owner.slot != Slot::One {
            return None;
        }
        Some(Self {
            epoch,
            proof: super::io::HomeBinding::confirmed(owner, home, cut).ok()?,
        })
    }

    /// None revokes the proof. A present peer leaves the ordinary pair
    /// responsible for publication and does not trigger a second read.
    pub(super) fn refresh(
        &mut self,
        ctx: &Context<'_>,
        store: &mut home::Store,
        owner: Binding,
        expected: home::Home,
    ) -> Option<Option<home::Home>> {
        use a22x_mm_sim_state::Status;
        let radio = ctx.lines[0]?;
        let epoch = ctx
            .bus
            .unique_name()
            .strip_prefix(":1.")?
            .parse::<u32>()
            .ok()?
            .checked_add(1)?;
        let ps = u8::try_from(radio.packet_code?).ok()?;
        if !ctx.policy.operational()
            || !ctx.current_bus()
            || !ctx.radio_on
            || !ctx.primary_exposed
            || epoch != self.epoch
            || radio.card != Status::Ready
            || radio.packet != 2
            || !matches!(ps, 2 | 6)
            || store.is_closed()
        {
            return None;
        }
        if let Some(peer) = ctx.lines[1] {
            if peer.card == Status::Ready {
                return Some(None);
            }
            if peer.card != Status::Absent {
                return None;
            }
        }
        let peer = ctx.source.profile_sample;
        if peer.is_some_and(|s| s.sample().status() != Status::Absent) {
            return None;
        }
        let mut reader = home::Reader {
            store,
            root: || ctx.policy.profile.home_root(),
            clock: || super::clocks().unwrap_or_default(),
            guard: |cut: &home::Cut| {
                let row = cut.cards[1];
                ctx.policy.operational()
                    && ctx.current_bus()
                    && ctx.core.line(Slot::One).owner == owner
                    && ctx.source.epoch() == Some(cut.run)
                    && cut.ps == ps
                    && peer.is_none_or(|s| {
                        let k = s.key();
                        k.run_ns == cut.run
                            && k.epoch == row.epoch
                            && k.card_event == row.card_event
                            && s.boundary() == row.boundary
                    })
            },
        };
        let home = self.proof.read(owner, &mut reader)?;
        (home == expected).then_some(Some(home))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Pair {
    owners: [Binding; 2],
    // The primary status producer counts card reports. dual_v1 counts
    // registration events as well and is the source of the HOME receipts.
    event: u32,
    proof: PrimaryPair,
    ps: u8,
    peer: CardKey,
    boundary: u64,
}

/// The two cards of a pair, without the registration of either.
type Cards = ([Binding; 2], u32, CardKey);

/// The kernel counts HOME queries for the entire modem run. Keep the
/// terminal receipt from this process across a *card* interruption. This
/// is evidence for one new card only, never permission to replay a query.
#[derive(Clone, Copy)]
pub(super) struct Completed {
    owner: Binding,
    event: u32,
    run: u64,
    source: u64,
    control: u32,
    head: u32,
    card: home::Card,
    serial: u64,
}

impl Completed {
    /// Called only after Flight has matched the SEC row and committed the
    /// resolved lookup. There is deliberately no constructor from a file.
    pub(super) fn resolved(owner: Binding, event: u32, cut: home::Cut) -> Option<Self> {
        let own = cut.receipts[0];
        (owner.slot == Slot::One
            && owner.generation != 0
            && event != 0
            && cut.cards[0].status == 2
            && own.phase == 3
            && (1..u64::MAX - 1).contains(&own.serial)
            && own.event != 0
            && own.event <= cut.head)
            .then_some(Self {
                owner,
                event,
                run: cut.run,
                source: cut.source,
                control: cut.control,
                head: cut.head,
                card: cut.cards[0],
                serial: own.serial,
            })
    }

    fn precedes(self, pair: Pair, cut: &home::Cut) -> bool {
        let fresh = cut.cards[0];
        let own = cut.receipts[0];
        self.run == cut.run
            && self.source == cut.source
            && self.control == cut.control
            && self.head <= cut.head
            && self.owner.slot == pair.owners[0].slot
            && self.owner.generation < pair.owners[0].generation
            && self.event < pair.event
            && self.card.epoch < fresh.epoch
            && self.card.card_event < fresh.boundary
            && fresh.boundary <= fresh.card_event
            && self.card.card_ns < fresh.card_ns
            && (own.serial, own.phase, own.event) == (self.serial, 4, 0)
    }
}

impl Pair {
    fn cards(self) -> Cards {
        (self.owners, self.event, self.peer)
    }

    /// The checks of `read` that name the two cards, without the packet
    /// registration of SIM1 and the time since the start, which only the
    /// lookup itself needs. In DSDS the SIM without data is often not
    /// attached; its home must stay known, or the data never returns.
    fn cards_now(ctx: &Context<'_>) -> Option<Cards> {
        if !ctx.policy.operational() || !ctx.current_bus() || !ctx.radio_on || !ctx.primary_exposed
        {
            return None;
        }
        let owners = Slot::ALL.map(|s| ctx.core.line(s).owner);
        let a = ctx.lines[0]?;
        let b = ctx.lines[1]?;
        for (binding, radio) in owners.into_iter().zip([a, b]) {
            if binding.generation == 0
                || !radio.status.unlocked()
                || radio.unlock != 1
                || radio.status != ctx.core.line(binding.slot).state
                || radio.card != a22x_mm_sim_state::Status::Ready
            {
                return None;
            }
        }
        let Witness::Primary(event) = a.owner else {
            return None;
        };
        let Witness::Secondary(generation) = b.owner else {
            return None;
        };
        let peer = generation.card;
        (event != 0 && ctx.source.epoch() == Some(peer.run_ns)).then_some((owners, event, peer))
    }

    fn read(ctx: &Context<'_>) -> Option<Self> {
        if !ctx.policy.operational() || !ctx.current_bus() || !ctx.radio_on || !ctx.primary_exposed
        {
            return None;
        }
        let owners = Slot::ALL.map(|s| ctx.core.line(s).owner);
        let a = ctx.lines[0]?;
        let b = ctx.lines[1]?;
        for (binding, radio) in owners.into_iter().zip([a, b]) {
            if binding.generation == 0
                || !radio.status.unlocked()
                || radio.unlock != 1
                || radio.status != ctx.core.line(binding.slot).state
                || radio.card != a22x_mm_sim_state::Status::Ready
            {
                return None;
            }
        }
        let Witness::Primary(event) = a.owner else {
            return None;
        };
        let Witness::Secondary(generation) = b.owner else {
            return None;
        };
        let peer = generation.card;
        let second = ctx.source.profile_sample?;
        let ps = u8::try_from(a.packet_code?).ok()?;
        if event == 0
            || ctx.source.epoch() != Some(peer.run_ns)
            || a.packet != 2
            || !matches!(ps, 2 | 6)
            || second.key() != peer
        {
            return None;
        }
        let status = (event, peer);
        if ctx.source.mode_witnesses(ctx.lines)? != status {
            return None;
        }
        let dual = ctx.source.nodes.read(Node::Dual).ok()?;
        if ctx.source.nodes.read(Node::Dual).ok()? != dual
            || ctx.source.mode_witnesses(ctx.lines)? != status
        {
            return None;
        }
        let mono = clock().ok()?.monotonic_ns;
        // Kernel d17_lookup_tick drops home_request_v1 while q1_ap_steps (up to
        // +4.8s) or the initial +5.2s SMSC query (sms_phase == 1) is running.
        if mono.saturating_sub(peer.run_ns) < 6_000_000_000 {
            return None;
        }
        let proof = PrimaryPair::from_dual(event, peer.run_ns, mono, &dual).ok()?;
        let other = proof.cards()[1];
        if (other.epoch, other.card_event, other.boundary)
            != (peer.epoch, peer.card_event, second.boundary())
        {
            return None;
        }
        Some(Self {
            owners,
            event,
            proof,
            ps,
            peer,
            boundary: second.boundary(),
        })
    }

    fn accepts(self, cut: &home::Cut, draining: bool, previous: Option<Completed>) -> bool {
        let [first, peer] = cut.cards;
        let [own, other] = cut.receipts;
        self.peer.run_ns == cut.run
            && first.status == 2
            && self.proof.matches(self.event, cut)
            && cut.ps == self.ps
            && cut.ps_event > first.card_event
            && peer.status == 2
            && peer.epoch == self.peer.epoch
            && peer.boundary == self.boundary
            && peer.card_event == self.peer.card_event
            && other.phase != 2
            // After a restart a nonzero serial is still ineligible. A live
            // swap retains the completed receipt, but must independently
            // prove the new card and the unchanged query counter. Flight
            // still requires exactly serial+1 and a new matching SEC row.
            && (draining || (own.serial, own.phase, own.event) == (0, 0, 0)
                || previous.is_some_and(|p| p.precedes(self, cut)))
    }

    fn healthy(self, view: files::Snapshot) -> bool {
        view.radio_on
            && view.status.faults == [Some(0); 4]
            && view.status.registered.is_some_and(|mask| mask & 8 != 0)
            && view.status.state == Some(u64::from(self.ps))
            && view.status.stamps_ms[0] == Some((self.peer.run_ns / 1_000_000) as u32 as u64)
            // A data session which the network refused earlier is no reason
            // to leave the card unread: the lookup only reads it, and the
            // other card's profile waits for its end.
            && view
                .lane
                .is_some_and(|lane| lane.want == 0 && lane.step == 0)
    }
}

/// A lookup that keeps waiting names its reason at most every ten seconds.
#[cfg(feature = "service")]
fn seldom() -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = clock().map_or(0, |c| c.boot_ns);
    now >= NEXT.load(Ordering::Relaxed) && {
        NEXT.store(now + 10_000_000_000, Ordering::Relaxed);
        !cfg!(test)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Paired(Pair),
    #[cfg(not(feature = "service"))]
    Fixture,
}

/// A missing SIM2 cross-check can only *decline* this Begin. No fresh
/// evidence obtained while proving the refusal may authorize a handoff.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Begin {
    Ready,
    RefusedBeforeWrite,
}

impl Begin {
    pub(super) fn verified(
        check: super::Snapshot,
        reserved: bool,
        confirm: impl FnOnce(Self) -> Result<()>,
    ) -> Result<Self> {
        let e = &check.evidence;
        if !e.port_ready
            || !e.current_line
            || !e.objects
            || !e.no_flight
            || e.lost != Some(0)
            || !e.query_idle
            || !e.mms_idle
        {
            #[cfg(feature = "service")]
            if reserved {
                eprintln!(
                    "a22x-modemd: home_verify step=begin_guards port={} line={} obj={} no_flight={} lost={:?} q_idle={} mms_idle={}",
                    e.port_ready,
                    e.current_line,
                    e.objects,
                    e.no_flight,
                    e.lost,
                    e.query_idle,
                    e.mms_idle
                );
            }
            return Err(Error::InProgress);
        }
        let decision = match e.crosscheck {
            Some(fresh) if fresh == check.current => Self::Ready,
            // Context::observation returns None exclusively for WouldBlock
            // reading the pinned secondary source. A changed row is fatal.
            None if reserved
                && e.same_bus_owned
                && e.idle
                && e.observed_generation == e.line_generation
                && e.line_generation.is_some_and(|generation| generation != 0) =>
            {
                Self::RefusedBeforeWrite
            }
            _ => {
                #[cfg(feature = "service")]
                if reserved {
                    eprintln!(
                        "a22x-modemd: home_verify step=begin_crosscheck some={} bus={} idle={} obs_gen={:?} line_gen={:?}",
                        e.crosscheck.is_some(),
                        e.same_bus_owned,
                        e.idle,
                        e.observed_generation,
                        e.line_generation
                    );
                }
                return Err(Error::InProgress);
            }
        };
        confirm(decision)?;
        Ok(decision)
    }

    pub(super) fn handoff(
        admission: &Result<Self>,
        write: impl FnOnce() -> super::Outcome,
    ) -> super::Outcome {
        match admission {
            Ok(Self::Ready) => write(),
            Ok(Self::RefusedBeforeWrite) | Err(_) => super::Outcome::Rejected,
        }
    }
}

impl Access {
    pub(super) fn proof(self) -> Option<PrimaryPair> {
        match self {
            Self::Paired(pair) => Some(pair.proof),
            #[cfg(not(feature = "service"))]
            Self::Fixture => None,
        }
    }

    pub(super) fn exposes(self, ctx: &Context<'_>) -> bool {
        match self {
            Self::Paired(pair) => Pair::read(ctx) == Some(pair),
            #[cfg(not(feature = "service"))]
            Self::Fixture => false,
        }
    }

    /// The home read under this access still belongs to the same two
    /// cards, whatever their registration is now.
    pub(super) fn same_cards(self, ctx: &Context<'_>) -> bool {
        match self {
            Self::Paired(pair) => Pair::cards_now(ctx) == Some(pair.cards()),
            #[cfg(not(feature = "service"))]
            Self::Fixture => false,
        }
    }

    pub(super) fn read(ctx: &Context<'_>, work: &Work) -> Option<Self> {
        if cfg!(feature = "service") && work.enabled() && !work.adapter_fixture() {
            return Pair::read(ctx).map(Self::Paired);
        }
        #[cfg(not(feature = "service"))]
        if work.adapter_fixture() {
            return Some(Self::Fixture);
        }
        None
    }

    pub(super) fn current(
        self,
        ctx: &Context<'_>,
        cut: &home::Cut,
        draining: bool,
        previous: Option<Completed>,
    ) -> bool {
        match self {
            Self::Paired(pair) => {
                pair.accepts(cut, draining, previous) && Pair::read(ctx) == Some(pair)
            }
            #[cfg(not(feature = "service"))]
            Self::Fixture => true,
        }
    }

    /// Check once before reserve and again immediately before the single
    /// transport handoff. No APN, subscriber data or new command is created.
    pub(super) fn verify(
        self,
        ctx: &Context<'_>,
        work: &mut Work,
        data: &mut files::Files,
        own: Option<HomeClaim>,
    ) -> Result<Begin> {
        if !ctx.available_for_effect(work) {
            #[cfg(feature = "service")]
            if own.is_some() || seldom() {
                eprintln!("a22x-modemd: home_verify step=available_for_effect");
            }
            return Err(Error::InProgress);
        }
        let journal = |work: &mut Work| match own {
            None => work.io()?.journal_idle(),
            Some(a) => work.io()?.journal_home(a),
        };
        match self {
            Self::Paired(pair) => {
                if !ctx.policy.operational() || !ctx.policy.permit_write(ctx.bus, None) {
                    #[cfg(feature = "service")]
                    if own.is_some() || seldom() {
                        eprintln!(
                            "a22x-modemd: home_verify step=policy live_pair={}",
                            ctx.policy.operational()
                        );
                    }
                    return Err(Error::Aborted);
                }
                let check = match ctx.observation(work, pair.owners[1], own.is_some()) {
                    Ok(v) => v,
                    Err(err) => {
                        #[cfg(feature = "service")]
                        if own.is_some() || seldom() {
                            eprintln!("a22x-modemd: home_verify step=observation err={err:?}");
                        }
                        return Err(err);
                    }
                };
                Begin::verified(check, own.is_some(), |begin| {
                    if begin == Begin::RefusedBeforeWrite {
                        // Fail closed on loss of policy, bus or writer. Pair::read
                        // below must independently confirm both witnesses again.
                        if let Err(_e) = ctx.policy.verify_writer(ctx.bus) {
                            #[cfg(feature = "service")]
                            eprintln!("a22x-modemd: home_verify step=verify_writer");
                            return Err(Error::Aborted);
                        }
                    }
                    let t = clock()?;
                    let f = match data.snapshot(t.boot_ns, t.monotonic_ns) {
                        Ok(v) => v,
                        Err(_e) => {
                            #[cfg(feature = "service")]
                            if own.is_some() || seldom() {
                                eprintln!("a22x-modemd: home_verify step=data_snapshot");
                            }
                            return Err(Error::Stale);
                        }
                    };
                    if !pair.healthy(f) {
                        #[cfg(feature = "service")]
                        if own.is_some() || seldom() {
                            eprintln!(
                                "a22x-modemd: home_verify step=healthy radio={} faults={:?} reg={:?} state={:?} ps={} stamp0={:?} run_ms={}",
                                f.radio_on,
                                f.status.faults,
                                f.status.registered,
                                f.status.state,
                                pair.ps,
                                f.status.stamps_ms[0],
                                (pair.peer.run_ns / 1_000_000) as u32
                            );
                        }
                        return Err(Error::InProgress);
                    }
                    if Pair::read(ctx) != Some(pair) {
                        #[cfg(feature = "service")]
                        if own.is_some() || seldom() {
                            eprintln!("a22x-modemd: home_verify step=pair_read");
                        }
                        return Err(Error::InProgress);
                    }
                    if own.is_some_and(|a| a.attempt.owner != pair.owners[0]) {
                        #[cfg(feature = "service")]
                        if own.is_some() || seldom() {
                            eprintln!("a22x-modemd: home_verify step=owner_mismatch");
                        }
                        return Err(Error::InProgress);
                    }
                    for b in pair.owners {
                        let fl = work.flags(b);
                        if fl != 71 {
                            #[cfg(feature = "service")]
                            if own.is_some() || seldom() {
                                eprintln!(
                                    "a22x-modemd: home_verify step=flags slot={} flags={fl}",
                                    b.slot.number()
                                );
                            }
                            return Err(Error::InProgress);
                        }
                        if let Err(err) = work.io()?.confirm_line(b) {
                            #[cfg(feature = "service")]
                            if own.is_some() || seldom() {
                                eprintln!(
                                    "a22x-modemd: home_verify step=confirm_line slot={} err={err:?}",
                                    b.slot.number()
                                );
                            }
                            return Err(err);
                        }
                        if let Err(err) = work.io()?.voice_cut(b) {
                            #[cfg(feature = "service")]
                            if own.is_some() || seldom() {
                                eprintln!(
                                    "a22x-modemd: home_verify step=voice_cut slot={} err={err:?}",
                                    b.slot.number()
                                );
                            }
                            return Err(err);
                        }
                    }
                    if let Err(err) = journal(work) {
                        #[cfg(feature = "service")]
                        if own.is_some() || seldom() {
                            eprintln!("a22x-modemd: home_verify step=journal_home err={err:?}");
                        }
                        return Err(err);
                    }
                    Ok(())
                })
            }
            #[cfg(not(feature = "service"))]
            Self::Fixture => journal(work).map(|()| Begin::Ready),
        }
    }
}
