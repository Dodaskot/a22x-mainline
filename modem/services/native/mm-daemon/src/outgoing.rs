// SPDX-License-Identifier: GPL-2.0-or-later
//! The time between CreateCall and the first command of an outgoing call.
//!
//! A draft already owns the shared conversation: the audio lease, the data
//! choice and both lines wait for it. On 22.12.2026 a draft on SIM2 whose
//! Start never reached the modem kept all of them for three and a half
//! minutes, without a line in the journal and without a call on the screen.
//!
//! Nothing here can dial twice. Only a draft which no command, ticket or
//! reservation has ever named is waited for or ended. Everything later
//! belongs to the owner of its command, and an unknown result stays unknown.
use super::{
    api, failure, refused, Admission, Binding, Id, Manager, Message, MessageType, MethodErr, Result,
};
use super::{ObjectPath, AUDIO, CALL, EXT, ROOT, VOICE};
use a22x_profile_home::Reach;
use a22x_telephony::{
    backend::{CallState, Direction, Reason, State},
    subscription::Slot,
};

/// A line sample lives for 150 ms and is renewed every turn. A registration
/// or a cell change takes a few seconds at most.
const START_NS: u64 = 5_000_000_000;
/// From LTE to 2G, and back: the line may have no network, no circuit domain
/// or no fresh sample for some seconds. On 24.12. 5 s were too short.
const CHANGE_NS: u64 = 10_000_000_000;
/// The modem still has the sound of the last call. It is closed first, which
/// takes some hundredths of a second. A dial waits this long for it.
const CLOSE_NS: u64 = 2_000_000_000;
/// The client of the lost LTE has some steps to finish first.
const REDIAL_NS: u64 = 8_000_000_000;
/// The radio needs some seconds after flight mode, and a network some more.
#[cfg(all(feature = "service", not(feature = "guest")))]
const HELP_NS: u64 = 60_000_000_000;
/// No card has a network. A call for help needs a cell of anybody, and this
/// long it waits for the first one. Then the modem is asked all the same.
const HEAR_NS: u64 = 10_000_000_000;
/// After flight mode the networks come back one after the other. As long as
/// there are cells, a call for help gives them this time and no more.
const SETTLE_NS: u64 = 8_000_000_000;
/// The other card has a network and this one still has none: the call ends,
/// and the dialer may ask the other line for help. Networks come at about
/// the same time after flight mode, so the chosen line keeps this lead.
const LEAD_NS: u64 = 10_000_000_000;
/// Clients start a call in the same second in which they create it. The
/// Start of an emergency number waits as long: the refusal of a caller may
/// take more than the shorter time, and nobody should have to dial again.
const DRAFT_NS: u64 = 15_000_000_000;

#[derive(Default)]
pub(super) struct Outgoing {
    seen: Option<Seen>,
    held: Option<Held>,
    /// The Start that was handed over and has no answer yet.
    started: Option<(Binding, u64)>,
    /// Which card of each line had a network last, and when.
    served: [Option<(Binding, u64)>; 2],
    /// Until when the second try of a call may still start.
    redial_ns: Option<u64>,
    /// Since when the other card alone has had a network meanwhile.
    other_ns: Option<u64>,
    /// The call for which flight mode has ended. Its second start is the
    /// first one: nothing was dialed before.
    flight_call: Option<(Binding, Id)>,
    /// Since when a Start waits for the end of the last sound.
    closing: Option<((Binding, Id), u64)>,
    /// The caller is taken as soon as that sound has ended, until then.
    accept: Option<(Message, u64)>,
    /// What the radio of each card hears, while a call for help waits.
    reach: [Reach; 2],
    /// Since when it hears any cell.
    heard_ns: Option<u64>,
    /// Since when an unlocked card is without a network.
    unserved: [Option<(Binding, u64)>; 2],
    /// Since when flight mode is over, and whether there was one.
    radio_ns: Option<u64>,
    flown: bool,
    /// The last number this owner dialed, with its card. In memory only.
    last: Option<(Binding, String)>,
}

#[derive(Clone, Copy)]
struct Seen {
    call: (Binding, Id),
    until_ns: u64,
}

struct Held {
    request: Message,
    call: (Binding, Id),
    since_ns: u64,
    until_ns: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Ask the ordinary admission again at the next turn.
    Wait,
    /// The admission has answered, or its time is over: end the draft.
    Refuse,
}

/// Only a condition that passes by itself is worth a wait: work of another
/// owner, or an observation that has just expired or been replaced.
fn verdict(code: &str, now_ns: u64, until_ns: u64) -> Verdict {
    let passing = matches!(code, "InProgress" | "Timeout" | "WrongState");
    if passing && now_ns < until_ns {
        Verdict::Wait
    } else {
        Verdict::Refuse
    }
}

fn code(error: &MethodErr) -> String {
    let name = error.errorname().to_string();
    name.rsplit('.').next().unwrap_or_default().to_owned()
}

/// A Start of exactly this call, direct or in the authority envelope.
fn starts(m: &Message, id: Id) -> bool {
    let path = super::publish::call_path(id);
    if m.msg_type() != MessageType::MethodCall {
        return false;
    }
    match (m.interface().as_deref(), m.member().as_deref()) {
        (Some(CALL), Some("Start")) => m.path().as_deref() == Some(&*path),
        (Some(EXT), Some("Invoke")) => m
            .read4::<ObjectPath, u64, ObjectPath, &str>()
            .is_ok_and(|(_, _, target, method)| target == path && method == "Start"),
        _ => false,
    }
}

/// The user takes a caller. The sound begins with it.
fn answers(m: &Message) -> bool {
    if m.msg_type() != MessageType::MethodCall {
        return false;
    }
    match (m.interface().as_deref(), m.member().as_deref()) {
        (Some(CALL), Some("Accept")) => true,
        (Some(EXT), Some("Invoke")) => m
            .read4::<ObjectPath, u64, ObjectPath, &str>()
            .is_ok_and(|(_, _, _, method)| method == "Accept"),
        _ => false,
    }
}

pub(super) fn redials(m: &Message) -> bool {
    m.msg_type() == MessageType::MethodCall
        && m.interface().as_deref() == Some(AUDIO)
        && m.member().as_deref() == Some("Redial")
        && m.path().as_deref() == Some(ROOT)
}

/// Every other request of a client that wanted a new call.
fn dials(m: &Message) -> Option<&'static str> {
    let wrapped = || m.read4::<ObjectPath, u64, ObjectPath, &str>().ok();
    let member = match m.interface().as_deref()? {
        VOICE | CALL => m.member()?.to_string(),
        EXT => wrapped()?.3.to_owned(),
        _ => return None,
    };
    ["CreateCall", "Start"]
        .into_iter()
        .find(|name| *name == member)
}

/// A refusal without a draft. The request may name no line of ours, so the
/// line is left out as well.
fn refusal(member: &str, why: std::fmt::Arguments<'_>) {
    #[cfg(all(not(test), not(feature = "guest")))]
    eprintln!("a22x-modemd: outgoing {member} refused {why}");
    #[cfg(any(test, feature = "guest"))]
    let _ = (member, why);
}

/// One line for one step. Never a number, a path or a card.
fn note(owner: Binding, step: std::fmt::Arguments<'_>) {
    #[cfg(all(not(test), not(feature = "guest")))]
    eprintln!("a22x-modemd: outgoing SIM{} {step}", owner.slot.number());
    #[cfg(any(test, feature = "guest"))]
    let _ = (owner, step);
}

impl Manager<'_> {
    /// One request through the ordinary admission, and its answer.
    pub(super) fn perform(&mut self, m: Message) -> Result<()> {
        if redials(&m) {
            return match self.redial(&m) {
                Ok(create) => self.perform_until(create, None),
                Err(error) => {
                    refusal("Redial", format_args!("({})", code(&error)));
                    self.send(error.to_message(&m))
                }
            };
        }
        self.perform_until(m, None)
    }

    /// The button of a headset asks for the last number again. It becomes an
    /// ordinary CreateCall of the same client on the same card, so every
    /// right and every refusal applies. Another card in the holder, or a
    /// call that is already there, ends it: nothing is dialed instead.
    fn redial(&self, m: &Message) -> std::result::Result<Message, MethodErr> {
        let (owner, number) = self
            .outgoing
            .last
            .as_ref()
            .filter(|(owner, _)| self.backend.line(owner.slot).owner == *owner)
            .ok_or_else(|| failure("NotFound"))?;
        let live = |o: &a22x_telephony::backend::Object| matches!(o.state, State::Call(phase, _) if phase != CallState::Ended);
        if self.backend.objects().any(live) {
            return Err(failure("WrongState"));
        }
        let mut fields = dbus::arg::PropMap::new();
        fields.insert(
            "number".into(),
            dbus::arg::Variant(Box::new(number.clone())),
        );
        let mut create =
            Message::new_method_call(super::MM, super::modem(owner.slot), VOICE, "CreateCall")
                .map_err(|_| failure("Failed"))?
                .append1(fields);
        create.set_sender(m.sender());
        create.set_serial(m.get_serial().ok_or_else(|| failure("InvalidArgs"))?);
        create.set_no_reply(m.get_no_reply());
        Ok(create)
    }

    /// Two networks follow each other on a line, and a call does not fail in
    /// the seconds between them. Flight mode is another matter.
    fn watch_networks(&mut self, now: u64) {
        for slot in Slot::ALL {
            let line = self.backend.line(slot);
            let served = &mut self.outgoing.served[slot as usize];
            let serves = self.backend.in_service(line.owner);
            if serves {
                *served = Some((line.owner, now));
            }
            self.work.moving[slot as usize] = !serves
                && !self.work.flight
                && line.state.unlocked()
                && served.is_some_and(|(owner, at)| {
                    owner == line.owner && now.saturating_sub(at) < CHANGE_NS
                });
            let since = &mut self.outgoing.unserved[slot as usize];
            let lost = !line.state.registered() && !self.work.flight && line.state.unlocked();
            *since = since.filter(|(owner, _)| lost && *owner == line.owner);
            if lost {
                since.get_or_insert((line.owner, now));
            }
        }
        self.work.arriving = (self.outgoing.unserved.iter().flatten())
            .any(|(_, at)| now.saturating_sub(*at) < CHANGE_NS);
        // Zero: it was on when this service came.
        self.outgoing.radio_ns = match (self.work.flight, self.outgoing.radio_ns) {
            (true, _) => None,
            (false, None) if self.outgoing.flown => Some(now),
            (false, since) => Some(since.unwrap_or(0)),
        };
        self.outgoing.flown |= self.work.flight;
    }

    /// How long a Start may wait on this line.
    fn patience(&self, owner: Binding, emergency: bool) -> u64 {
        const LTE_OR_NR: u32 = 3 << 14;
        let radio = self.radios[owner.slot as usize];
        if emergency {
            DRAFT_NS
        } else if radio.is_none_or(|r| r.access & LTE_OR_NR == 0 || !r.circuit) {
            CHANGE_NS
        } else {
            START_NS
        }
    }

    /// `kept` is the beginning and the end of the wait of a Start that is
    /// asked again.
    fn perform_until(&mut self, m: Message, kept: Option<(u64, u64)>) -> Result<()> {
        let draft = self
            .work
            .untouched_draft(&self.backend)
            .filter(|(_, id)| starts(&m, *id));
        self.work.start_stage = "admission";
        if let Some(call) = draft.filter(|call| self.leaves_flight(*call)) {
            if self.may_start(&m) {
                self.leave_flight(call)?;
                // Its client would give up long before the network is there.
                // The call goes on by itself, and its state tells the rest.
                let done = Admission::Done(api::Response::Empty);
                return self.conclude(m, Ok((call.0, done)));
            }
        }
        let alone = draft.filter(|call| self.alone(*call));
        if let Some(call) = alone.filter(|_| self.outgoing.held.is_none()) {
            if self.may_start(&m) {
                let now = crate::engine::boottime().map_err(|_| "outgoing clock")?;
                let (since_ns, until_ns) = kept.unwrap_or((now, now.saturating_add(DRAFT_NS)));
                let heard = self.audible(call.0, now);
                let waited = now.saturating_sub(since_ns);
                if self.work.arriving || !heard && waited < HEAR_NS {
                    if kept.is_none() {
                        note(
                            call.0,
                            format_args!("start for help waits for a network (cell={heard})"),
                        );
                    }
                    self.outgoing.held = Some(Held {
                        request: m,
                        call,
                        since_ns,
                        until_ns,
                    });
                    return Ok(());
                }
                note(
                    call.0,
                    format_args!("no network, a call for help (cell={heard})"),
                );
            }
        }
        let moving =
            draft.filter(|(owner, _)| alone.is_none() && self.work.moving[owner.slot as usize]);
        if let Some(call) = moving.filter(|_| self.outgoing.held.is_none()) {
            // Asked now, the voice service would end the draft.
            if self.may_start(&m) {
                let now = crate::engine::boottime().map_err(|_| "outgoing clock")?;
                if kept.is_none() {
                    note(call.0, format_args!("start waits for the next network"));
                }
                let (since_ns, until_ns) = kept.unwrap_or((now, now.saturating_add(CHANGE_NS)));
                self.outgoing.held = Some(Held {
                    request: m,
                    call,
                    since_ns,
                    until_ns,
                });
                return Ok(());
            }
        }
        let calling = match draft {
            Some((owner, _)) => Some(owner.slot),
            None => self.ringing(),
        };
        if !calling.is_some_and(|slot| self.work.sound_keeps(slot)) {
            self.outgoing.closing = None;
        } else if let Some(call) = draft {
            // Before the call is shown as dialing: the sound begins there.
            if self.may_start(&m) {
                if self.outgoing.held.is_some() {
                    note(call.0, format_args!("second start refused"));
                    return self.conclude(m, Err(failure("InProgress")));
                }
                let now = crate::engine::boottime().map_err(|_| "outgoing clock")?;
                let known = self.outgoing.closing.filter(|(of, _)| *of == call);
                let first = known.is_none();
                let (_, since) = known.unwrap_or((call, now));
                self.outgoing.closing = Some((call, since));
                if now.saturating_sub(since) < CLOSE_NS {
                    if first {
                        note(
                            call.0,
                            format_args!("start waits for the end of the last sound"),
                        );
                    }
                    let (since_ns, until_ns) = kept.unwrap_or((now, now));
                    self.outgoing.held = Some(Held {
                        request: m,
                        call,
                        since_ns,
                        until_ns: until_ns.max(now.saturating_add(2 * CLOSE_NS)),
                    });
                    return Ok(());
                }
                self.outgoing.closing = None;
                if !self.emergency(call.1) {
                    note(
                        call.0,
                        format_args!("not started, the last sound is still open"),
                    );
                    return self.give_up(m, call, "InProgress");
                }
                // A call for help is worth the risk to the modem.
                note(call.0, format_args!("the last sound is still open"));
            }
        } else if answers(&m) {
            if self.outgoing.accept.is_some() {
                // An impatient second press. The first one goes on.
                return self.conclude(m, Err(failure("InProgress")));
            }
            let now = crate::engine::boottime().map_err(|_| "outgoing clock")?;
            self.outgoing.accept = Some((m, now.saturating_add(CLOSE_NS)));
            return Ok(());
        }
        let result = self.dispatch(&m);
        let Some(call) = draft else {
            if let (Err(error), Some(member)) = (&result, dials(&m)) {
                // Another call is open, or this one is over or unknown.
                let stage = self.work.start_stage;
                refusal(member, format_args!("at {stage} ({})", code(error)));
            }
            return self.conclude(m, result);
        };
        let error = match result {
            Ok(done) => {
                let known = self.work.voice.uncertain().is_none()
                    && self.work.voice.cs().uncertain().is_none();
                note(
                    call.0,
                    format_args!(
                        "start, {}{}",
                        self.work.start_stage,
                        if known { "" } else { ", result unknown" }
                    ),
                );
                if let (owner, Admission::Await(serial)) = &done {
                    self.outgoing.started = Some((*owner, *serial));
                }
                return self.conclude(m, Ok(done));
            }
            Err(error) => error,
        };
        let (code, stage) = (code(&error), self.work.start_stage);
        if self.work.untouched_draft(&self.backend) != Some(call) {
            // The command has an owner now, which also ends the call.
            note(call.0, format_args!("refused at {stage} ({code})"));
            return self.conclude(m, Err(error));
        }
        if kept.is_none() && self.outgoing.held.is_some() {
            // A second Start of the same draft. The first one goes on.
            note(call.0, format_args!("second start refused"));
            return self.conclude(m, Err(failure("InProgress")));
        }
        let now = crate::engine::boottime().map_err(|_| "outgoing clock")?;
        let emergency = self.emergency(call.1);
        let (since_ns, until_ns) = kept.unwrap_or((now, now));
        let limit = since_ns.saturating_add(self.patience(call.0, emergency));
        let until_ns = until_ns.max(limit);
        // Without a card or a network a longer wait only hides the answer.
        let lost =
            emergency && alone.is_none() && !self.backend.line(call.0.slot).state.registered();
        if !lost && verdict(&code, now, until_ns) == Verdict::Wait {
            if kept.is_none() {
                note(call.0, format_args!("start waits at {stage} ({code})"));
            }
            self.outgoing.held = Some(Held {
                request: m,
                call,
                since_ns,
                until_ns,
            });
            return Ok(());
        }
        note(call.0, format_args!("not started at {stage} ({code})"));
        self.give_up(m, call, &code)
    }

    /// A call for help, and no card has a network.
    fn alone(&self, (owner, id): (Binding, Id)) -> bool {
        self.emergency(id) && self.work.unserved(&self.backend, owner)
    }

    /// There is a cell for a call for help. Without a usable card nobody but
    /// the modem knows it, and it is asked once the radio is on for a while.
    fn audible(&self, owner: Binding, now_ns: u64) -> bool {
        let long =
            |since: Option<u64>| since.is_some_and(|s| now_ns.saturating_sub(s) >= SETTLE_NS);
        match self.backend.helps(owner) {
            true => long(self.outgoing.radio_ns),
            false => self.outgoing.reach[owner.slot as usize] == Reach::Heard,
        }
    }

    /// Only while somebody calls for help. Nothing else needs to know it.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn watch_cells(&mut self, source: &crate::source::Source) {
        let draft = self.work.untouched_draft(&self.backend);
        let wanted = draft.is_some_and(|(_, id)| self.emergency(id));
        let seen = wanted.then(|| {
            let run = source.epoch()?;
            let raw = source.nodes.read(crate::nodes::Node::Dual).ok()?;
            let now = a22x_n084_io::clock().ok()?;
            a22x_profile_home::reach(&raw, run, now.monotonic_ns).ok()
        });
        self.hears(seen.flatten().unwrap_or([Reach::Unknown; 2]));
    }

    #[cfg_attr(
        not(all(feature = "service", not(feature = "guest"))),
        allow(dead_code)
    )]
    fn hears(&mut self, reach: [Reach; 2]) {
        self.outgoing.reach = reach;
        let now = crate::engine::boottime().ok();
        self.outgoing.heard_ns = reach
            .contains(&Reach::Heard)
            .then(|| self.outgoing.heard_ns.or(now))
            .flatten();
    }

    /// This line has a mobile network. Wi-Fi is none, and neither a second
    /// start nor a call for help goes over it.
    fn mobile(&self, owner: Binding) -> bool {
        self.radios[owner.slot as usize].is_some_and(|r| r.status.registered())
    }

    /// A call for help, on a card whose radio is off in flight mode.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn leaves_flight(&self, (owner, id): (Binding, Id)) -> bool {
        self.emergency(id)
            && !self.mobile(owner)
            && self.flight_mode()
            && self.work.redial.is_none()
    }

    /// Flight mode ends for it, as in Android. The call is dialed once, as
    /// soon as its line has a network, by the way of every second start.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn leave_flight(&mut self, call: (Binding, Id)) -> Result<()> {
        let now = crate::engine::boottime().map_err(|_| "outgoing clock")?;
        self.controls.flight_for_help();
        self.work.redial = Some(call);
        self.outgoing.flight_call = Some(call);
        self.outgoing.redial_ns = Some(now.saturating_add(HELP_NS));
        note(call.0, format_args!("flight mode ends for a call for help"));
        Ok(())
    }

    #[cfg(not(all(feature = "service", not(feature = "guest"))))]
    fn leaves_flight(&self, _: (Binding, Id)) -> bool {
        false
    }

    #[cfg(not(all(feature = "service", not(feature = "guest"))))]
    fn leave_flight(&mut self, _: (Binding, Id)) -> Result<()> {
        Ok(())
    }

    /// ModemManager's own Start ends the call with its error, too.
    fn give_up(&mut self, m: Message, call: (Binding, Id), code: &str) -> Result<()> {
        self.end_draft(call)?;
        let reason = "the call could not be started, nothing was dialed";
        self.conclude(m, Err(refused(code, reason)))
    }

    /// The list which the voice service uses for the same numbers.
    pub(super) fn emergency(&self, id: Id) -> bool {
        self.backend.object(id).is_ok_and(|o| {
            let card = a22x_voice_service::card(&self.backend, o.owner);
            a22x_voice_service::cs::wire::emergency(&o.number, card)
        })
    }

    /// An answer can still be a refusal, with its reason, after the step
    /// that handed the Start over.
    pub(super) fn outgoing_answer(&mut self, done: &api::Completion) {
        if self.outgoing.started != Some((done.owner, done.serial)) {
            return;
        }
        self.outgoing.started = None;
        if let Err(error) = &done.result {
            note(done.owner, format_args!("start refused ({})", error.mm()));
        }
    }

    /// The later steps, as they are published, whatever carries the call.
    pub(super) fn outgoing_step(&mut self, owner: Binding, id: Id, phase: CallState, why: Reason) {
        if phase == CallState::Dialing && !self.emergency(id) {
            self.outgoing.last = self
                .backend
                .object(id)
                .ok()
                .filter(|o| o.direction == Direction::Outgoing)
                .map(|o| (owner, o.number.clone()));
        }
        if self
            .backend
            .object(id)
            .is_ok_and(|o| o.direction == Direction::Outgoing)
        {
            let caller = (phase, why) == (CallState::Ended, Reason::Failed)
                && self
                    .backend
                    .objects()
                    .any(|o| matches!(o.state, State::Call(CallState::Incoming, _)));
            let cause = if caller { ", a caller came first" } else { "" };
            note(owner, format_args!("{phase:?} ({why:?}){cause}"));
        }
    }

    fn end_draft(&mut self, (owner, id): (Binding, Id)) -> Result<()> {
        // The other line may be asked for the same call at once.
        #[cfg(all(feature = "service", not(feature = "guest")))]
        self.help_rests(crate::engine::boottime().map_err(|_| "outgoing clock")?);
        self.outgoing.seen = None;
        self.work
            .refuse_untouched(&mut self.backend, owner, id)
            .map_err(|_| "outgoing draft".into())
    }

    /// Its line goes, with the card or with the modem. A draft which was never
    /// dialed ends with an error while its line is still there, so that the
    /// dialer may ask the other line. Of any other call nobody can say that:
    /// it goes with its line, and its result stays unknown.
    pub(super) fn end_lost_draft(&mut self, lines: Option<&crate::source::Lines>) -> Result<()> {
        let Some(call) = self.work.untouched_draft(&self.backend) else {
            return Ok(());
        };
        let i = call.0.slot as usize;
        let stays = |lines: &crate::source::Lines| {
            lines[i].map(|r| r.owner) == self.radios[i].map(|r| r.owner)
        };
        if lines.is_some_and(stays) {
            return Ok(());
        }
        if self.work.redial == Some(call) && self.outgoing.flight_call != Some(call) {
            // LTE was lost after its first start.
            note(call.0, format_args!("the line goes, result unknown"));
            return Ok(());
        }
        note(call.0, format_args!("the line goes, nothing was dialed"));
        match self.outgoing.held.take() {
            Some(held) if held.call == call => self.give_up(held.request, call, "Retry")?,
            held => {
                self.outgoing.held = held;
                self.end_draft(call)?;
            }
        }
        self.publish_batch(false)
    }

    /// The modem or this service ends, and all lines with it. What cannot be
    /// said any more is left out.
    pub(crate) fn lines_end(&mut self) {
        let _ = self.end_lost_draft(None);
    }

    /// The network has not said a word to this call before LTE was gone. Its
    /// client has the answer to its Start, so nobody waits for this one.
    fn redial_turn(&mut self, call: (Binding, Id)) -> Result<()> {
        let (owner, id) = call;
        let now = crate::engine::boottime().map_err(|_| "outgoing clock")?;
        let until = *(self.outgoing.redial_ns).get_or_insert(now.saturating_add(REDIAL_NS));
        let mut over = true;
        if self.work.untouched_draft(&self.backend) != Some(call) {
            note(owner, format_args!("second start withdrawn"));
        } else if now >= until || self.outgoing.held.is_some() {
            note(owner, format_args!("second start not in time"));
            self.end_draft(call)?;
        } else if self.work.sound_keeps(owner.slot) && !self.emergency(id) {
            over = false;
        } else if !self.mobile(owner) && !self.settled(call, now) {
            // Asked now, the voice service would end the draft.
            over = self.emergency(id) && self.other_leads(owner, now);
            if over {
                note(
                    owner,
                    format_args!("no network here, the other line has one"),
                );
                self.end_draft(call)?;
            }
        } else {
            let cs = self.radios[owner.slot as usize].is_some_and(|r| r.circuit);
            let start = crate::api::Command {
                owner,
                action: crate::api::Action::Start(id),
            };
            match self.work.perform(&mut self.backend, start, false, cs) {
                Ok(_) => note(
                    owner,
                    format_args!("second start, {}", self.work.start_stage),
                ),
                Err(_) if self.work.untouched_draft(&self.backend) == Some(call) => over = false,
                Err(error) => note(owner, format_args!("second start refused ({})", error.mm())),
            }
        }
        if over {
            self.work.redial = None;
            self.outgoing.redial_ns = None;
            self.outgoing.other_ns = None;
        }
        Ok(())
    }

    /// No card has found its network, although there are cells for a while.
    fn settled(&self, call: (Binding, Id), now_ns: u64) -> bool {
        let long = self.backend.helps(call.0)
            || (self.outgoing.heard_ns)
                .is_some_and(|since| now_ns.saturating_sub(since) >= SETTLE_NS);
        self.alone(call) && !self.work.arriving && self.audible(call.0, now_ns) && long
    }

    /// Whether a call for help waits here in vain while the other card could.
    fn other_leads(&mut self, owner: Binding, now_ns: u64) -> bool {
        let there = Slot::ALL
            .into_iter()
            .filter(|slot| *slot != owner.slot)
            .any(|slot| self.mobile(self.backend.line(slot).owner));
        if !there {
            self.outgoing.other_ns = None;
            return false;
        }
        let since = *self.outgoing.other_ns.get_or_insert(now_ns);
        now_ns.saturating_sub(since) >= LEAD_NS
    }

    /// The radio is on for long enough, and the modem hears a cell.
    #[cfg(all(test, feature = "service", not(feature = "guest")))]
    pub(super) fn radio_settled(&mut self) {
        self.outgoing.radio_ns = Some(1);
        let unserved = &mut self.outgoing.unserved;
        *unserved = unserved.map(|line| line.map(|(owner, _)| (owner, 1)));
        self.outgoing.reach = [Reach::Heard; 2];
        self.outgoing.heard_ns = Some(1);
    }

    #[cfg(all(test, feature = "service", not(feature = "guest")))]
    pub(super) fn other_waited(&mut self) {
        let other = &mut self.outgoing.other_ns;
        *other = other.map(|at| at.saturating_sub(LEAD_NS));
    }

    /// The SIM of the caller who waits for an answer.
    fn ringing(&self) -> Option<Slot> {
        (self.backend.objects())
            .find(|o| {
                matches!(
                    o.state,
                    State::Call(CallState::Incoming | CallState::Waiting, _)
                )
            })
            .map(|o| o.owner.slot)
    }

    /// The same request again, with the rights of its sender as they are now.
    /// A caller who has gone meanwhile is refused as always, and one who has
    /// waited in vain goes on ringing.
    fn accept_turn(&mut self) -> Result<()> {
        let Some((m, until)) = self.outgoing.accept.take() else {
            return Ok(());
        };
        if !self
            .ringing()
            .is_some_and(|slot| self.work.sound_keeps(slot))
        {
            return self.perform_until(m, None);
        }
        let now = crate::engine::boottime().map_err(|_| "outgoing clock")?;
        if now < until {
            self.outgoing.accept = Some((m, until));
            return Ok(());
        }
        refusal("Accept", format_args!("(the last sound is still open)"));
        let reason = "the sound of the last call is still open, the caller goes on ringing";
        self.conclude(m, Err(refused("InProgress", reason)))
    }

    /// Once per turn, after the lines have been sampled.
    pub(super) fn outgoing_turn(&mut self) -> Result<()> {
        self.watch_networks(crate::engine::boottime().map_err(|_| "outgoing clock")?);
        self.accept_turn()?;
        if let Some(call) = self.work.redial {
            return self.redial_turn(call);
        }
        let draft = self.work.untouched_draft(&self.backend);
        if let Some(held) = self.outgoing.held.take() {
            if draft == Some(held.call) {
                // A phone that slept must not dial after the time was over.
                let now = crate::engine::boottime().map_err(|_| "outgoing clock")?;
                if now >= held.until_ns {
                    note(held.call.0, format_args!("not started in time"));
                    return self.give_up(held.request, held.call, "Timeout");
                }
                // The same request through the complete admission, including
                // the rights of its sender. No command has been made of it.
                return self.perform_until(held.request, Some((held.since_ns, held.until_ns)));
            }
            // Hung up, deleted, or replaced by an incoming call.
            note(held.call.0, format_args!("start withdrawn"));
            return self.send(failure("Cancelled").to_message(&held.request));
        }
        let Some(call) = draft else {
            self.outgoing.seen = None;
            return Ok(());
        };
        let now = crate::engine::boottime().map_err(|_| "outgoing clock")?;
        match self.outgoing.seen.filter(|seen| seen.call == call) {
            Some(seen) if now >= seen.until_ns => {
                note(call.0, format_args!("draft ended, no start came"));
                self.end_draft(call)
            }
            Some(_) => Ok(()),
            None => {
                note(call.0, format_args!("draft created"));
                self.outgoing.seen = Some(Seen {
                    call,
                    until_ns: now.saturating_add(DRAFT_NS),
                });
                Ok(())
            }
        }
    }
}

#[cfg(all(test, not(feature = "service")))]
#[path = "outgoing_tests.rs"]
mod tests;
