//! Single-owner voice integration. All times are CLOCK_BOOTTIME nanoseconds.
//! The caller owns MM dispatch, the journal, audio lease and both transports.
#![forbid(unsafe_code)]
pub use a22x_audio_core as audio;
pub use a22x_ims_service as ims;
use a22x_telephony::backend::{Action, CallState as Phase, Reason, State as Object};
pub use a22x_telephony::{
    backend::{Backend, Id, Outcome, Ticket},
    subscription::{Binding, Slot},
    Error,
};
pub use a22x_voice_core as cs;
pub use cs::Gate;
use ims::client::{mm, CallEvent, EventKind, LegKey, LegState, MultiAction};
mod adding;
mod control;
mod current;
pub use current::CurrentCalls;
pub mod d18;
mod group;
mod incoming;
mod joining;
mod media;
mod missed;
mod poll;
mod sound;
mod view;
mod yielding;
pub use media::AudioSnapshot;
pub use missed::Missed;
pub use poll::{Poll, PollSink, Row};
pub use view::{MmFinish, View};
pub use yielding::Yielding;

const WINDOW: u64 = 30_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub binding: Binding,
    pub id: Id,
    /// MM dial serial, never the IMS pipe operation number.
    pub serial: u64,
    pub reason: ims::client::Fallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Automatic {
    EnableMulti,
    Busy,
}

/// Private evidence only. No call object, address, generation or command.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PeerCollision {
    ImsBusyPlanned,
    CsRingBlocked,
    CsListBlocked,
}

/// Internal to one receiving line generation. No caller address is retained.
#[derive(Clone, Copy)]
struct PeerRing {
    other: (Binding, Id),
    leg: Option<u8>,
}

/// Internal work is returned to the owner to allocate a fresh serial and journal it.
pub enum Request<'a> {
    Voice(cs::Request<'a>),
    ListCalls,
    /// Join this held call with the conversation.
    Join(Id),
    SendDtmf {
        call: Id,
        tones: &'a str,
    },
    Automatic(Automatic),
    /// An independent owner check of the named pre-INVITE candidate.
    Fallback {
        candidate: Candidate,
        allowed: bool,
    },
}
impl<'a> From<cs::Request<'a>> for Request<'a> {
    fn from(value: cs::Request<'a>) -> Self {
        Self::Voice(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Single(Ticket),
    Multi {
        key: LegKey,
        action: MultiAction,
    },
    /// Dial one more call inside the group.
    Add {
        id: Id,
    },
    /// Make this held call and the conversation one.
    Join {
        id: Id,
    },
    DropAll,
    Automatic(Automatic),
    Fallback(Candidate),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub binding: Binding,
    pub serial: u64,
    pub operation: Operation,
    pub deadline_ns: u64,
}

/// All operations are returned unissued. Use take_ims or take_fallback exactly
/// once immediately before the corresponding handoff.
#[must_use]
pub enum Intent<'a> {
    Cs(cs::Intent),
    Ims(Token),
    CsFallback(Token),
    Tone {
        binding: Binding,
        serial: u64,
        call: Id,
        tones: &'a str,
    },
}

pub enum Event<'a> {
    Cs(cs::Event<'a>),
    /// Published, already correlated worker notification.
    Ims(&'a ims::Notice),
    Handoff {
        token: Token,
        outcome: Outcome,
    },
    Tick,
}

#[must_use]
#[derive(Default)]
pub struct Update<'a> {
    pub intent: Option<Intent<'a>>,
    pub reply: Option<cs::Reply>,
    pub created: Option<Id>,
    pub calls: Option<Vec<Id>>,
    pub announce: [Option<Id>; 2],
    /// For an ordered CS batch. Use the backend change stream for publication.
    pub cs_transitions: [Option<cs::Transition>; 2],
    /// Hide a multi-leg DeleteCall once the worker accepted the drop.
    /// The backend object stays private until a terminal event.
    pub hidden: Option<Id>,
    pub cancel_tones: Option<Id>,
    pub candidate: Option<Candidate>,
    /// A dial which is a draft again. Its owner starts it over the circuit,
    /// or ends it.
    pub redial: Option<Id>,
    pub automatic: Option<Automatic>,
    /// This new incoming call was forwarded, as its own INVITE says.
    pub forwarded: Option<Id>,
    /// This new incoming call comes from the server of a conference.
    pub conference: Option<Id>,
    /// One local observation. Never use as a receipt or permission to write.
    pub peer_collision: Option<PeerCollision>,
    /// A caller this line could never present has certainly left. One value
    /// per caller. It grants no answer, command or change to another call.
    pub missed: Option<Missed>,
    /// A rule of the user refuses the caller of this notification. The Busy
    /// in `automatic` is the refusal.
    pub blocked_caller: bool,
    /// End this unanswered call of the other line with an ordinary Hangup.
    /// Its caller waits. Follow with settle_deferred.
    pub yielding: Option<Yielding>,
    /// The next caller of this line is a callback of the emergency services.
    pub emergency_callback: bool,
    pub audio_changed: bool,
    pub tone_refused: bool,
    /// Worker cause for the consumer, independent of narrower MM rules.
    pub remote_finish: Option<(Id, mm::Finish)>,
    /// Correlated, durable publication from observe_worker. No write permission.
    pub mm_finish: Option<MmFinish>,
}
impl<'a> Update<'a> {
    fn done(binding: Binding, serial: u64) -> Self {
        Self {
            reply: Some(cs::Reply {
                binding,
                serial,
                result: Ok(()),
            }),
            ..Self::default()
        }
    }
    fn changed() -> Self {
        Self {
            audio_changed: true,
            ..Self::default()
        }
    }
    fn from_cs(value: cs::Update) -> Self {
        Self {
            intent: value.intent.map(Intent::Cs),
            reply: value.reply,
            announce: value.announce,
            cs_transitions: value.transitions,
            audio_changed: value.roster_applied || value.transitions.iter().any(Option::is_some),
            tone_refused: value.tone_refused,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Lane {
    generation: u64,
    worker_epoch: Option<u64>,
    published_registration: bool,
    retired: bool,
    calls_floor: Option<u64>,
    // Backend.incoming and incoming_waiting share one sequence for CS and IMS.
    inbound: u64,
    cs: bool,
    ready: bool,
    registered: bool,
    usable: bool,
    stopped: bool,
    reaped: bool,
    multi: bool,
    last_leg: u64,
    enable_issued: bool,
    enable_serial: Option<u64>,
    busy_due: bool,
    deferred: Option<yielding::Deferred>,
    peer_ring: Option<PeerRing>,
    ending: Option<Ending>,
    retiring_leg: Option<RetiringLeg>,
    sound: sound::Sound,
}
impl Lane {
    fn next(&mut self) -> Result<u64, Error> {
        self.inbound = self.inbound.checked_add(1).ok_or(Error::TooMany)?;
        Ok(self.inbound)
    }
    fn can_dial(self) -> bool {
        self.ready
            && self.registered
            && self.usable
            && !self.stopped
            && self.ending.is_none()
            && !self.busy_due
    }

    fn clear_ending(&mut self) {
        self.ending = None;
        self.retiring_leg = None;
    }

    // A legacy Hangup may precede the group's first Active. The worker
    // retires that same key before MultiDone, with no group command serial.
    fn retires(&self, end: Ending, key: LegKey, state: LegState, serial: Option<u64>) -> bool {
        if !self.multi || !end.active || end.id.is_none() || serial.is_some() || !key.valid() {
            return false;
        }
        match (state, self.retiring_leg) {
            (LegState::Active, None) => key.serial > self.last_leg,
            (LegState::Ended, Some(leg)) => {
                !leg.ended && leg.release == end.serial && leg.key == key
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy)]
struct RetiringLeg {
    release: u64,
    key: LegKey,
    ended: bool,
}

#[derive(Clone, Copy)]
struct Ending {
    id: Option<Id>,
    serial: u64,
    dial: Option<u64>,
    active: bool,
}
#[derive(Clone, Copy)]
struct Leg {
    key: LegKey,
    id: Id,
    control: Option<u64>,
    manual: bool,
    /// The other side holds this conversation. Nobody hears the user.
    peer_hold: bool,
    /// This side is still calling. No answer has arrived.
    calling: bool,
    closing: bool,
    hidden: bool,
    /// Part of the conference. Its own dialog is gone.
    member: bool,
}

struct Dialog {
    owner: Binding,
    primary: Id,
    // The D18 media path is updated by multi_sync or activation. A new
    // waiting leg can become call_current without replacing that path.
    volte_path: Option<Id>,
    dial: Option<u64>,
    preinvite: bool,
    active: bool,
    attempt: Option<Ticket>,
    group: [Option<Leg>; 2],
    pending: Option<LegKey>,
    draining: bool,
    /// The other side holds the single call. Nobody hears the user.
    peer_hold: bool,
    adding: Option<adding::Adding>,
    joining: Option<joining::Joining>,
    /// The dialog of the worker with the server of a conference.
    focus: Option<LegKey>,
}

impl Dialog {
    fn new(owner: Binding, primary: Id, dial: Option<u64>) -> Self {
        Self {
            owner,
            primary,
            volte_path: Some(primary),
            dial,
            preinvite: dial.is_some(),
            active: false,
            attempt: None,
            group: [None; 2],
            pending: None,
            draining: false,
            peer_hold: false,
            adding: None,
            joining: None,
            focus: None,
        }
    }
    fn grouped(&self) -> bool {
        self.draining || self.group.iter().any(Option::is_some)
    }
    fn leg(&self, id: Id) -> Option<&Leg> {
        self.group.iter().flatten().find(|l| l.id == id)
    }
    /// A written dial before the worker named its leg.
    fn placed(&self, id: Id) -> bool {
        self.adding
            .is_some_and(|a| a.id == id && a.serial.is_some())
    }
    fn owns(&self, id: Id) -> bool {
        if self.grouped() {
            self.leg(id).is_some()
        } else {
            self.primary == id
        }
    }
    fn key(&self, key: LegKey) -> Option<&Leg> {
        self.group.iter().flatten().find(|l| l.key == key)
    }
    fn key_mut(&mut self, key: LegKey) -> Option<&mut Leg> {
        self.group.iter_mut().flatten().find(|l| l.key == key)
    }
    fn target(&self, b: &Backend, phases: &[Phase]) -> Option<Leg> {
        phases.iter().find_map(|p| {
            self.group
                .iter()
                .flatten()
                .find(|l| !l.hidden && phase(b, l.id) == Ok(*p))
                .copied()
        })
    }
    fn path(&self, b: &Backend) -> Option<Id> {
        if self.grouped() {
            self.target(
                b,
                &[
                    Phase::Active,
                    Phase::Alerting,
                    Phase::Dialing,
                    Phase::Waiting,
                    Phase::Held,
                ],
            )
            .map(|l| l.id)
        } else {
            Some(self.primary)
        }
    }
}

#[derive(Clone, Copy)]
struct Pending {
    token: Token,
    /// Keep exact object identities even if a worker leg is retired before
    /// its receipt. A new leg in the same position must not inherit the flag.
    affected: [Option<Id>; 2],
    taken: bool,
    uncertain: bool,
    replied: bool,
    /// The worker accepted Answer but no Active has arrived.
    answering: bool,
    /// Only the one-step incoming media start was written. Not an Active receipt.
    receive_worker: Option<u64>,
    delete: bool,
}

/// One service per MM owner. One shared conversation and two independent
/// subscription cursors. No worker, file or transport handles are retained.
pub struct Service {
    cs: cs::State,
    gate: Gate,
    lanes: [Lane; 2],
    withheld: [missed::Withheld; 2],
    finishes: Vec<MmFinish>,
    multi: bool,
    dialog: Option<Dialog>,
    flight: Option<Pending>,
    candidate: Option<Candidate>,
    fallback_live: Option<(Binding, Id)>,
    /// This dial starts anew over the circuit when it ends without a word
    /// from the network.
    retry: Option<(Binding, Id)>,
    last_serial: u64,
    now: u64,
}

fn phase(b: &Backend, id: Id) -> Result<Phase, Error> {
    match b.object(id)?.state {
        Object::Call(s, _) => Ok(s),
        _ => Err(Error::InvalidArgs),
    }
}
/// A line exists only with a card. A replaced one says nothing any more.
pub fn card(b: &Backend, owner: Binding) -> bool {
    let line = b.line(owner.slot);
    line.owner == owner && line.state != a22x_telephony::subscription::LineState::Absent
}
/// An emergency number for this line: one that counts everywhere, or one of
/// its card or of the country of its network. For the protection of a call
/// only; how a number is dialed is decided by `cs::wire::emergency` alone.
pub fn emergency(b: &Backend, owner: Binding, number: &str) -> bool {
    cs::wire::emergency(number, card(b, owner)) || b.names_emergency(owner, number)
}
fn current(b: &Backend) -> Option<(Binding, Id)> {
    b.objects().find_map(|o| {
        matches!(o.state,Object::Call(s,_) if s!=Phase::Ended).then_some((o.owner, o.id))
    })
}
fn incoming_number(raw: Option<&str>) -> String {
    let n = raw.unwrap_or_default();
    let digits = n.strip_prefix('+').unwrap_or(n);
    if (1..=32).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_digit()) {
        n.to_owned()
    } else {
        String::new()
    }
}
impl Service {
    pub fn new(cs_multi: bool, ims_multi: bool) -> Self {
        Self {
            cs: cs::State::new(cs_multi),
            gate: Gate::default(),
            lanes: [Lane::default(); 2],
            withheld: Default::default(),
            finishes: Vec::new(),
            multi: ims_multi,
            dialog: None,
            flight: None,
            candidate: None,
            fallback_live: None,
            retry: None,
            last_serial: 0,
            now: 0,
        }
    }
    pub fn set_gate(&mut self, gate: Gate) {
        self.gate = gate;
        self.gate_cs();
    }
    pub fn cs(&self) -> &cs::State {
        &self.cs
    }
    pub fn seed(&mut self, binding: Binding, sequence: u64) -> Result<(), Error> {
        let lane = &mut self.lanes[binding.slot as usize];
        if binding.generation == 0 || binding.generation <= lane.generation {
            return Err(Error::Stale);
        }
        self.cs.seed(binding, 0)?;
        self.finishes.retain(|f| f.binding.slot != binding.slot);
        self.withheld[binding.slot as usize] = Default::default();
        *lane = Lane {
            generation: binding.generation,
            calls_floor: Some(sequence),
            ..Lane::default()
        };
        Ok(())
    }
    fn lane(&self, owner: Binding) -> Result<Lane, Error> {
        let l = self.lanes[owner.slot as usize];
        if l.retired || owner.generation == 0 || owner.generation != l.generation {
            Err(Error::Stale)
        } else {
            Ok(l)
        }
    }
    fn check(&mut self, b: &Backend, owner: Binding, now: u64) -> Result<Lane, Error> {
        if b.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        let l = self.lane(owner)?;
        if now < self.now {
            return Err(Error::Protocol);
        }
        self.now = now;
        Ok(l)
    }
    fn available(&self) -> bool {
        self.gate.owns_bus_name && self.gate.present && !self.gate.blocked
    }
    fn gate_cs(&mut self) {
        self.cs.set_gate(Gate {
            ims_owns_voice: self.gate.ims_owns_voice
                || self.dialog.is_some()
                || self.candidate.is_some(),
            ..self.gate
        });
    }
    /// The owner refreshes the CS domain and checks the IMS route before
    /// Create/Start. A usable route includes the subscription, LTE and worker.
    pub fn registration(
        &mut self,
        owner: Binding,
        cs: bool,
        ims_registered: bool,
        usable: bool,
    ) -> Result<(), Error> {
        let old = self.lane(owner)?;
        if old.stopped && (ims_registered || usable) {
            return Err(Error::Stale);
        }
        let l = &mut self.lanes[owner.slot as usize];
        l.cs = cs;
        l.registered = ims_registered;
        l.usable = usable;
        self.cs.registration(owner, cs, ims_registered)
    }
    pub fn refresh(
        &mut self,
        owner: Binding,
        cs: bool,
        service: &ims::Service,
    ) -> Result<(), Error> {
        self.lane(owner)?;
        if service.binding(owner.slot) != Some(owner) {
            return Err(Error::Stale);
        }
        let l = &mut self.lanes[owner.slot as usize];
        l.ready = service.ready(owner);
        l.multi = self.multi && service.multi_ready(owner);
        let usable = service.usable(owner) && service.uncertain(owner.slot).is_none();
        self.registration(owner, cs, service.registered(owner), usable)
    }

    /// Refresh the MM adapter's readiness after delivering its ordered events.
    /// A private registration can arrive before the published worker notice.
    /// Only their intersection can enable IMS for this worker generation.
    pub fn refresh_worker(
        &mut self,
        owner: Binding,
        worker_epoch: u64,
        cs: bool,
        registered: bool,
        usable: bool,
    ) -> Result<(), Error> {
        let lane = self.lane(owner)?;
        if lane.worker_epoch != Some(worker_epoch) || lane.stopped || !lane.ready {
            return Err(Error::Stale);
        }
        if usable && !registered {
            return Err(Error::InvalidArgs);
        }
        let confirmed = registered && lane.published_registration;
        self.registration(owner, cs, confirmed, confirmed && usable)
    }

    pub fn visible(&self, b: &Backend, owner: Binding, id: Id) -> bool {
        self.lane(owner).is_ok()
            && b.line(owner.slot).owner == owner
            && b.object(id)
                .is_ok_and(|o| o.owner == owner && matches!(o.state, Object::Call(..)))
            && !self
                .dialog
                .as_ref()
                .and_then(|d| d.leg(id))
                .is_some_and(|l| l.hidden)
    }
    pub fn list(&self, b: &Backend, owner: Binding) -> Result<Vec<Id>, Error> {
        self.lane(owner)?;
        if b.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        Ok(b.objects()
            .filter_map(|o| self.visible(b, owner, o.id).then_some(o.id))
            .collect())
    }
    pub fn owns_ims(&self) -> bool {
        self.dialog.is_some()
    }
    /// D18 call_current, scoped to a visible object of the selected line.
    pub fn current_call(&self, b: &Backend, owner: Binding) -> Result<Option<Id>, Error> {
        Ok(self.current_calls(b, owner)?.current)
    }
    /// Attempt history used for one-shot command admission. It may outlive
    /// the operation. For publication to audio and MM use action_pending.
    pub fn pending(&self, id: Id) -> bool {
        self.cs.pending(id)
            || self.fallback_live.is_some_and(|(_, live)| live == id)
            || self.candidate.is_some_and(|c| c.id == id)
            || self
                .flight
                .is_some_and(|p| matches!(p.token.operation,Operation::Fallback(c) if c.id==id))
            || self.dialog.as_ref().is_some_and(|d| {
                d.owns(id)
                    && (d.attempt.is_some_and(|t| t.object() == id)
                        || d.leg(id)
                            .is_some_and(|l| l.closing || d.pending == Some(l.key)))
            })
    }
    /// True while the exact call is being set up, awaiting a decision or
    /// receipt, switching or closing. An uncertain handoff stays pending.
    /// Management affects both legs. A false result never permits a retry.
    pub fn action_pending(&self, id: Id) -> bool {
        self.cs.action_pending(id)
            || self.candidate.is_some_and(|c| c.id == id)
            || self.flight.is_some_and(|p| p.affected.contains(&Some(id)))
            || self.dialog.as_ref().is_some_and(|d| d.placed(id))
            || self.dialog.as_ref().is_some_and(|d| {
                d.owns(id)
                    && if d.grouped() {
                        d.pending.is_some()
                            || d.leg(id).is_some_and(|l| l.calling)
                            || d.draining
                            || d.group.iter().flatten().any(|l| l.closing)
                    } else {
                        d.dial.is_some() && !d.active
                    }
            })
    }
    pub fn active(&self, b: &Backend) -> Option<(Binding, Id)> {
        b.objects()
            .find(|o| {
                matches!(o.state, Object::Call(Phase::Active, _)) && self.visible(b, o.owner, o.id)
            })
            .map(|o| (o.owner, o.id))
    }
    pub fn switching(&self) -> bool {
        self.cs.switching()
            || self
                .dialog
                .as_ref()
                .is_some_and(|d| d.pending.is_some() || d.joining.is_some())
    }
    pub fn closing(&self) -> bool {
        self.cs.closing()
            || self
                .dialog
                .as_ref()
                .is_some_and(|d| d.draining || d.group.iter().flatten().any(|l| l.closing))
            || self.flight.is_some_and(
                |p| matches!(p.token.operation,Operation::Single(t) if t.action()==Action::Hangup),
            )
    }
    pub fn uncertain(&self) -> Option<Token> {
        self.flight.filter(|p| p.uncertain).map(|p| p.token)
    }
    /// Earliest BOOTTIME and the exact generation to receive Tick. On a
    /// tie, observe handles the pending token before the CS timers.
    pub fn deadline(&self) -> Option<(u64, Binding)> {
        self.flight
            .filter(|p| !p.uncertain)
            .map(|p| (p.token.deadline_ns, p.token.binding))
            .into_iter()
            .chain(self.cs.deadline())
            .min_by_key(|&(at, _)| at)
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        self.deadline().map(|(at, _)| at)
    }
    /// Also replace the backend line and revoke its worker. An uncertain
    /// physical transaction remains fenced until independently reconciled.
    pub fn interrupt(&mut self, owner: Binding) -> Option<cs::Reply> {
        self.lane(owner).ok()?;
        self.lanes[owner.slot as usize].retired = true;
        self.finishes.retain(|f| f.binding != owner);
        self.withheld[owner.slot as usize] = Default::default();
        if self.dialog.as_ref().is_some_and(|d| d.owner == owner) {
            self.dialog = None
        }
        if self.candidate.is_some_and(|c| c.binding == owner) {
            self.candidate = None
        }
        if self.fallback_live.is_some_and(|(o, _)| o == owner) {
            self.fallback_live = None
        }
        let mut reply = self.cs.interrupt(owner);
        if let Some(p) = self.flight.as_mut().filter(|p| p.token.binding == owner) {
            p.uncertain = true;
            if !std::mem::replace(&mut p.replied, true) {
                reply = Some(cs::Reply {
                    binding: owner,
                    serial: p.token.serial,
                    result: Err(Error::Aborted),
                });
            }
        }
        reply
    }
}
